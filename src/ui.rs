//! Layout and text, drawn straight into the buffer over the moving field.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

use crate::flow::{self, Rgb};
use crate::spend::{self, DayCost, Session, Summary};
use crate::watch::Row;

const TEXT: Color = Color::Rgb(0xe4, 0xeb, 0xe6);
const MUTED: Color = Color::Rgb(0x9a, 0xae, 0xa1);
const DIM: Color = Color::Rgb(0x66, 0x7d, 0x70);
const MINT: Color = Color::Rgb(0x74, 0xe0, 0xa6);
const AMBER: Color = Color::Rgb(0xe6, 0xc2, 0x7a);
const SELECTED: Rgb = flow::rgb(0x27, 0x45, 0x36);

const GAP: u16 = 2;
const PREVIEW_MAX: usize = 10;
/// Width of the `you` / `reply` labels in the preview, with their indent.
const LABEL: u16 = 9;

pub struct View<'a> {
    pub rows: &'a [Row],
    pub selected: usize,
    pub windows: usize,
    pub loading: bool,
    pub error: Option<&'a str>,
    /// Show spend instead of panes.
    pub spend_mode: bool,
    pub spend: Option<&'a Summary>,
    pub t: f32,
}

pub fn draw(frame: &mut Frame, field: &mut flow::Field, view: &View) {
    let area = frame.area();
    let buf = frame.buffer_mut();
    field.paint(buf, area, view.t);
    if area.width < 30 || area.height < 8 {
        return;
    }
    let now = Instant::now();
    let left = area.x + 2;
    let width = area.width - 4;
    let right = left + width;

    if view.spend_mode {
        draw_spend(buf, left, width, area, view);
        return;
    }
    header(buf, left, right, area.y + 1, view);

    // Rows: pad, header, gap, column titles, table…, gap, preview title,
    // [your prompt, gap], preview…, pad
    let asked = view.rows.get(view.selected).and_then(|r| r.prompt.as_ref());
    let body = (area.height as usize).saturating_sub(7 + if asked.is_some() { 2 } else { 0 });
    let preview_n = match view.rows.get(view.selected) {
        Some(r) => r.preview.len().min(PREVIEW_MAX).min(body.saturating_sub(view.rows.len()).max(body / 3)),
        None => 0,
    };
    let table_n = body.saturating_sub(preview_n).min(view.rows.len()).max(1);
    let table_top = area.y + 3;

    let panel = Rect::new(left - 1, table_top, width + 2, table_n as u16 + 1);
    shade(buf, panel, 0.42, flow::FLOOR);

    if view.loading || view.error.is_some() || view.rows.is_empty() {
        let (msg, color) = match (view.loading, view.error) {
            (true, _) => ("reading tmux…", MUTED),
            (_, Some(e)) => (e, AMBER),
            _ => ("no panes", MUTED),
        };
        put(buf, left + 1, table_top + 1, msg, width - 1, Style::new().fg(color));
        return;
    }

    let cols = Columns::fit(view.rows, width, now);
    cols.titles(buf, left, table_top);
    let offset = view.selected.saturating_sub(table_n - 1);
    for (i, row) in view.rows.iter().enumerate().skip(offset).take(table_n) {
        let y = table_top + 1 + (i - offset) as u16;
        let selected = i == view.selected;
        if selected {
            shade(buf, Rect::new(left - 1, y, width + 2, 1), 0.85, SELECTED);
            put(buf, left - 1, y, "▌", 1, Style::new().fg(MINT));
        }
        cols.row(buf, left, y, row, selected, now);
    }

    // A peek at the selected pane, right under the table: what you last asked
    // and what it last said, so a question can be read without jumping there.
    if let Some(row) = view.rows.get(view.selected).filter(|_| preview_n > 0) {
        let top = table_top + 2 + table_n as u16;
        let extra = if asked.is_some() { 2 } else { 0 };
        shade(buf, Rect::new(left - 1, top, width + 2, preview_n as u16 + 1 + extra), 0.55, flow::FLOOR);
        let mut x = put(buf, left, top, "▾ ", 2, Style::new().fg(MINT));
        x = put(buf, x, top, &row.target, width, Style::new().fg(TEXT).add_modifier(Modifier::BOLD));
        put(buf, x + GAP, top, &row.agent, right.saturating_sub(x + GAP), Style::new().fg(MUTED));

        let label = Style::new().fg(MINT).add_modifier(Modifier::BOLD);
        let body_x = left + LABEL;
        let body_w = width - LABEL;
        let mut y = top + 1;
        if let Some(prompt) = asked {
            put(buf, left + 2, y, "you", LABEL, label);
            let when = prompt.at.and_then(|at| SystemTime::now().duration_since(at).ok()).map(|d| format!("{} ago", short(d)));
            let when_w = when.as_deref().map_or(0, |w| self::width(w) + GAP);
            let text = prompt.text.split_whitespace().collect::<Vec<_>>().join(" ");
            put(buf, body_x, y, &text, body_w.saturating_sub(when_w), Style::new().fg(TEXT));
            if let Some(when) = when {
                let w = self::width(&when);
                put(buf, right - w, y, &when, w, Style::new().fg(DIM));
            }
            y += 2;
        }
        let lines = &row.preview[row.preview.len() - preview_n..];
        for (i, line) in lines.iter().enumerate() {
            if asked.is_some() {
                if i == 0 {
                    put(buf, left + 2, y, "reply", LABEL, label);
                }
                put(buf, body_x, y, line, body_w, Style::new().fg(MUTED));
            } else {
                put(buf, left, y, "│", 1, Style::new().fg(DIM));
                put(buf, left + 2, y, line, width - 2, Style::new().fg(MUTED));
            }
            y += 1;
        }
    }
}

