//! Terminal layout and charts.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

use crate::clock;
use crate::cursor::Limits;
use crate::report::{self, ActiveSession, Cause, DayCost, Range, Report, SessionRow};
use crate::worker::{Snapshot, Status};

const BACKGROUND: Color = Color::Rgb(0x16, 0x19, 0x1e);
const TEXT: Color = Color::Rgb(0xee, 0xf0, 0xf3);
const SOFT: Color = Color::Rgb(0xcd, 0xd3, 0xdb);
const MUTED: Color = Color::Rgb(0xa8, 0xb2, 0xbf);
const DIM: Color = Color::Rgb(0x86, 0x92, 0xa2);
const RULE: Color = Color::Rgb(0x4b, 0x58, 0x68);
const MINT: Color = Color::Rgb(0x74, 0xe0, 0xa6);
const AMBER: Color = Color::Rgb(0xe6, 0xc2, 0x7a);
const RED: Color = Color::Rgb(0xf0, 0x91, 0x85);
const RIDGE_FILL: Color = Color::Rgb(0x36, 0x42, 0x50);
const RIDGE_EDGE: Color = Color::Rgb(0x79, 0x8b, 0x9e);
const LEAD_FILL: Color = Color::Rgb(0x52, 0xb6, 0x83);
const GRID: Color = Color::Rgb(0x32, 0x3b, 0x47);

const GAP: u16 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Overview,
    Sessions,
    Cache,
}

const TABS: [(Tab, &str); 3] = [(Tab::Overview, "overview"), (Tab::Sessions, "sessions"), (Tab::Cache, "cache")];

impl Tab {
    pub fn next(self) -> Tab {
        let i = TABS.iter().position(|(t, _)| *t == self).unwrap_or(0);
        TABS[(i + 1) % TABS.len()].0
    }

    pub fn prev(self) -> Tab {
        let i = TABS.iter().position(|(t, _)| *t == self).unwrap_or(0);
        TABS[(i + TABS.len() - 1) % TABS.len()].0
    }
}

pub struct View<'a> {
    pub report: Option<&'a Report>,
    pub snap: Option<&'a Snapshot>,
    pub tab: Tab,
    pub range: Range,
    /// Sessions or table rows scrolled, clamped to what there is.
    pub scroll: &'a mut usize,
    pub utc_offset: i64,
    pub session_list: bool,
}

/// The usable rows and columns, inside the padding.
struct Area {
    left: u16,
    width: u16,
    top: u16,
    bottom: u16,
}

impl Area {
    fn right(&self) -> u16 {
        self.left + self.width
    }
}

pub fn draw(frame: &mut Frame, view: View) {
    let area = frame.area();
    let buf = frame.buffer_mut();
    buf.set_style(area, Style::new().bg(BACKGROUND));
    if area.width < 40 || area.height < 10 {
        return;
    }
    let a = Area { left: area.x + 2, width: area.width - 4, top: area.y + 3, bottom: area.y + area.height - 2 };
    header(buf, &a, area.y + 1, &view);
    footer(buf, &a, area.y + area.height - 1, &view);

    // Nothing saved and nothing fetched yet: say why rather than show zeros.
    let waiting = view.snap.is_none_or(|s| s.events.is_empty() && s.fetched.is_none());
    let Some(r) = view.report.filter(|_| !waiting) else {
        let msg = match view.snap.map(|s| &s.status) {
            Some(Status::Failed(e)) => (e.as_str(), AMBER),
            _ => ("fetching usage from cursor.com…", MUTED),
        };
        panel_message(buf, &a, a.top, msg);
        return;
    };
    let limits = view.snap.and_then(|s| s.limits.as_ref());
    if view.range == Range::Cycle && limits.is_none() && view.tab != Tab::Overview {
        panel_message(buf, &a, a.top, ("waiting for Cursor's billing dates", MUTED));
        return;
    }
    match view.tab {
        Tab::Overview => overview(buf, &a, r, limits, view.range, view.utc_offset),
        Tab::Sessions => sessions(buf, &a, r, view.range, view.scroll, view.session_list),
        Tab::Cache => cache(buf, &a, r, view.range, view.scroll, view.utc_offset),
    }
}

fn header(buf: &mut Buffer, a: &Area, y: u16, view: &View) {
    let compact = a.width < 50;
    let gap = if compact { 1 } else { GAP };
    let mut x = put(buf, a.left, y, "tend", 4, Style::new().fg(TEXT).add_modifier(Modifier::BOLD));
    x += if compact { 1 } else { 3 };
    for (tab, name) in TABS {
        let style = if tab == view.tab {
            Style::new().fg(MINT).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(DIM)
        };
        x = put(buf, x, y, name, a.right().saturating_sub(x), style) + gap;
    }
    let range_label = if view.range == Range::Cycle && a.width >= 66
        && let Some(l) = view.snap.and_then(|s| s.limits.as_ref())
    {
        format!(
            "{} · {} – {}",
            view.range.label(), clock::date(l.cycle_start, view.utc_offset), clock::date(l.cycle_end, view.utc_offset)
        )
    } else {
        match (compact, view.range) {
            (true, Range::Week) => "7 days",
            (true, Range::Cycle) => "cycle",
            _ => view.range.label(),
        }.to_string()
    };
    x += u16::from(!compact);
    x = put(buf, x, y, &range_label, a.right().saturating_sub(x), Style::new().fg(MUTED));
    let mut keys = vec![("tab", "view"), ("r", "range")];
    if view.tab != Tab::Overview {
        keys.push(("j k", "scroll"));
    }
    keys.extend([("u", "update"), ("q", "close")]);
    hints(buf, x, a.right(), y, &keys);
}

