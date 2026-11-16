//! What the events add up to: totals and graphs, and over a chosen range, cost
//! by model, by session and what the prompt cache did.

use std::collections::{HashMap, HashSet};

use crate::chats::Chats;
use crate::clock;
use crate::cursor::{Event, Limits, Tokens};

/// Today's graph: ten-minute buckets.
pub const BUCKET_SECS: u64 = 600;
pub const BUCKETS: usize = 144;
/// How many days the history graph can show.
pub const HISTORY_DAYS: i64 = 30;
/// The prompt cache expires after five idle minutes. On Cursor's events the
/// median cache write of a turn jumps from about 2k tokens to about 145k once
/// it comes more than five minutes after the conversation's last turn.
pub const CACHE_TTL: u64 = 300;
/// A turn has to write this much to the cache to count as a miss.
const MISS_MIN_TOKENS: u64 = 20_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Range {
    Today,
    Week,
    Month,
}

impl Range {
    pub fn next(self) -> Range {
        match self {
            Range::Today => Range::Week,
            Range::Week => Range::Month,
            Range::Month => Range::Today,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Range::Today => "today",
            Range::Week => "last 7 days",
            Range::Month => "last 30 days",
        }
    }

    fn start(self, now: u64, utc_offset: i64) -> u64 {
        match self {
            Range::Today => clock::local_midnight(now, utc_offset),
            Range::Week => now.saturating_sub(7 * 86400),
            Range::Month => now.saturating_sub(30 * 86400),
        }
    }
}

#[derive(Default)]
pub struct Report {
    pub today: f64,
    pub last_24h: f64,
    pub week: f64,
    /// Since the billing cycle started, when Cursor said when that was.
    pub cycle: Option<f64>,
    /// Today's cost per ten minutes, from local midnight.
    pub buckets: Vec<f64>,
    /// Cost per day, oldest first, ending today. Starts at the first day with
    /// any turns, at most `HISTORY_DAYS` back.
    pub days: Vec<DayCost>,
    /// Everything below is for the chosen range.
    pub cost: f64,
    pub turns: usize,
    /// Most expensive first.
    pub models: Vec<ModelRow>,
    /// Most expensive first.
    pub sessions: Vec<SessionRow>,
    pub cache: Cache,
}

pub struct DayCost {
    /// `Nov 5`
    pub label: String,
    pub cost: f64,
}

pub struct ModelRow {
    pub model: String,
    pub turns: usize,
    pub cost: f64,
    pub tokens: Tokens,
}

/// A chat, with its subagents' turns folded in.
pub struct SessionRow {
    pub title: String,
    pub place: String,
    pub branch: String,
    /// The model it spent most on.
    pub model: String,
    pub turns: usize,
    pub subagents: usize,
    pub cost: f64,
    pub tokens: Tokens,
    pub misses: usize,
    /// Unix seconds of the last turn, the chat's own or a subagent's.
    pub last: u64,
    /// Unix seconds of the chat's own last turn, or its transcript's
    /// mtime if that's later (an event's own timestamp can lag the end of
    /// a turn, so the live transcript can call a chat warm when the event
    /// alone would call it cold). A subagent may run after it, but reads a
    /// context of its own, so it says nothing about this one going cold.
    pub own_last: u64,
    /// The model of the chat's own last turn, used to price a return to it.
    pub last_model: String,
    /// The estimated current size of the chat's own context. See
    /// `estimate_window`.
    pub window: u64,
    /// What one more tool call would cost to reread the window, at
    /// `last_model`'s fitted rate. None if too few turns have fit one.
    pub per_call: Option<f64>,
    /// What the next turn would cost to write the window again, once the
    /// cache has gone cold.
    pub resume: Option<f64>,
    /// This range's cache-read spend, at each turn's own model's rate.
    pub reads_cost: f64,
}

#[derive(Default)]
pub struct Cache {
    pub tokens: Tokens,
    /// Most recent first.
    pub misses: Vec<Miss>,
    /// Tokens written again by the misses.
    pub recached: u64,
    /// What writing those tokens cost over reading them from the cache, for
    /// the misses whose model has a rate.
    pub extra: f64,
}

pub struct Miss {
    pub t: u64,
    pub title: String,
    pub model: String,
    /// Tokens written to the cache.
    pub tokens: u64,
    pub cause: Cause,
    /// What writing them cost over reading them, when the model has a rate.
    pub extra: Option<f64>,
}