fn header(buf: &mut Buffer, left: u16, right: u16, y: u16, view: &View) {
    let mut x = put(buf, left, y, "tend", 4, Style::new().fg(TEXT).add_modifier(Modifier::BOLD));
    if !view.loading {
        let agents = view.rows.iter().filter(|r| r.is_agent).count();
        let stats = format!(
            "{} panes · {} windows · {} agents",
            view.rows.len(),
            view.windows,
            agents
        );
        x = put(buf, x + 3, y, &stats, right.saturating_sub(x + 3), Style::new().fg(MUTED));
    }

    hints(buf, x, right, y, &[("j k", "move"), ("⏎", "jump"), ("s", "spend"), ("q", "close")]);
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

struct Columns {
    target: u16,
    agent: u16,
    place: u16,
    branch: u16,
    state: u16,
    last: u16,
}

impl Columns {
    fn fit(rows: &[Row], total: u16, now: Instant) -> Columns {
        let widest = |f: &dyn Fn(&Row) -> u16, title: &str, cap: u16| {
            rows.iter().map(f).max().unwrap_or(0).max(width(title)).min(cap)
        };
        let mut c = Columns {
            target: widest(&|r| width(&r.target), "TARGET", 16),
            agent: widest(&|r| width(&r.agent), "AGENT", 14),
            place: widest(&|r| width(&r.place), "WHERE", 32),
            branch: widest(&|r| width(&r.branch), "BRANCH", 26),
            state: widest(&|r| width(&state_text(r, now).1) + 2, "STATE", 14),
            last: 0,
        };
        // Give up width from the softer columns until the last line has room.
        let fixed = |c: &Columns| c.target + c.agent + c.place + c.branch + c.state + GAP * 5;
        let min_last = 16;
        while fixed(&c) + min_last > total {
            if c.place > 14 && c.place >= c.branch {
                c.place -= 1;
            } else if c.branch > 10 {
                c.branch -= 1;
            } else if c.branch > 0 {
                c.branch = 0;
            } else {
                break;
            }
        }
        c.last = total.saturating_sub(fixed(&c));
        c
    }

    fn titles(&self, buf: &mut Buffer, left: u16, y: u16) {
        let style = Style::new().fg(DIM);
        let mut x = left;
        for (title, w) in self.cells(["TARGET", "AGENT", "WHERE", "BRANCH", "STATE", "LAST LINE"]) {
            put(buf, x, y, title, w, style);
            x += w + GAP;
        }
    }

    fn row(&self, buf: &mut Buffer, left: u16, y: u16, row: &Row, selected: bool, now: Instant) {
        let text = if selected { TEXT } else { Color::Rgb(0xcf, 0xd9, 0xd2) };
        let mut x = left;
        let mut next = |w: u16| {
            let at = x;
            if w > 0 {
                x += w + GAP;
            }
            at
        };

        let at = next(self.target);
        put(buf, at, y, &row.target, self.target, Style::new().fg(text));

        let at = next(self.agent);
        let agent = if row.is_agent {
            Style::new().fg(TEXT).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(MUTED)
        };
        put(buf, at, y, &row.agent, self.agent, agent);

        let at = next(self.place);
        put(buf, at, y, &row.place, self.place, Style::new().fg(text));

        let at = next(self.branch);
        if self.branch > 0 {
            put(buf, at, y, &row.branch, self.branch, Style::new().fg(MUTED));
        }

        let at = next(self.state);
        let (active, label) = state_text(row, now);
        let dot = if active { MINT } else { AMBER };
        put(buf, at, y, "●", 1, Style::new().fg(dot));
        put(buf, at + 2, y, &label, self.state - 2, Style::new().fg(if active { MINT } else { text }));

        let at = next(self.last);
        put(buf, at, y, &row.last_line, self.last, Style::new().fg(MUTED));
    }

    fn cells<'a>(&self, titles: [&'a str; 6]) -> impl Iterator<Item = (&'a str, u16)> {
        let widths = [self.target, self.agent, self.place, self.branch, self.state, self.last];
        titles.into_iter().zip(widths).filter(|(_, w)| *w > 0)
    }
}