/// When the numbers are from, or why they may be old.
fn footer(buf: &mut Buffer, a: &Area, y: u16, view: &View) {
    let Some(s) = view.snap else { return };
    let ago = |t: u64| short(clock::now().saturating_sub(t));
    let (text, color) = match (&s.status, s.fetched) {
        (Status::Fetching { done, total }, _) if *total > 0 => (format!("fetching {done} of {total} events…"), MUTED),
        (Status::Fetching { .. }, Some(t)) => (format!("updated {} ago · updating…", ago(t)), DIM),
        (Status::Fetching { .. }, None) => ("updating…".to_string(), DIM),
        (Status::Done, Some(t)) => (format!("updated {} ago from cursor.com", ago(t)), DIM),
        (Status::Done, None) => (String::new(), DIM),
        (Status::Failed(e), Some(t)) => (format!("{e} · showing data from {} ago", ago(t)), AMBER),
        (Status::Failed(e), None) => (format!("{e} · showing the last saved data"), AMBER),
    };
    put(buf, a.left, y, &text, a.width, Style::new().fg(color));
}

fn panel_message(buf: &mut Buffer, a: &Area, y: u16, (msg, color): (&str, Color)) {
    put(buf, a.left, y, msg, a.width, Style::new().fg(color));
}

// ── overview ────────────────────────────────────────────────────────────────

fn overview(buf: &mut Buffer, a: &Area, r: &Report, limits: Option<&Limits>, range: Range, utc_offset: i64) {
    let mut top = a.top;
    if let Some(l) = limits {
        top = plan(buf, a, top, l, utc_offset) + 2;
    }
    top = totals(buf, a, top, r) + 2;

    // The model table takes what the graphs leave, but at least a few rows.
    let models_min = r.models.len().min(3) as u16 + 3;
    let graph_h = GRAPH_H + 3;
    let room = |top: u16| a.bottom.saturating_sub(top) + 1;
    if room(top) >= graph_h + models_min && r.buckets.iter().any(|&c| c > 0.0) {
        top = today_graph(buf, a, top, &r.buckets) + 2;
    }
    if room(top) >= graph_h + models_min && r.days.len() > 1 {
        top = days_graph(buf, a, top, &r.days, range) + 2;
    }
    if room(top) >= 3 && range == Range::Cycle && limits.is_none() {
        panel_message(buf, a, top, ("waiting for Cursor's billing dates", MUTED));
    } else if room(top) >= 3 {
        models(buf, a, top, r, range);
    }
}

/// The billing cycle and how much of the plan it has used. Returns the last row.
fn plan(buf: &mut Buffer, a: &Area, top: u16, l: &Limits, utc_offset: i64) -> u16 {
    let now = clock::now();
    let title = format!(
        "billing cycle  {} – {} · resets in {}",
        clock::date(l.cycle_start, utc_offset),
        clock::date(l.cycle_end, utc_offset),
        short(l.cycle_end.saturating_sub(now))
    );
    put(buf, a.left, top, &title, a.width, Style::new().fg(MUTED));

    const LABEL: u16 = 14;
    let bar_w = (a.width.saturating_sub(LABEL + 14)).min(40);
    for (i, (label, pct)) in [("named models", l.api_percent), ("all models", l.total_percent)].into_iter().enumerate() {
        let y = top + 1 + i as u16;
        put(buf, a.left, y, label, LABEL, Style::new().fg(SOFT));
        let x = bar(buf, a.left + LABEL, y, bar_w, pct / 100.0);
        put(buf, x + GAP, y, &format!("{} used", percent(pct / 100.0)), 12, Style::new().fg(TEXT));
    }

    let y = top + 3;
    put(buf, a.left, y, "on-demand", LABEL, Style::new().fg(SOFT));
    let mut text = format!("you {}", of(l.on_demand_cents, l.on_demand_limit));
    text += &format!(" · team {}", of(l.team_on_demand_cents, l.team_on_demand_limit));
    put(buf, a.left + LABEL, y, &text, a.width - LABEL, Style::new().fg(MUTED));
    y
}

/// `$1.05`, or `$1.05 of $5,000.00`.
fn of(cents: f64, limit: Option<f64>) -> String {
    match limit {
        Some(l) => format!("{} of {}", dollars(cents / 100.0), dollars(l / 100.0)),
        None => dollars(cents / 100.0),
    }
}

fn totals(buf: &mut Buffer, a: &Area, y: u16, r: &Report) -> u16 {
    let mut cells = vec![("today", r.today), ("last 24h", r.last_24h), ("last 7 days", r.week)];
    if let Some(c) = r.cycle {
        cells.push(("this cycle", c));
    }
    let mut x = a.left;
    for (label, cost) in cells {
        x = put(buf, x, y, label, a.right().saturating_sub(x), Style::new().fg(MUTED)) + 1;
        x = put(buf, x, y, &dollars(cost), a.right().saturating_sub(x), Style::new().fg(TEXT).add_modifier(Modifier::BOLD));
        x += 4;
    }
    y
}

fn models(buf: &mut Buffer, a: &Area, top: u16, r: &Report, range: Range) {
    let room = (a.bottom.saturating_sub(top + 1)) as usize;
    let n = r.models.len().min(room).max(1);
    let title = format!("by model · {} · {} turns · {}", range.label(), r.turns, dollars(r.cost));
    put(buf, a.left, top, &title, a.width, Style::new().fg(MUTED));
    if r.models.is_empty() {
        put(buf, a.left + 1, top + 1, "no turns in this range", a.width - 1, Style::new().fg(MUTED));
        return;
    }
    const NUMS: [(&str, u16); 5] = [("TURNS", 6), ("HIT", 6), ("OUT", 6), ("COST", 10), ("SHARE", 12)];
    let nums_w: u16 = NUMS.iter().map(|(_, w)| w + GAP).sum();
    let model_w = r.models.iter().map(|m| width(&m.model)).max().unwrap_or(0).max(5).min(a.width.saturating_sub(nums_w));
    let cols = Columns::new(&[("MODEL", model_w)], &NUMS);
    cols.titles(buf, a.left, top + 1);
    for (i, m) in r.models.iter().take(n).enumerate() {
        let y = top + 2 + i as u16;
        let share = if r.cost > 0.0 { m.cost / r.cost } else { 0.0 };
        let x = cols.text(buf, a.left, y, &[(&m.model, Style::new().fg(SOFT))]);
        let x = cols.numbers(buf, x, y, &[
            (m.turns.to_string(), Style::new().fg(MUTED)),
            (report::hit_rate(&m.tokens).map(percent).unwrap_or_default(), Style::new().fg(MUTED)),
            (tokens(m.tokens.output), Style::new().fg(MUTED)),
            (dollars(m.cost), Style::new().fg(TEXT).add_modifier(Modifier::BOLD)),
        ]);
        bar(buf, x, y, 12, share);
    }
}