/// $ per token, as Cursor bills a model.
#[derive(Clone, Copy, Debug)]
struct Rate {
    cache_write: f64,
    cache_read: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Cause {
    /// Seconds since the conversation's last turn, past the cache's lifetime.
    Idle(u64),
    /// The previous turn ran on another model, whose cache this one can't read.
    Switch(String),
}

/// The share of input read from the cache.
pub fn hit_rate(t: &Tokens) -> Option<f64> {
    let all = t.all_input();
    (all > 0).then(|| t.cache_read as f64 / all as f64)
}

/// A chat's current context size, estimated from its own last turns (not
/// its subagents', which read a context of their own). A turn's tokens are
/// summed over every call in it, and each call rereads the whole context.
/// On Claude models the uncached input is two tokens a call and two more,
/// so it counts the calls, and the last turn's total input over its calls
/// is the window: on Cursor's events, consecutive turns' estimates agree
/// within 3% at the median. Other models don't count, so the smallest total
/// input among the turns passed in stands in, since every turn makes at
/// least one call. The caller passes the last three, oldest first.
fn estimate_window(model: &str, last_turns: &[Tokens]) -> u64 {
    let counted = last_turns.last().filter(|t| model.starts_with("claude") && t.input >= 4 && t.input % 2 == 0);
    if let Some(t) = counted {
        return t.all_input() / (t.input / 2 - 1);
    }
    last_turns.iter().map(Tokens::all_input).min().unwrap_or(0)
}

fn add(sum: &mut Tokens, t: &Tokens) {
    sum.input += t.input;
    sum.cache_write += t.cache_write;
    sum.cache_read += t.cache_read;
    sum.output += t.output;
}

/// `events` must be oldest first.
pub fn build(events: &[Event], chats: &Chats, limits: Option<&Limits>, range: Range, now: u64, utc_offset: i64) -> Report {
    let midnight = clock::local_midnight(now, utc_offset);
    let from = range.start(now, utc_offset);
    let dollars = |e: &Event| e.cents / 100.0;
    let mut r = Report { buckets: vec![0.0; BUCKETS], cycle: limits.map(|_| 0.0), ..Report::default() };

    let mut by_day: HashMap<i64, f64> = HashMap::new();
    let mut models: HashMap<&str, ModelRow> = HashMap::new();
    // Each chat's row, its cost per model, the subagents seen and its own
    // turns' tokens, oldest first (for estimating its window).
    type Building<'a> = (SessionRow, HashMap<&'a str, f64>, HashSet<&'a str>, Vec<Tokens>);
    let mut sessions: HashMap<&str, Building> = HashMap::new();
    let mut last_turn: HashMap<&str, &Event> = HashMap::new();
    let rates = fit_rates(events);

    for e in events {
        let c = dollars(e);
        *by_day.entry(clock::local_day(e.t, utc_offset)).or_default() += c;
        if e.t + 86400 >= now {
            r.last_24h += c;
        }
        if e.t + 7 * 86400 >= now {
            r.week += c;
        }
        if let Some(cycle) = r.cycle.as_mut().filter(|_| limits.is_some_and(|l| e.t >= l.cycle_start)) {
            *cycle += c;
        }
        if e.t >= midnight {
            r.today += c;
            r.buckets[(((e.t - midnight) / BUCKET_SECS) as usize).min(BUCKETS - 1)] += c;
        }

        // A miss is judged against the conversation's previous turn, which
        // may fall before the range.
        let prev = last_turn.insert(e.conversation.as_str(), e);
        if e.t < from {
            continue;
        }
        r.cost += c;
        r.turns += 1;
        let tokens = e.tokens.unwrap_or_default();
        add(&mut r.cache.tokens, &tokens);

        let m = models.entry(e.model.as_str()).or_insert_with(|| ModelRow {
            model: e.model.clone(),
            turns: 0,
            cost: 0.0,
            tokens: Tokens::default(),
        });
        m.turns += 1;
        m.cost += c;
        add(&mut m.tokens, &tokens);

        let root = chats.root(&e.conversation);
        let chat = chats.chats.get(root);
        let (s, spent, subs, own) = sessions.entry(root).or_insert_with(|| {
            let row = SessionRow {
                title: chat.map(|c| c.title.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| short_id(root)),
                place: chat.map(|c| c.place.clone()).unwrap_or_default(),
                branch: chat.map(|c| c.branch.clone()).unwrap_or_default(),
                model: String::new(),
                turns: 0,
                subagents: 0,
                cost: 0.0,
                tokens: Tokens::default(),
                misses: 0,
                last: 0,
                own_last: 0,
                last_model: String::new(),
                window: 0,
                per_call: None,
                resume: None,
                reads_cost: 0.0,
            };
            (row, HashMap::new(), HashSet::new(), Vec::new())
        });
        s.turns += 1;
        s.cost += c;
        s.last = s.last.max(e.t);
        add(&mut s.tokens, &tokens);
        *spent.entry(e.model.as_str()).or_default() += c;
        if e.conversation == root {
            s.own_last = s.own_last.max(e.t);
            s.last_model = e.model.clone();
            own.push(tokens);
        } else {
            subs.insert(e.conversation.as_str());
        }
        if let Some(rate) = rates.get(e.model.as_str()) {
            s.reads_cost += tokens.cache_read as f64 * rate.cache_read;
        }

        if let Some(cause) = prev.and_then(|p| miss_cause(p, e)) {
            let extra = rates.get(e.model.as_str()).map(|r| tokens.cache_write as f64 * (r.cache_write - r.cache_read));
            s.misses += 1;
            r.cache.recached += tokens.cache_write;
            r.cache.extra += extra.unwrap_or(0.0);
            r.cache.misses.push(Miss { t: e.t, title: s.title.clone(), model: e.model.clone(), tokens: tokens.cache_write, cause, extra });
        }
    }

    r.models = models.into_values().collect();
    r.models.sort_by(|a, b| b.cost.total_cmp(&a.cost));
    r.sessions = sessions
        .into_iter()
        .map(|(root, (mut s, spent, subs, own))| {
            s.model = spent.into_iter().max_by(|a, b| a.1.total_cmp(&b.1)).map(|(m, _)| m.to_string()).unwrap_or_default();
            s.subagents = subs.len();
            // An event's `t` can fall well before a turn actually finishes,
            // so the transcript's own mtime, which Cursor keeps live, can
            // call a chat warm after its last known event would call it cold.
            if let Some(&mtime) = chats.mtimes.get(root) {
                s.own_last = s.own_last.max(mtime);
            }
            s.window = estimate_window(&s.last_model, &own[own.len().saturating_sub(3)..]);
            if let Some(rate) = rates.get(s.last_model.as_str()) {
                s.per_call = Some(s.window as f64 * rate.cache_read);
                s.resume = Some(s.window as f64 * rate.cache_write);
            }
            s
        })
        .collect();
    r.sessions.sort_by(|a, b| b.cost.total_cmp(&a.cost));
    r.cache.misses.reverse();

    let today = clock::local_day(now, utc_offset);
    let first = (today - (HISTORY_DAYS - 1)..=today).find(|n| by_day.contains_key(n)).unwrap_or(today);
    r.days = (first..=today)
        .map(|n| DayCost {
            label: clock::date((n * 86400 - utc_offset) as u64, utc_offset),
            cost: by_day.get(&n).copied().unwrap_or(0.0),
        })
        .collect();
    r
}

/// Why `e` had to write its context to the cache again, if it did.
fn miss_cause(prev: &Event, e: &Event) -> Option<Cause> {
    let written = e.tokens?.cache_write;
    if written < MISS_MIN_TOKENS {
        return None;
    }
    let idle = e.t.saturating_sub(prev.t);
    if idle >= CACHE_TTL {
        Some(Cause::Idle(idle))
    } else if prev.model != e.model {
        Some(Cause::Switch(prev.model.clone()))
    } else {
        None
    }
}

/// Each model's rates, fitted to what Cursor billed for its turns: cost =
/// (input + cache write) × w + cache read × r + output × o. Uncached input is
/// too rare to fit apart, so it shares the cache-write rate. On Cursor's
/// events this fits every turn within a cent.
fn fit_rates(events: &[Event]) -> HashMap<&str, Rate> {
    // The normal equations' sums for each model, and its number of turns.
    type Normal = ([[f64; 3]; 3], [f64; 3], usize);
    let mut sums: HashMap<&str, Normal> = HashMap::new();
    for e in events.iter().filter(|e| e.cents > 0.0) {
        let Some(t) = e.tokens else { continue };
        let x = [(t.input + t.cache_write) as f64, t.cache_read as f64, t.output as f64];
        let (a, b, n) = sums.entry(e.model.as_str()).or_insert(([[0.0; 3]; 3], [0.0; 3], 0));
        for i in 0..3 {
            for (aij, xj) in a[i].iter_mut().zip(x) {
                *aij += x[i] * xj;
            }
            b[i] += x[i] * e.cents / 100.0;
        }
        *n += 1;
    }
    sums.into_iter()
        .filter(|(_, (_, _, n))| *n >= 5)
        .filter_map(|(model, (a, b, _))| {
            let [write, read, _] = solve(a, b)?;
            (write > read && read >= 0.0).then_some((model, Rate { cache_write: write, cache_read: read }))
        })
        .collect()
}

/// Gaussian elimination with partial pivoting. None if singular.
fn solve(mut a: [[f64; 3]; 3], mut b: [f64; 3]) -> Option<[f64; 3]> {
    for c in 0..3 {
        let p = (c..3).max_by(|&i, &j| a[i][c].abs().total_cmp(&a[j][c].abs()))?;
        if a[p][c].abs() < 1e-30 {
            return None;
        }
        a.swap(c, p);
        b.swap(c, p);
        for i in (0..3).filter(|&i| i != c) {
            let f = a[i][c] / a[c][c];
            let pivot = a[c];
            for (aij, pj) in a[i].iter_mut().zip(pivot) {
                *aij -= f * pj;
            }
            b[i] -= f * b[c];
        }
    }
    Some([b[0] / a[0][0], b[1] / a[1][1], b[2] / a[2][2]])
}

fn short_id(id: &str) -> String {
    if id.is_empty() {
        return "no conversation".into();
    }
    format!("chat {}", id.chars().take(8).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chats::Chat;

    const NY: i64 = -5 * 3600;

    fn ts(s: &str) -> u64 {
        clock::parse_ts(s).unwrap()
    }

    fn turn(id: &str, t: &str, conversation: &str, model: &str, cents: f64, write: u64, read: u64) -> Event {
        Event {
            id: id.into(),
            t: ts(t),
            conversation: conversation.into(),
            model: model.into(),
            cents,
            tokens: Some(Tokens { input: 10, cache_write: write, cache_read: read, output: 100 }),
        }
    }

    fn chats() -> Chats {
        let mut c = Chats::default();
        c.chats.insert("a".into(), Chat { title: "Fix the build".into(), place: "tend".into(), branch: "main".into() });
        c.parents.insert("a-sub".into(), "a".into());
        c
    }

    #[test]
    fn totals_and_graphs() {
        let events = [
            turn("1", "2026-11-08T05:00:00Z", "b", "opus", 300.0, 0, 0),
            turn("2", "2026-11-09T05:30:00Z", "a", "opus", 100.0, 0, 0),
            turn("3", "2026-11-09T05:55:00Z", "a", "opus", 50.0, 0, 0),
        ];
        let now = ts("2026-11-09T06:00:00Z");
        let r = build(&events, &chats(), None, Range::Today, now, NY);
        assert_eq!((r.today, r.last_24h, r.week), (1.5, 1.5, 4.5));
        assert_eq!(r.cycle, None);
        // 05:30 UTC is 00:30 in New York, the fourth ten-minute bucket.
        assert_eq!((r.buckets[3], r.buckets[5]), (1.0, 0.5));
        let days: Vec<_> = r.days.iter().map(|d| (d.label.as_str(), d.cost)).collect();
        assert_eq!(days, [("Nov 8", 3.0), ("Nov 9", 1.5)]);
        assert_eq!((r.cost, r.turns), (1.5, 2), "the range is today only");

        let limits = Limits { cycle_start: ts("2026-11-09T05:40:00Z"), ..Limits::default() };
        let r = build(&events, &chats(), Some(&limits), Range::Week, now, NY);
        assert_eq!(r.cycle, Some(0.5));
        assert_eq!(r.cost, 4.5);
    }

    #[test]
    fn subagents_fold_into_their_chat() {
        let events = [
            turn("1", "2026-11-09T05:00:00Z", "a", "opus", 100.0, 0, 0),
            turn("2", "2026-11-09T05:01:00Z", "a-sub", "sonnet", 20.0, 0, 0),
            turn("3", "2026-11-09T05:02:00Z", "a-sub", "sonnet", 20.0, 0, 0),
            turn("4", "2026-11-09T05:03:00Z", "zzzzzzzzzzzz", "opus", 10.0, 0, 0),
        ];
        let r = build(&events, &chats(), None, Range::Week, ts("2026-11-09T06:00:00Z"), NY);
        assert_eq!(r.sessions.len(), 2);
        let s = &r.sessions[0];
        assert_eq!((s.title.as_str(), s.place.as_str(), s.model.as_str()), ("Fix the build", "tend", "opus"));
        assert_eq!((s.turns, s.subagents), (3, 1));
        assert!((s.cost - 1.4).abs() < 1e-9, "{}", s.cost);
        assert_eq!(s.window, 10, "only its own turn counts, not its subagent's");
        assert_eq!(s.own_last, ts("2026-11-09T05:00:00Z"), "the subagent's later turns don't touch it");
        assert_eq!(s.per_call, None, "too few turns to fit a rate");
        assert_eq!(r.sessions[1].title, "chat zzzzzzzz");
        let models: Vec<_> = r.models.iter().map(|m| (m.model.as_str(), m.turns)).collect();
        assert_eq!(models, [("opus", 2), ("sonnet", 2)]);
    }

    #[test]
    fn own_last_takes_the_later_of_the_event_and_the_transcript() {
        let events = [turn("1", "2026-11-09T05:00:00Z", "a", "opus", 100.0, 0, 0)];
        let now = ts("2026-11-09T05:10:00Z");

        // The transcript moved after the event's own timestamp: own_last
        // follows it, so the chat still reads as warm.
        let mut c = chats();
        c.mtimes.insert("a".into(), ts("2026-11-09T05:08:00Z"));
        let r = build(&events, &c, None, Range::Week, now, NY);
        assert_eq!(r.sessions[0].own_last, ts("2026-11-09T05:08:00Z"));

        // A stale or missing mtime never pulls own_last backwards.
        let mut c = chats();
        c.mtimes.insert("a".into(), ts("2026-11-09T04:00:00Z"));
        let r = build(&events, &c, None, Range::Week, now, NY);
        assert_eq!(r.sessions[0].own_last, ts("2026-11-09T05:00:00Z"));
        let r = build(&events, &chats(), None, Range::Week, now, NY);
        assert_eq!(r.sessions[0].own_last, ts("2026-11-09T05:00:00Z"), "no mtime recorded");
    }

    #[test]
    fn cache_misses() {
        let events = [
            turn("1", "2026-11-09T04:00:00Z", "a", "opus", 10.0, 100_000, 0),
            // Two minutes later: warm.
            turn("2", "2026-11-09T04:02:00Z", "a", "opus", 10.0, 2_000, 100_000),
            // Twenty minutes idle: the context is written again.
            turn("3", "2026-11-09T04:22:00Z", "a", "opus", 10.0, 102_000, 0),
            // Straight after, on another model.
            turn("4", "2026-11-09T04:23:00Z", "a", "gpt", 10.0, 90_000, 0),
            // Idle, but writing little: a small new chat, not a miss.
            turn("5", "2026-11-09T05:00:00Z", "a", "gpt", 10.0, 3_000, 0),
        ];
        let r = build(&events, &chats(), None, Range::Week, ts("2026-11-09T06:00:00Z"), NY);
        let causes: Vec<_> = r.cache.misses.iter().map(|m| m.cause.clone()).collect();
        assert_eq!(causes, [Cause::Switch("opus".into()), Cause::Idle(20 * 60)]);
        assert_eq!(r.cache.recached, 192_000);
        assert!(r.cache.misses.iter().all(|m| m.extra.is_none()), "too few turns to fit a rate");
        assert_eq!(r.sessions[0].misses, 2);
        assert_eq!(r.sessions[0].window, 3_010, "the smallest total input among the last three turns");
        assert_eq!(r.sessions[0].per_call, None, "too few turns to fit a rate");
        let hit = hit_rate(&r.cache.tokens).unwrap();
        assert!((hit - 100_000.0 / 397_050.0).abs() < 1e-9, "{hit}");

        // A miss is judged against a turn from before the range.
        let r = build(&events[2..3], &chats(), None, Range::Today, ts("2026-11-09T06:00:00Z"), NY);
        assert!(r.cache.misses.is_empty(), "the first turn seen has nothing to compare with");
        let r = build(&events, &chats(), None, Range::Today, ts("2026-11-09T06:00:00Z"), NY);
        assert_eq!(r.turns, 1, "only 05:00 UTC is today in New York");
    }

    #[test]
    fn rates_fit_the_bill() {
        // Opus as Cursor bills it: $5.25/M written, $0.45/M read, $20.25/M out.
        let (w, rd, o) = (5.25e-6, 0.45e-6, 20.25e-6);
        let events: Vec<Event> = (0..8u64)
            .map(|i| {
                let t = Tokens { input: 4 + i, cache_write: 1_000 + 7_000 * i, cache_read: 190_000 + 9_000 * i * i, output: 60 + 300 * i };
                let dollars = (t.input + t.cache_write) as f64 * w + t.cache_read as f64 * rd + t.output as f64 * o;
                Event { id: i.to_string(), t: 1_000 * i, conversation: "a".into(), model: "opus".into(), cents: dollars * 100.0, tokens: Some(t) }
            })
            .collect();
        let rates = fit_rates(&events);
        let r = rates["opus"];
        assert!((r.cache_write - w).abs() < 1e-12 && (r.cache_read - rd).abs() < 1e-12, "{r:?}");
    }

    #[test]
    fn window_is_the_smallest_of_the_turns_given() {
        // A turn with one tool call reads the context about once; one with
        // many tool calls rereads it several times over.
        let turns = [
            Tokens { input: 0, cache_write: 0, cache_read: 834_000, output: 900 },
            Tokens { input: 0, cache_write: 2_000, cache_read: 417_000, output: 300 },
            Tokens { input: 0, cache_write: 0, cache_read: 419_000, output: 500 },
        ];
        assert_eq!(estimate_window("gpt-5.6", &turns), 419_000);
        assert_eq!(estimate_window("gpt-5.6", &[]), 0, "no own turns yet");
    }

    #[test]
    fn window_divides_a_claude_turn_by_its_calls() {
        // Five calls: two input tokens each and two more.
        let last = Tokens { input: 12, cache_write: 4_692, cache_read: 1_332_691, output: 3_637 };
        let turns = [Tokens { input: 6, cache_write: 1_766, cache_read: 519_243, output: 595 }, last];
        assert_eq!(estimate_window("claude-opus-5-5-high", &turns), 1_337_395 / 5);
        assert_eq!(estimate_window("gpt-5.6", &turns), 521_015, "no call count, so the smallest turn");
    }

    #[test]
    fn window_prices_a_return_with_the_models_fitted_rate() {
        // The same turns as `rates_fit_the_bill`, so the fit is exact.
        let (w, rd, o) = (5.25e-6, 0.45e-6, 20.25e-6);
        let base = ts("2026-11-09T04:00:00Z");
        let events: Vec<Event> = (0..8u64)
            .map(|i| {
                let t = Tokens { input: 4 + i, cache_write: 1_000 + 7_000 * i, cache_read: 190_000 + 9_000 * i * i, output: 60 + 300 * i };
                let dollars = (t.input + t.cache_write) as f64 * w + t.cache_read as f64 * rd + t.output as f64 * o;
                Event { id: i.to_string(), t: base + i * 300, conversation: "a".into(), model: "opus".into(), cents: dollars * 100.0, tokens: Some(t) }
            })
            .collect();
        let now = base + 8 * 300;
        let r = build(&events, &chats(), None, Range::Week, now, NY);
        assert_eq!(r.sessions.len(), 1);
        let s = &r.sessions[0];
        // The smallest total input among turns 5, 6 and 7 (0-indexed), the
        // last three: it falls at turn 5, since cache read grows with i².
        let window = (4 + 5) + (1_000 + 7_000 * 5) + (190_000 + 9_000 * 5 * 5);
        assert_eq!(s.window, window);
        assert_eq!((s.last_model.as_str(), s.own_last), ("opus", base + 7 * 300));
        assert!((s.per_call.unwrap() - window as f64 * rd).abs() < 1e-9, "{:?}", s.per_call);
        assert!((s.resume.unwrap() - window as f64 * w).abs() < 1e-9, "{:?}", s.resume);
        let total_reads: u64 = (0..8u64).map(|i| 190_000 + 9_000 * i * i).sum();
        assert!((s.reads_cost - total_reads as f64 * rd).abs() < 1e-9, "{}", s.reads_cost);
    }
}