/// Today's agent spend: totals in the header, then one row per conversation,
/// most recent first.
fn draw_spend(buf: &mut Buffer, left: u16, width: u16, area: Rect, view: &View) {
    let right = left + width;
    let y = area.y + 1;
    let mut x = put(buf, left, y, "tend", 4, Style::new().fg(TEXT).add_modifier(Modifier::BOLD));
    x = put(buf, x + 3, y, "spend", 5, Style::new().fg(MINT));
    let spend = view.spend.filter(|s| s.error.is_none());
    if let Some(s) = spend {
        let stats = format!(
            "{} today · {} last hour · {} last 10 min",
            dollars(s.today),
            dollars(s.last_hour),
            dollars(s.last_10m)
        );
        x = put(buf, x + 3, y, &stats, right.saturating_sub(x + 3), Style::new().fg(MUTED));
        if s.unpriced > 0 {
            let note = format!("{} unpriced", s.unpriced);
            x = put(buf, x + 3, y, &note, right.saturating_sub(x + 3), Style::new().fg(AMBER));
        }
    }
    hints(buf, x, right, y, &[("s", "panes"), ("q", "close")]);

    // Graphs above the table, as height allows: today first, then past days.
    let mut top = area.y + 3;
    if let Some(s) = spend {
        if area.height >= 20 && !s.buckets.is_empty() {
            top = today_graph(buf, left, width, top, &s.buckets) + 2;
        }
        if area.height >= 28 && s.days.len() > 1 {
            top = days_graph(buf, left, width, top, &s.days) + 2;
        }
    }
    let sessions = spend.map(|s| s.sessions.as_slice()).unwrap_or(&[]);
    let room = (area.y + area.height).saturating_sub(top + 2) as usize;
    let n = sessions.len().min(room).max(1);
    shade(buf, Rect::new(left - 1, top, width + 2, n as u16 + 1), 0.42, flow::FLOOR);

    let msg = match view.spend {
        None => Some(("reading the spend log…", MUTED)),
        Some(s) => match &s.error {
            Some(e) => Some((e.as_str(), AMBER)),
            None if s.sessions.is_empty() => Some(("no agent turns logged today", MUTED)),
            None => None,
        },
    };
    if let Some((msg, color)) = msg {
        put(buf, left + 1, top + 1, msg, width - 1, Style::new().fg(color));
        return;
    }

    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let cols = SpendColumns::fit(sessions, width);
    cols.titles(buf, left, top);
    for (i, s) in sessions.iter().take(room).enumerate() {
        cols.row(buf, left, top + 1 + i as u16, s, now);
    }
}