// ── sessions ────────────────────────────────────────────────────────────────

fn sessions(buf: &mut Buffer, a: &Area, r: &Report, range: Range, scroll: &mut usize, list: bool) {
    let active = &r.active_sessions;
    if active.is_empty() {
        *scroll = 0;
        let idle = short(report::SESSION_IDLE);
        panel_message(buf, a, a.top, (&format!("No sessions active in the last {idle}"), MUTED));
        return;
    }

    if list {
        let rows: Vec<_> = active.iter().filter_map(|s| r.sessions.iter().find(|row| row.id == s.id)).collect();
        let room = usize::from(a.bottom - a.top - 1);
        *scroll = (*scroll).min(rows.len().saturating_sub(room));
        let n = rows.len().saturating_sub(*scroll).min(room);
        session_details(buf, a, &rows[*scroll..*scroll + n], range, clock::now());
    } else {
        session_chart(buf, a, active, scroll);
    }
}

fn session_chart(buf: &mut Buffer, a: &Area, sessions: &[ActiveSession], scroll: &mut usize) {
    let label_w = (a.width / 4).clamp(10, 30);
    let spend_min = if a.width >= 76 { 14 } else { 9 };
    let spend_w = sessions.iter().map(|s| width(&dollars(s.cost))).max().unwrap_or(0).clamp(spend_min, 16);
    let plot = Rect::new(a.left + label_w + GAP, 0, a.width - label_w - spend_w - 2 * GAP, 0);
    let (step, counts) = context_buckets(sessions, plot.width);
    let bins = counts[0].len() as u16;
    let peak = counts.iter().flatten().copied().max().unwrap_or(0);
    let plot_top = a.top + 1;
    let room = a.bottom - plot_top - 2;
    // Keep space above the first baseline for peaks that rise past the row spacing.
    let visible = sessions.len().min(usize::from(1 + room.saturating_sub(5) / 2));
    let spacing = ((room - 1) / (visible as u16 + 1)).clamp(2, 4);
    let ridge_height = (room - 1 - (visible as u16 - 1) * spacing).min(spacing * 2 + 1);
    let first_baseline = plot_top + ridge_height;
    let last_baseline = first_baseline + (visible as u16 - 1) * spacing;
    *scroll = (*scroll).min(sessions.len() - visible);

    let hint = if visible < sessions.len() {
        format!("{}–{}/{} · v list", *scroll + 1, *scroll + visible, sessions.len())
    } else {
        "v list".into()
    };
    let hint_x = a.right() - width(&hint);
    let legend_w = hint_x - a.left - GAP;
    let legend = if peak == 0 {
        "No context samples".into()
    } else if legend_w >= 47 {
        format!("Prompts per {} tokens · peak {peak}", tokens(step))
    } else if legend_w >= 24 {
        format!("Prompts / {} · peak {peak}", tokens(step))
    } else {
        format!("Prompts/{} tokens", tokens(step))
    };
    let title = "Context by session";
    let legend_x = if width(title) + GAP + width(&legend) <= legend_w {
        put(buf, a.left, a.top, title, width(title), Style::new().fg(TEXT).add_modifier(Modifier::BOLD)) + GAP
    } else {
        a.left
    };
    put(buf, legend_x, a.top, &legend, legend_w - (legend_x - a.left), Style::new().fg(MUTED));
    put(buf, hint_x, a.top, &hint, width(&hint), Style::new().fg(MUTED));
    if first_baseline > plot_top + 1 {
        put(buf, a.right() - width("Spend"), plot_top, "Spend", spend_w, Style::new().fg(MUTED));
    }

    let intervals = (plot.width / 14).clamp(1, 4).min(bins);
    let ticks: Vec<_> = (0..=intervals).map(|i| i * bins / intervals).collect();
    let boundary = |bin: u16| (u32::from(bin) * u32::from(plot.width) / u32::from(bins)) as u16;
    let tick_x = |bin| plot.x + boundary(bin).min(plot.width - 1);
    let middle_tick = |tick: usize| tick * 2 == usize::from(intervals);
    if peak > 0 {
        for (tick, &bin) in ticks.iter().enumerate().skip(1).take(usize::from(intervals - 1)) {
            let color = if middle_tick(tick) { RULE } else { GRID };
            for y in plot_top..=last_baseline {
                put(buf, tick_x(bin), y, "┊", 1, Style::new().fg(color));
            }
        }
    }

    // Draw from top to bottom so each filled ridge covers the ones behind it.
    for (i, (session, buckets)) in sessions.iter().zip(&counts).enumerate().skip(*scroll).take(visible) {
        let baseline = first_baseline + (i - *scroll) as u16 * spacing;
        let emphasis = if i == 0 { Modifier::BOLD } else { Modifier::empty() };
        put(buf, a.left, baseline, &session.title, label_w, Style::new().fg(TEXT).add_modifier(emphasis));
        let spend = dollars(session.cost);
        let spend_color = match session.cost {
            cost if cost >= 3.0 => RED,
            cost if cost >= 2.0 => AMBER,
            _ => TEXT,
        };
        let spend_len = width(&spend).min(spend_w);
        put(buf, a.right() - spend_len, baseline, &spend, spend_len, Style::new().fg(spend_color).add_modifier(emphasis));

        let samples = if session.contexts.len() == session.prompts {
            session.prompts.to_string()
        } else {
            format!("{}/{}", session.contexts.len(), session.prompts)
        };
        let count = format!("{samples} prompts");
        let count = if width(&count) <= spend_w { &count } else { &samples };
        let count_len = width(count).min(spend_w);
        put(buf, a.right() - count_len, baseline - 1, count, count_len, Style::new().fg(DIM));
        if peak == 0 {
            continue;
        }

        let rule = if baseline == last_baseline { DIM } else { RULE };
        put(buf, plot.x, baseline, &"─".repeat(plot.width as usize), plot.width, Style::new().fg(rule));
        let (fill, edge) = if i == 0 { (LEAD_FILL, MINT) } else { (RIDGE_FILL, RIDGE_EDGE) };
        let centers = (0..bins).zip(buckets).map(|(bin, &count)| {
            let left = boundary(bin);
            let center = left + (boundary(bin + 1) - left - 1) / 2;
            (center, count as f64)
        });
        for (column, count) in ridge_columns(centers, plot.width).enumerate() {
            let x = plot.x + column as u16;
            let eighths = (count / peak as f64 * f64::from(ridge_height * 8)).round() as u16;
            let rows = eighths.div_ceil(8);
            // Opaque fill hides the grid and any earlier ridge below this contour.
            for row in 0..rows.saturating_sub(1) {
                buf[(x, baseline - 1 - row)].set_symbol(BLOCKS[8]).set_fg(fill).set_bg(fill);
            }
            if rows > 0 {
                let cell = &mut buf[(x, baseline - rows)];
                let contour = eighths - (rows - 1) * 8;
                if contour == 8 {
                    cell.set_symbol(BLOCKS[6]).set_fg(fill).set_bg(edge);
                } else {
                    cell.set_symbol(BLOCKS[contour as usize]).set_fg(edge);
                }
            }
        }
    }

    if peak > 0 {
        let axis = last_baseline + 1;
        let mut label_end = plot.x;
        for (tick, bin) in ticks.into_iter().enumerate() {
            let label = tokens(step.saturating_mul(u64::from(bin)));
            let label_w = width(&label).min(plot.width);
            let x = tick_x(bin).saturating_sub(label_w / 2).clamp(plot.x, plot.right() - label_w);
            if x >= label_end {
                let color = if middle_tick(tick) { TEXT } else { MUTED };
                label_end = put(buf, x, axis, &label, label_w, Style::new().fg(color)) + 1;
            }
        }
        let label = "Estimated context (tokens)";
        let x = plot.x.saturating_add(plot.width / 2).saturating_sub(width(label) / 2).max(a.left);
        put(buf, x, axis + 1, label, a.right() - x, Style::new().fg(MUTED));
    }
}

