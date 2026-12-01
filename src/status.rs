//! `tend status`: one line for tmux's status bar, then exit. tmux runs this
//! every few seconds, so it never touches the network or the keychain and
//! never writes anything — just the store tend already keeps and a scan of
//! the chats Cursor keeps on disk, both read-only and fast.

use crate::chats::Chats;
use crate::clock;
use crate::cursor::Usage;
use crate::report::{self, Range, SessionRow};
use crate::ui;

/// A chat has to be worth at least this much to resume before it's worth
/// naming in the status bar.
const MIN_RESUME: f64 = 0.50;

/// Prints the status line and returns, or prints nothing if no chat
/// qualifies, so the status bar stays clean.
pub fn run() {
    let usage = Usage::load();
    let events = usage.events();
    let chats = Chats::scan();
    let now = clock::now();
    let utc_offset = clock::local_utc_offset();
    let report = report::build(&events, &chats, usage.limits.as_ref(), Range::Today, now, utc_offset);
    if let Some(line) = line(&report.sessions, now) {
        println!("{line}");
    }
}

/// The line to print, or None if nothing qualifies: among the chats whose
/// cache is warm right now and whose resume would cost at least
/// `MIN_RESUME`, the one going cold soonest, with `+N` for how many more
/// qualify. A pure function of the rows and `now` so it's easy to test.
fn line(sessions: &[SessionRow], now: u64) -> Option<String> {
    let mut qualifying: Vec<(&SessionRow, u64)> = Vec::new();
    for s in sessions {
        if s.own_last == 0 {
            continue;
        }
        let idle = now.saturating_sub(s.own_last);
        if idle >= report::CACHE_TTL {
            continue;
        }
        if !s.resume.is_some_and(|r| r >= MIN_RESUME) {
            continue;
        }
        qualifying.push((s, report::CACHE_TTL - idle));
    }
    qualifying.sort_by_key(|&(_, left)| left);
    let &(soonest, left) = qualifying.first()?;
    let more = qualifying.len() - 1;
    let suffix = if more > 0 { format!(" +{more}") } else { String::new() };
    Some(format!("{} cold in {} · {}{suffix}", truncate(&soonest.title, 18), ui::short(left), ui::dollars(soonest.resume.unwrap_or(0.0))))
}

/// `s`, cut to `max` characters with a trailing `…` when it doesn't fit.
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.truncate(out.trim_end().len());
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(title: &str, own_last: u64, resume: Option<f64>) -> SessionRow {
        SessionRow {
            id: String::new(),
            title: title.into(),
            place: String::new(),
            branch: String::new(),
            model: String::new(),
            turns: 0,
            subagents: 0,
            cost: 0.0,
            tokens: Default::default(),
            misses: 0,
            last: 0,
            own_last,
            last_model: String::new(),
            window: 0,
            per_call: None,
            resume,
            reads_cost: 0.0,
        }
    }

    #[test]
    fn nothing_qualifies() {
        assert_eq!(line(&[], 1_000), None);
        // Idle too long: cold.
        assert_eq!(line(&[row("a", 100, Some(1.0))], 1_000), None);
        // Warm, but too cheap to resume.
        assert_eq!(line(&[row("a", 990, Some(0.49))], 1_000), None);
        // Never had a turn.
        assert_eq!(line(&[row("a", 0, Some(5.0))], 1_000), None);
    }

    #[test]
    fn one_qualifies() {
        let rows = [row("Fix the build", 990, Some(1.14))];
        assert_eq!(line(&rows, 1_000), Some("Fix the build cold in 4m · $1.14".into()));
    }

    #[test]
    fn several_qualify_soonest_first_with_count() {
        let rows = [
            row("Add retries to the worker", 700, Some(2.0)), // idle 300s: already cold
            row("Fix the build", 710, Some(1.14)),             // idle 290s: 10s left, soonest
            row("Graph spend over time", 900, Some(0.75)),    // idle 100s: 200s left
        ];
        // The first row's idle equals CACHE_TTL, so it's already cold and left out.
        assert_eq!(line(&rows, 1_000), Some("Fix the build cold in 10s · $1.14 +1".into()));
    }

    #[test]
    fn below_threshold_is_left_out() {
        let rows = [row("Cheap one", 990, Some(0.4)), row("Pricier one", 900, Some(0.6))];
        assert_eq!(line(&rows, 1_000), Some("Pricier one cold in 3m · $0.60".into()));
    }

    #[test]
    fn long_title_truncates() {
        let rows = [row("A very long chat title that keeps on going", 990, Some(1.0))];
        assert_eq!(line(&rows, 1_000).unwrap(), "A very long chat… cold in 4m · $1.00");
    }
}