const GRAPH_H: u16 = 4;
const BLOCKS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// Today's cost by time of day, midnight to midnight, with the hours under it.
/// Returns the row of the hour labels.
fn today_graph(buf: &mut Buffer, left: u16, width: u16, top: u16, buckets: &[f64]) -> u16 {
    // Widen the buckets until the whole day fits.
    let per = [1, 2, 3, 6].into_iter().find(|k| (buckets.len() / k) as u16 <= width).unwrap_or(6);
    let values: Vec<f64> = buckets.chunks(per).map(|c| c.iter().sum()).collect();
    let mins = per as u64 * spend::BUCKET_SECS / 60;
    let unit = if mins == 60 { "hour".to_string() } else { format!("{mins} min") };
    let peak = peak(&values, |i| {
        let m = i as u64 * mins;
        format!("at {:02}:{:02}", m / 60, m % 60)
    });
    let axis = graph(buf, left, width, top, &format!("today · $ per {unit}"), peak, &values, 1, 1);
    for hour in (0..24u64).step_by(3) {
        let x = left + (hour * 60 / mins) as u16;
        put(buf, x, axis, &format!("{hour:02}"), 2, Style::new().fg(DIM));
    }
    axis
}

/// One bar per day, oldest on the left. Returns the row of the date labels.
fn days_graph(buf: &mut Buffer, left: u16, width: u16, top: u16, days: &[DayCost]) -> u16 {
    // At least one column of gap between bars, and at most three of bar.
    let n = days.len().min((width / 2) as usize);
    let step = (width / n as u16).clamp(2, 4);
    let shown = &days[days.len() - n..];
    let values: Vec<f64> = shown.iter().map(|d| d.cost).collect();
    let peak = peak(&values, |i| format!("on {}", date(&shown[i])));
    let axis = graph(buf, left, width, top, &format!("last {n} days · $ per day"), peak, &values, step, step - 1);
    let first = date(&shown[0]);
    let after = put(buf, left, axis, &first, width, Style::new().fg(DIM));
    let today = "today";
    let x = (left + n as u16 * step - 1).saturating_sub(self::width(today));
    if x > after + 1 {
        put(buf, x, axis, today, self::width(today), Style::new().fg(DIM));
    }
    axis
}