/// Smooth the line between bucket centers without adding peaks or changing counts.
fn ridge_columns(centers: impl Iterator<Item = (u16, f64)>, width: u16) -> impl Iterator<Item = f64> {
    let points: Vec<_> = std::iter::once((0, 0.0))
        .chain(centers)
        .chain(std::iter::once((width - 1, 0.0)))
        .collect();
    let slopes: Vec<_> = points.windows(2)
        .map(|p| (p[1].1 - p[0].1) / f64::from(p[1].0 - p[0].0))
        .collect();
    let tangents: Vec<_> = std::iter::once(0.0)
        .chain(slopes.windows(2).map(|s| {
            // Use a flat tangent at extrema and the harmonic mean where slopes agree.
            let (left, right) = (s[0], s[1]);
            if left * right > 0.0 { 2.0 * left * right / (left + right) } else { 0.0 }
        }))
        .chain(std::iter::once(0.0))
        .collect();
    let mut segment = 0;
    (0..width).map(move |x| {
        while x > points[segment + 1].0 {
            segment += 1;
        }
        let (left, right) = (points[segment], points[segment + 1]);
        let span = f64::from(right.0 - left.0);
        let t = f64::from(x - left.0) / span;
        let eased = left.1 + (right.1 - left.1) * t * t * (3.0 - 2.0 * t);
        let slope = tangents[segment] * (1.0 - t) - tangents[segment + 1] * t;
        (eased + span * t * (1.0 - t) * slope).clamp(left.1.min(right.1), left.1.max(right.1))
    })
}

/// Shared, equally spaced buckets on rounded token boundaries.
fn context_buckets(sessions: &[ActiveSession], columns: u16) -> (u64, Vec<Vec<usize>>) {
    let maximum = sessions.iter().flat_map(|s| s.contexts.iter().copied()).max().unwrap_or(0);
    let target = maximum.div_ceil(u64::from((columns / 4).clamp(1, 24))).max(1);
    let magnitude = 10u64.pow(target.ilog10());
    let step = [1u64, 2, 5, 10]
        .into_iter()
        .map(|n| n.saturating_mul(magnitude))
        .find(|&n| n >= target)
        .unwrap();
    let bins = maximum.div_ceil(step).max(1) as usize;
    let counts = sessions
        .iter()
        .map(|session| {
            let mut counts = vec![0; bins];
            for &context in &session.contexts {
                counts[(context.saturating_sub(1) / step) as usize] += 1;
            }
            counts
        })
        .collect();
    (step, counts)
}

fn session_details(buf: &mut Buffer, a: &Area, sessions: &[&SessionRow], range: Range, now: u64) {
    let top = a.top;
    let hint = "v chart";
    let hint_x = a.right() - width(hint);
    put(buf, a.left, top, &format!("Session details · {}", range.label()), hint_x - a.left - GAP, Style::new().fg(MUTED));
    put(buf, hint_x, top, hint, width(hint), Style::new().fg(MUTED));
    if sessions.is_empty() {
        panel_message(buf, a, top + 2, ("No billed turns in this range", MUTED));
        return;
    }
    if a.width < 76 {
        let nums = [("CONTEXT", 7), ("TURNS", 5), ("COST", 8)];
        let name = a.width - 7 - 5 - 8 - 3 * GAP;
        let cols = Columns::new(&[("SESSION", name)], &nums);
        cols.titles(buf, a.left, top + 1);
        for (i, session) in sessions.iter().enumerate() {
            let y = top + 2 + i as u16;
            let x = cols.text(buf, a.left, y, &[(&session.title, Style::new().fg(TEXT))]);
            cols.numbers(buf, x, y, &[
                (tokens(session.window), Style::new().fg(SOFT)),
                (session.turns.to_string(), Style::new().fg(SOFT)),
                (dollars(session.cost), Style::new().fg(TEXT)),
            ]);
        }
        return;
    }

    // WINDOW, RESUME and WARM are the point of this table, so they always
    // show; READS and CALL (per-call cost) are dropped first, in that
    // order, once the popup is too narrow for them.
    const TURNS: (&str, u16) = ("TURNS", 5);
    const SUBS: (&str, u16) = ("SUBS", 4);
    const HIT: (&str, u16) = ("HIT", 6);
    const MISS: (&str, u16) = ("MISS", 4);
    const COST: (&str, u16) = ("COST", 9);
    const READS: (&str, u16) = ("READS", 7);
    const WINDOW: (&str, u16) = ("WINDOW", 6);
    const CALL: (&str, u16) = ("CALL", 6);
    const RESUME: (&str, u16) = ("RESUME", 7);
    const WARM: (&str, u16) = ("WARM", 4);
    const LAST: (&str, u16) = ("LAST", 4);
    let gap_w = |cols: &[(&str, u16)]| -> u16 { cols.iter().map(|(_, w)| w + GAP).sum() };
    let base = [TURNS, SUBS, HIT, MISS, COST, WINDOW, RESUME, WARM, LAST];
    // Leave room for the text columns at the floor the shrink loop below
    // settles on (chat, place and model; branch can go to zero) before
    // giving up on the softer numeric ones.
    let text_floor = 16 + 14 + 12 + GAP * 3;
    let available = a.width.saturating_sub(text_floor).saturating_sub(gap_w(&base));
    let show_call = CALL.1 + GAP <= available;
    let show_reads = show_call && CALL.1 + GAP + READS.1 + GAP <= available;
    // Narrower still, subagents and misses go before the chat title gets
    // shorter than 16; the cache tab has the misses.
    let core = [TURNS, HIT, COST, WINDOW, RESUME, WARM, LAST];
    let room = a.width.saturating_sub(16 + GAP * 3).saturating_sub(gap_w(&core));
    let show_miss = room >= MISS.1 + GAP;
    let show_subs = room >= MISS.1 + GAP + SUBS.1 + GAP;
    let mut nums: Vec<(&str, u16)> = vec![TURNS];
    if show_subs {
        nums.push(SUBS);
    }
    nums.push(HIT);
    if show_miss {
        nums.push(MISS);
    }
    nums.push(COST);
    if show_reads {
        nums.push(READS);
    }
    nums.push(WINDOW);
    if show_call {
        nums.push(CALL);
    }
    nums.extend([RESUME, WARM, LAST]);
    let nums_w: u16 = gap_w(&nums);
    // A column with nothing in it is left out.
    let widest = |f: &dyn Fn(&SessionRow) -> u16, title: &str, cap: u16| match sessions.iter().map(|s| f(s)).max() {
        Some(0) | None => 0,
        Some(w) => w.max(width(title)).min(cap),
    };
    let mut chat = widest(&|s| width(&s.title), "CHAT", 40);
    let mut place = widest(&|s| width(&s.place), "WHERE", 30);
    let mut branch = widest(&|s| width(&s.branch), "BRANCH", 24);
    let mut model = widest(&|s| width(&s.model), "MODEL", 24);
    // Give up width from the softer columns until everything fits. With the
    // window, resume and warm columns always in `nums`, a narrow popup can
    // need more than branch and model have to give, so where and model go
    // next, and chat gives up everything but a sliver.
    let fits = |c: u16, p: u16, b: u16, m: u16| c + p + b + m + GAP * 3 + nums_w <= a.width;
    while !fits(chat, place, branch, model) {
        if branch > 10 {
            branch -= 1;
        } else if model > 12 {
            model -= 1;
        } else if place > 14 {
            place -= 1;
        } else if chat > 16 {
            chat -= 1;
        } else if branch > 0 {
            branch = 0;
        } else if model > 0 {
            model = 0;
        } else if place > 0 {
            place = 0;
        } else if chat > 4 {
            chat -= 1;
        } else {
            break;
        }
    }
    // Leftover width goes to the chat title.
    let used = chat + place + branch + model + GAP * 3 + nums_w;
    chat += a.width.saturating_sub(used).min(widest(&|s| width(&s.title), "CHAT", 80).saturating_sub(chat));
    let cols = Columns::new(&[("CHAT", chat), ("WHERE", place), ("BRANCH", branch), ("MODEL", model)], &nums);
    cols.titles(buf, a.left, top + 1);

    for (i, s) in sessions.iter().enumerate() {
        let y = top + 2 + i as u16;
        let x = cols.text(buf, a.left, y, &[
            (&s.title, Style::new().fg(TEXT)),
            (&s.place, Style::new().fg(SOFT)),
            (&s.branch, Style::new().fg(MUTED)),
            (&s.model, Style::new().fg(MUTED)),
        ]);
        let dash = |n: usize| if n == 0 { "·".to_string() } else { n.to_string() };
        let priced = |v: Option<f64>, f: fn(f64) -> String| v.map(f).unwrap_or_else(|| "–".into());
        let mut values: Vec<(String, Style)> = vec![(s.turns.to_string(), Style::new().fg(MUTED))];
        if show_subs {
            values.push((dash(s.subagents), Style::new().fg(MUTED)));
        }
        values.push((report::hit_rate(&s.tokens).map(percent).unwrap_or_default(), Style::new().fg(MUTED)));
        if show_miss {
            values.push((dash(s.misses), Style::new().fg(if s.misses > 0 { AMBER } else { MUTED })));
        }
        values.push((dollars(s.cost), Style::new().fg(TEXT).add_modifier(Modifier::BOLD)));
        if show_reads {
            values.push((dollars(s.reads_cost), Style::new().fg(MUTED)));
        }
        values.push((tokens(s.window), Style::new().fg(SOFT)));
        if show_call {
            values.push((priced(s.per_call, cents), Style::new().fg(MUTED)));
        }
        let (warm_text, warm_color) = warm(now, s.own_last);
        values.push((priced(s.resume, dollars), Style::new().fg(TEXT)));
        values.push((warm_text, Style::new().fg(warm_color)));
        values.push((short(now.saturating_sub(s.last)), Style::new().fg(DIM)));
        cols.numbers(buf, x, y, &values);
    }
}