/// A title row, `GRAPH_H` rows of bars from a zero baseline, and a row left
/// free for labels, whose y is returned. A bar is `bar` columns wide every
/// `step` columns. Bars are eighth blocks, so each row gives eight steps, and
/// any cost above zero shows at least one.
#[allow(clippy::too_many_arguments)]
fn graph(
    buf: &mut Buffer,
    left: u16,
    width: u16,
    top: u16,
    title: &str,
    peak: Option<String>,
    values: &[f64],
    step: u16,
    bar: u16,
) -> u16 {
    let axis = top + 1 + GRAPH_H;
    shade(buf, Rect::new(left - 1, top, width + 2, GRAPH_H + 2), 0.42, flow::FLOOR);
    let x = put(buf, left, top, title, width, Style::new().fg(MUTED));
    if let Some(p) = peak {
        let w = self::width(&p);
        if left + width >= x + GAP + w {
            put(buf, left + width - w, top, &p, w, Style::new().fg(TEXT));
        }
    }
    let max = values.iter().copied().fold(0.0, f64::max);
    if max <= 0.0 {
        return axis;
    }
    let bottom = top + GRAPH_H;
    for (i, v) in values.iter().enumerate() {
        let x = left + i as u16 * step;
        if x >= left + width {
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

/// `Nov 5`
fn date(d: &DayCost) -> String {
    format!("{} {}", MONTHS[(d.month - 1).clamp(0, 11) as usize], d.day)
}

struct SpendColumns {
    place: u16,
    branch: u16,
    model: u16,
}

/// Width of each number column: cache read, cache write, output, cost, last.
const NUMBERS: [(&str, u16); 5] = [("READ", 6), ("WRITE", 6), ("OUT", 6), ("COST", 9), ("LAST", 4)];

impl SpendColumns {
    fn fit(sessions: &[Session], total: u16) -> SpendColumns {
        let widest = |f: &dyn Fn(&Session) -> u16, title: &str, cap: u16| {
            sessions.iter().map(f).max().unwrap_or(0).max(width(title)).min(cap)
        };
        let mut c = SpendColumns {
            place: widest(&|s| width(&s.place), "WHERE", 32),
            branch: widest(&|s| width(&s.branch), "BRANCH", 26),
            model: widest(&|s| width(&s.model), "MODEL", 28),
        };
        let numbers: u16 = NUMBERS.iter().map(|(_, w)| w + GAP).sum();
        while c.place + c.branch + c.model + GAP * 3 + numbers > total {
            if c.branch > 10 {
                c.branch -= 1;
            } else if c.branch > 0 {
                c.branch = 0;
            } else if c.place > 14 && c.place >= c.model {
                c.place -= 1;
            } else if c.model > 12 {
                c.model -= 1;
            } else {
                break;
            }
        }
        c
    }

    fn titles(&self, buf: &mut Buffer, left: u16, y: u16) {
        let style = Style::new().fg(DIM);
        let mut x = left;
        for (title, w) in [("WHERE", self.place), ("BRANCH", self.branch), ("MODEL", self.model)] {
            if w > 0 {
                put(buf, x, y, title, w, style);
                x += w + GAP;
            }
        }
        for (title, w) in NUMBERS {
            put(buf, x + w - self::width(title), y, title, w, style);
            x += w + GAP;
        }
    }

    fn row(&self, buf: &mut Buffer, left: u16, y: u16, s: &Session, now: u64) {
        let text = Style::new().fg(Color::Rgb(0xcf, 0xd9, 0xd2));
        let mut x = left;
        for (value, w, style) in [
            (&s.place, self.place, text),
            (&s.branch, self.branch, Style::new().fg(MUTED)),
            (&s.model, self.model, Style::new().fg(MUTED)),
        ] {
            if w > 0 {
                put(buf, x, y, value, w, style);
                x += w + GAP;
            }
        }
        // `≥` when some turns couldn't be priced, `~` when a rate was borrowed
        // from another effort level of the same model.
        let mark = if s.partial { "≥" } else if s.estimated { "~" } else { "" };
        let cost_style = if s.partial { Style::new().fg(AMBER) } else { Style::new().fg(TEXT).add_modifier(Modifier::BOLD) };
        let cells = [
            (tokens(s.cache_read), Style::new().fg(MUTED)),
            (tokens(s.cache_write), Style::new().fg(MUTED)),
            (tokens(s.output), Style::new().fg(MUTED)),
            (format!("{mark}{}", dollars(s.cost)), cost_style),
            (short(Duration::from_secs(now.saturating_sub(s.last))), Style::new().fg(DIM)),
        ];
        for ((value, style), (_, w)) in cells.into_iter().zip(NUMBERS) {
            let vw = self::width(&value).min(w);
            put(buf, x + w - vw, y, &value, w, style);
            x += w + GAP;
        }
    }
}

fn dollars(d: f64) -> String {
    format!("${d:.2}")
}

/// 950, 12k, 2.6M
fn tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{}k", n / 1_000),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

fn state_text(row: &Row, now: Instant) -> (bool, String) {
    match row.quiet_for(now) {
        None => (true, "active".into()),
        Some(d) => {
            let approx = if row.estimated { "~" } else { "" };
            (false, format!("quiet {approx}{}", short(d)))
        }
    }
}

fn short(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

/// Darken or tint a region, keeping the field's texture underneath.
fn shade(buf: &mut Buffer, area: Rect, k: f32, toward: Rgb) {
    let area = area.intersection(buf.area);
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &mut buf[(x, y)];
            let fg = flow::mix(flow::from_color(cell.fg), toward, k);
            let bg = flow::mix(flow::from_color(cell.bg), toward, k);
            cell.set_fg(flow::color(fg));
            cell.set_bg(flow::color(bg));
        }
    }
}

/// Write `s` in at most `max` columns, ending in `…` when cut. Returns the x
/// after the last column written. The cell background is left as the field.
fn put(buf: &mut Buffer, x: u16, y: u16, s: &str, max: u16, style: Style) -> u16 {
    if max == 0 || x >= buf.area.right() {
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