/// `4m` while the chat's own cache is still warm, `cold` once `CACHE_TTL`
/// has passed since its own last turn, or `–` when it hasn't had one in
/// this range (so there's nothing to judge warmth from).
fn warm(now: u64, own_last: u64) -> (String, Color) {
    if own_last == 0 {
        return ("–".into(), MUTED);
    }
    let idle = now.saturating_sub(own_last);
    if idle >= report::CACHE_TTL { ("cold".into(), DIM) } else { (short(report::CACHE_TTL - idle), MINT) }
}

// ── cache ───────────────────────────────────────────────────────────────────

fn cache(buf: &mut Buffer, a: &Area, r: &Report, range: Range, scroll: &mut usize, utc_offset: i64) {
    let c = &r.cache;
    let top = a.top;
    put(buf, a.left, top, &format!("prompt cache · {}", range.label()), a.width, Style::new().fg(MUTED));

    const LABEL: u16 = 10;
    let rows: [(&str, String); 3] = [
        (
            "hit rate",
            match report::hit_rate(&c.tokens) {
                Some(h) => format!(
                    "{} of input tokens read from cache · {} of {}",
                    percent(h),
                    tokens(c.tokens.cache_read),
                    tokens(c.tokens.all_input())
                ),
                None => "no input in this range".into(),
            },
        ),
        (
            "misses",
            format!(
                "{} · {} tokens written to the cache again · about {} more than reading them",
                c.misses.len(),
                tokens(c.recached),
                dollars(c.extra)
            ),
        ),
        ("causes", causes(&c.misses)),
    ];
    for (i, (label, text)) in rows.iter().enumerate() {
        let y = top + 1 + i as u16;
        put(buf, a.left, y, label, LABEL, Style::new().fg(SOFT));
        put(buf, a.left + LABEL, y, text, a.width - LABEL, Style::new().fg(if i == 0 { TEXT } else { MUTED }));
    }

    let top = top + 5;
    let room = (a.bottom.saturating_sub(top + 1)) as usize;
    if room == 0 {
        return;
    }
    *scroll = (*scroll).min(c.misses.len().saturating_sub(room));
    let n = c.misses.len().saturating_sub(*scroll).min(room).max(1);
    let mut title = format!("misses, most recent first · a turn {} after the last one rewrites the cache", short(report::CACHE_TTL));
    if c.misses.len() > room {
        title = format!("misses {}–{} of {}, most recent first", *scroll + 1, *scroll + n, c.misses.len());
    }
    put(buf, a.left, top, &title, a.width, Style::new().fg(MUTED));
    if c.misses.is_empty() {
        put(buf, a.left + 1, top + 1, "no misses in this range", a.width - 1, Style::new().fg(MUTED));
        return;
    }

    const NUMS: [(&str, u16); 2] = [("WRITTEN", 8), ("EXTRA", 8)];
    let nums_w: u16 = NUMS.iter().map(|(_, w)| w + GAP).sum();
    let model = c.misses.iter().map(|m| width(&m.model)).max().unwrap_or(0).clamp(5, 24);
    let cause_w = 28;
    let when_w = 12;
    let chat = a.width.saturating_sub(when_w + model + nums_w + cause_w + GAP * 3).clamp(10, 40);
    let cols = Columns::new(&[("WHEN", when_w), ("CHAT", chat), ("MODEL", model)], &NUMS);
    cols.titles(buf, a.left, top + 1);
    let cause_x = a.left + when_w + chat + model + nums_w + GAP * 3;
    put(buf, cause_x, top + 1, "CAUSE", cause_w, Style::new().fg(DIM));

    let today = clock::local_day(clock::now(), utc_offset);
    for (i, m) in c.misses.iter().skip(*scroll).take(n).enumerate() {
        let y = top + 2 + i as u16;
        let when = if clock::local_day(m.t, utc_offset) == today {
            clock::time_of_day(m.t, utc_offset)
        } else {
            format!("{} {}", clock::date(m.t, utc_offset), clock::time_of_day(m.t, utc_offset))
        };
        let x = cols.text(buf, a.left, y, &[
            (&when, Style::new().fg(MUTED)),
            (&m.title, Style::new().fg(TEXT)),
            (&m.model, Style::new().fg(MUTED)),
        ]);
        cols.numbers(buf, x, y, &[
            (tokens(m.tokens), Style::new().fg(SOFT)),
            (m.extra.map(dollars).unwrap_or_default(), Style::new().fg(TEXT)),
        ]);
        let cause = match &m.cause {
            Cause::Idle(secs) => format!("idle {}", short(*secs)),
            Cause::Switch(from) => format!("switched from {from}"),
        };
        put(buf, cause_x, y, &cause, a.right().saturating_sub(cause_x), Style::new().fg(AMBER));
    }
}

/// `idle 5m–1h 80 · idle over 1h 30 · model switch 10`
fn causes(misses: &[report::Miss]) -> String {
    let mut counts = [0usize; 3];
    for m in misses {
        counts[match m.cause {
            Cause::Idle(s) if s < 3600 => 0,
            Cause::Idle(_) => 1,
            Cause::Switch(_) => 2,
        }] += 1;
    }
    let labels = ["idle 5m–1h", "idle over 1h", "model switch"];
    let parts: Vec<String> = labels.iter().zip(counts).filter(|(_, n)| *n > 0).map(|(l, n)| format!("{l} {n}")).collect();
    if parts.is_empty() { "none".into() } else { parts.join(" · ") }
}

// ── graphs ──────────────────────────────────────────────────────────────────

const GRAPH_H: u16 = 4;
const BLOCKS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
const EIGHTHS: [&str; 8] = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"];

/// Today's cost by time of day, midnight to midnight, with the hours under it.
/// Returns the row of the hour labels.
fn today_graph(buf: &mut Buffer, a: &Area, top: u16, buckets: &[f64]) -> u16 {
    // Widen the buckets until the whole day fits.
    let per = [1, 2, 3, 6].into_iter().find(|k| (buckets.len() / k) as u16 <= a.width).unwrap_or(6);
    let values: Vec<f64> = buckets.chunks(per).map(|c| c.iter().sum()).collect();
    let mins = per as u64 * report::BUCKET_SECS / 60;
    let unit = if mins == 60 { "hour".to_string() } else { format!("{mins} min") };
    let peak = peak(&values, |i| {
        let m = i as u64 * mins;
        format!("at {:02}:{:02}", m / 60, m % 60)
    });
    let axis = graph(buf, a, top, &format!("today · $ per {unit}"), peak, &values, 1, 1);
    for hour in (0..24u64).step_by(3) {
        let x = a.left + (hour * 60 / mins) as u16;
        put(buf, x, axis, &format!("{hour:02}"), 2, Style::new().fg(DIM));
    }
    axis
}

/// One bar per day, oldest on the left. Returns the row of the date labels.
fn days_graph(buf: &mut Buffer, a: &Area, top: u16, days: &[DayCost], range: Range) -> u16 {
    // Leave a gap between bars when there is room for one.
    let n = days.len().min(a.width as usize);
    let step = (a.width / n as u16).clamp(1, 4);
    let shown = &days[days.len() - n..];
    let values: Vec<f64> = shown.iter().map(|d| d.cost).collect();
    let peak = peak(&values, |i| format!("on {}", shown[i].label));
    let title = if range == Range::Cycle { "billing cycle · $ per day".to_string() } else { format!("last {n} days · $ per day") };
    let axis = graph(buf, a, top, &title, peak, &values, step, (step - 1).max(1));
    let after = put(buf, a.left, axis, &shown[0].label, a.width, Style::new().fg(DIM));
    let last = if range == Range::Cycle { shown[n - 1].label.as_str() } else { "today" };
    let x = (a.left + n as u16 * step - 1).saturating_sub(width(last));
    if x > after + 1 {
        put(buf, x, axis, last, width(last), Style::new().fg(DIM));
    }
    axis
}

/// A title row, `GRAPH_H` rows of bars from a zero baseline, and a row left
/// free for labels, whose y is returned. A bar is `bar` columns wide every
/// `step` columns. Bars are eighth blocks, so each row gives eight steps, and
/// any cost above zero shows at least one.
#[allow(clippy::too_many_arguments)]
fn graph(buf: &mut Buffer, a: &Area, top: u16, title: &str, peak: Option<String>, values: &[f64], step: u16, bar: u16) -> u16 {
    let axis = top + 1 + GRAPH_H;
    let x = put(buf, a.left, top, title, a.width, Style::new().fg(MUTED));
    if let Some(p) = peak {
        let w = width(&p);
        if a.right() >= x + GAP + w {
            put(buf, a.right() - w, top, &p, w, Style::new().fg(TEXT));
        }
    }
    let max = values.iter().copied().fold(0.0, f64::max);
    if max <= 0.0 {
        return axis;
    }
    let bottom = top + GRAPH_H;
    for (i, v) in values.iter().enumerate() {
        let x = a.left + i as u16 * step;
        if x >= a.right() {
            break;
        }
        if *v <= 0.0 {
            continue;
        }
        let eighths = ((v / max) * f64::from(GRAPH_H * 8)).round().max(1.0) as u16;
        for row in 0..GRAPH_H {
            let fill = eighths.saturating_sub(row * 8).min(8);
            if fill == 0 {
                break;
            }
            let cell = BLOCKS[fill as usize].repeat(bar as usize);
            put(buf, x, bottom - row, &cell, bar, Style::new().fg(MINT));
        }
    }
    axis
}

/// `peak $2.20 at 14:30`, or None when nothing was spent.
fn peak(values: &[f64], at: impl Fn(usize) -> String) -> Option<String> {
    let (i, v) = values.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))?;
    (*v > 0.0).then(|| format!("peak {} {}", dollars(*v), at(i)))
}

/// A horizontal bar `w` columns wide, filled to `frac` in eighths of a column
/// on a dim track. Anything above zero shows at least an eighth. Returns the x
/// after it.
fn bar(buf: &mut Buffer, x: u16, y: u16, w: u16, frac: f64) -> u16 {
    let eighths = (frac.clamp(0.0, 1.0) * f64::from(w) * 8.0).round() as u16;
    let eighths = if frac > 0.0 { eighths.max(1) } else { 0 };
    let full = eighths / 8;
    put(buf, x, y, &"░".repeat(w as usize), w, Style::new().fg(DIM));
    put(buf, x, y, &"█".repeat(full as usize), w, Style::new().fg(MINT));
    if full < w {
        put(buf, x + full, y, EIGHTHS[(eighths % 8) as usize], 1, Style::new().fg(MINT));
    }
    x + w
}

// ── tables ──────────────────────────────────────────────────────────────────

/// Text columns, left-aligned, then number columns, right-aligned. A text
/// column of width 0 is left out.
struct Columns<'a> {
    text: Vec<(&'a str, u16)>,
    nums: &'a [(&'a str, u16)],
}

impl<'a> Columns<'a> {
    fn new(text: &[(&'a str, u16)], nums: &'a [(&'a str, u16)]) -> Columns<'a> {
        Columns { text: text.to_vec(), nums }
    }

    fn titles(&self, buf: &mut Buffer, left: u16, y: u16) {
        let style = Style::new().fg(DIM);
        let mut x = left;
        for &(title, w) in self.text.iter().filter(|(_, w)| *w > 0) {
            put(buf, x, y, title, w, style);
            x += w + GAP;
        }
        for &(title, w) in self.nums {
            put(buf, x + w.saturating_sub(width(title)), y, title, w, style);
            x += w + GAP;
        }
    }

    /// Returns the x of the first number column.
    fn text(&self, buf: &mut Buffer, left: u16, y: u16, values: &[(&str, Style)]) -> u16 {
        let mut x = left;
        for (&(_, w), &(value, style)) in self.text.iter().zip(values) {
            if w > 0 {
                put(buf, x, y, value, w, style);
                x += w + GAP;
            }
        }
        x
    }

    /// Returns the x after the last number written.
    fn numbers(&self, buf: &mut Buffer, mut x: u16, y: u16, values: &[(String, Style)]) -> u16 {
        for ((value, style), &(_, w)) in values.iter().zip(self.nums) {
            let vw = width(value).min(w);
            put(buf, x + w - vw, y, value, w, *style);
            x += w + GAP;
        }
        x
    }
}

/// Key hints, right-aligned, if they fit after `x`.
fn hints(buf: &mut Buffer, x: u16, right: u16, y: u16, keys: &[(&str, &str)]) {
    let hint_w: u16 = keys.iter().map(|(k, a)| width(k) + 1 + width(a)).sum::<u16>() + 3 * (keys.len() as u16 - 1);
    if right >= x + 4 + hint_w {
        let mut hx = right - hint_w;
        for (i, (k, a)) in keys.iter().enumerate() {
            if i > 0 {
                hx += 3;
            }
            hx = put(buf, hx, y, k, 8, Style::new().fg(TEXT));
            hx = put(buf, hx + 1, y, a, 8, Style::new().fg(DIM));
        }
    }
}

// ── text ────────────────────────────────────────────────────────────────────

/// `$0.42`, `$1,234.56`
pub(crate) fn dollars(d: f64) -> String {
    let cents = (d * 100.0).round() as i64;
    let whole = (cents.abs() / 100).to_string();
    let mut grouped = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(c);
    }
    let sign = if cents < 0 { "-" } else { "" };
    format!("{sign}${grouped}.{:02}", cents.abs() % 100)
}

/// `19¢`, or dollars once it reaches one: `$1.05`.
fn cents(d: f64) -> String {
    if d < 1.0 { format!("{}¢", (d * 100.0).round() as i64) } else { dollars(d) }
}

/// `94%`, `0.5%`, and `<0.1%` for anything above zero that would round to it.
fn percent(frac: f64) -> String {
    let p = frac * 100.0;
    match p {
        p if p <= 0.0 => "0%".into(),
        p if p < 0.1 => "<0.1%".into(),
        p if p < 10.0 => format!("{p:.1}%"),
        p => format!("{p:.0}%"),
    }
}

/// 950, 12k, 2.6M, 1.3B
fn tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{}k", n / 1_000),
        1_000_000..1_000_000_000 => format!("{:.1}M", n as f64 / 1e6),
        _ => format!("{:.1}B", n as f64 / 1e9),
    }
}

/// Seconds as `42s`, `5m`, `3h`, `2d`.
pub(crate) fn short(s: u64) -> String {
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

/// Write `s` in at most `max` columns, ending in `…` when cut. Returns the x
/// after the last column written.
fn put(buf: &mut Buffer, x: u16, y: u16, s: &str, max: u16, style: Style) -> u16 {
    if max == 0 || x >= buf.area.right() || y >= buf.area.bottom() {
        return x;
    }
    let max = max.min(buf.area.right() - x);
    if width(s) <= max {
        return buf.set_stringn(x, y, s, max as usize, style).0;
    }
    let (end, _) = buf.set_stringn(x, y, s, max.saturating_sub(1) as usize, style);
    buf.set_stringn(end, y, "…", 1, style).0
}

fn width(s: &str) -> u16 {
    Span::raw(s).width() as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ridges_share_bucket_boundaries() {
        let session = |contexts: Vec<u64>| ActiveSession {
            id: String::new(),
            title: String::new(),
            cost: 0.0,
            prompts: contexts.len(),
            contexts,
        };
        let sessions = [session(vec![10_000, 10_001, 40_000]), session(vec![15_000, 15_000])];
        let (step, counts) = context_buckets(&sessions, 20);
        assert_eq!(step, 10_000);
        assert_eq!(counts, [vec![1, 1, 0, 1], vec![0, 2, 0, 0]]);
        let heights: Vec<_> = ridge_columns([(1, 0.0), (3, 2.0), (5, 0.0)].into_iter(), 7).collect();
        assert_eq!(heights, [0.0, 0.0, 1.0, 2.0, 1.0, 0.0, 0.0]);

        let heights: Vec<_> = ridge_columns([(4, 4.0), (8, 0.0), (12, 2.0)].into_iter(), 17).collect();
        assert_eq!((heights[0], heights[4], heights[8], heights[12], heights[16]), (0.0, 4.0, 0.0, 2.0, 0.0));
        assert!(heights[1] > 0.0 && heights[1] < 1.0);
        assert!(heights.iter().all(|&height| (0.0..=4.0).contains(&height)));
    }

    #[test]
    fn nearer_session_ridge_covers_the_baseline_behind_it() {
        let session = |title: &str, cost, context| ActiveSession {
            id: String::new(),
            title: title.into(),
            cost,
            contexts: vec![context; 5],
            prompts: 5,
        };
        let sessions = [session("Lead", 3.45, 30_000), session("Other", 2.10, 70_000)];
        let mut buf = Buffer::empty(Rect::new(0, 0, 96, 25));
        let a = Area { left: 2, width: 92, top: 3, bottom: 23 };
        session_chart(&mut buf, &a, &sessions, &mut 0);

        let lead = (a.top..a.bottom).find(|&y| buf[(a.left, y)].symbol() == "L").unwrap();
        let other = (a.top..a.bottom).find(|&y| buf[(a.left, y)].symbol() == "O").unwrap();
        assert!(lead < other);
        assert!((a.left..a.right()).any(|x| buf[(x, lead)].bg == RIDGE_FILL));
        assert!((a.left..a.right()).any(|x| buf[(x, lead)].symbol() == "─"));
        assert!(buf[(a.left, lead)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(a.right() - 5, lead)].fg, RED);
        assert_eq!(buf[(a.right() - 5, other)].fg, AMBER);
    }

    #[test]
    fn formats() {
        assert_eq!(dollars(0.0), "$0.00");
        assert_eq!(dollars(1234.567), "$1,234.57");
        assert_eq!(dollars(1_000_000.0), "$1,000,000.00");
        assert_eq!(percent(0.943), "94%");
        assert_eq!(percent(0.00525), "0.5%");
        assert_eq!(percent(0.0000084), "<0.1%");
        assert_eq!(tokens(1_300_000_000), "1.3B");
        assert_eq!(short(25 * 60), "25m");
    }
}
