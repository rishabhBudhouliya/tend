//! One refresh a second: list panes, read the process tree, capture each pane
//! and work out how long it has been quiet.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::git;
use crate::procs::Procs;
use crate::prompts::{Prompt, Prompts};
use crate::spend::{self, Spend};
use crate::tmux;

/// A pane whose screen changed this recently is `active`.
pub const ACTIVE_WINDOW: Duration = Duration::from_secs(5);
const PREVIEW_LINES: usize = 10;

pub struct Row {
    pub id: String,
    pub session: String,
    pub target: String,
    pub agent: String,
    pub is_agent: bool,
    pub place: String,
    pub branch: String,
    /// When the pane's screen last changed, as far as we know.
    pub changed: Instant,
    /// `changed` came from the window's activity time, not from watching the pane.
    pub estimated: bool,
    pub last_line: String,
    pub preview: Vec<String>,
    /// The last prompt you sent the agent in this pane, if it can be found.
    pub prompt: Option<Prompt>,
}

impl Row {
    pub fn quiet_for(&self, now: Instant) -> Option<Duration> {
        let quiet = now.saturating_duration_since(self.changed);
        (quiet >= ACTIVE_WINDOW).then_some(quiet)
    }
}

pub struct Snapshot {
    pub rows: Vec<Row>,
    pub windows: usize,
    pub error: Option<String>,
    pub spend: spend::Summary,
}

struct Track {
    hash: u64,
    changed: Instant,
    estimated: bool,
}

/// Runs until the receiver is dropped, which happens when the popup closes.
pub fn spawn(tx: Sender<Snapshot>) {
    thread::spawn(move || {
        let mut tracks: HashMap<String, Track> = HashMap::new();
        let mut prompts = Prompts::default();
        let mut spend = Spend::new();
        // The table first, without prompts: the first read of claude's
        // history is the whole file. Prompts follow straight after.
        let mut first = refresh(&mut tracks, None);
        first.spend = spend_summary(&mut spend);
        if tx.send(first).is_err() {
            return;
        }
        loop {
            let started = Instant::now();
            let mut snap = refresh(&mut tracks, Some(&mut prompts));
            snap.spend = spend_summary(&mut spend);
            if tx.send(snap).is_err() {
                return;
            }
            thread::sleep(Duration::from_secs(1).saturating_sub(started.elapsed()));
        }
    });
}

fn refresh(tracks: &mut HashMap<String, Track>, mut prompts: Option<&mut Prompts>) -> Snapshot {
    let panes = match tmux::list_panes() {
        Ok(p) => p,
        Err(e) => return Snapshot { rows: vec![], windows: 0, error: Some(e.to_string()), spend: Default::default() },
    };

    // ps, the captures and new prompt history are independent; run them together.
    let (procs, captures) = thread::scope(|s| {
        let procs = s.spawn(Procs::snapshot);
        if let Some(p) = prompts.as_deref_mut() {
            s.spawn(|| p.update());
        }
        let captures: Vec<_> = panes
            .iter()
            .map(|p| s.spawn(|| tmux::capture(&p.id).unwrap_or_default()))
            .collect();
        let captures: Vec<String> = captures.into_iter().map(|h| h.join().unwrap_or_default()).collect();
        (procs.join().unwrap_or_default(), captures)
    });

    let now = Instant::now();
    let now_unix = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let windows = panes.iter().map(|p| p.window.as_str()).collect::<HashSet<_>>().len();

    let agents: Vec<Option<(&str, u32)>> = panes.iter().map(|p| procs.agent_under(p.pid)).collect();
    let cursor: Vec<u32> = agents.iter().flatten().filter(|(a, _)| *a == "cursor-agent").map(|&(_, pid)| pid).collect();
    if let Some(p) = prompts.as_deref_mut() {
        p.find_chats(&cursor);
        p.retain(|pid| cursor.contains(&pid));
    }
    let prompts = prompts.as_deref();

    // Run in a pane rather than the popup, `tend` would list itself.
    let me = std::process::id();
    let mut rows: Vec<Row> = panes
        .iter()
        .zip(captures)
        .zip(agents)
        .filter(|((pane, _), _)| !procs.is_under(me, pane.pid))
        .map(|((pane, screen), agent)| {
            let hash = {
                let mut h = DefaultHasher::new();
                screen.hash(&mut h);
                h.finish()
            };
            let track = tracks.entry(pane.id.clone()).or_insert_with(|| {
                // First sight: no history, so start from the window's time.
                let ago = Duration::from_secs(now_unix.saturating_sub(pane.window_activity));
                Track { hash, changed: now.checked_sub(ago).unwrap_or(now), estimated: true }
            });
            if track.hash != hash {
                track.hash = hash;
                track.changed = now;
                track.estimated = false;
            }

            let (place, branch) = place_and_branch(&pane.path);
            let lines = without_input_box(trimmed_lines(&screen));
            Row {
                id: pane.id.clone(),
                session: pane.session.clone(),
                target: pane.target.clone(),
                agent: agent.map(|(a, _)| a.to_string()).unwrap_or_else(|| pane.command.clone()),
                is_agent: agent.is_some(),
                place,
                branch,
                changed: track.changed,
                estimated: track.estimated,
                last_line: last_meaningful(&lines).to_string(),
                preview: lines[lines.len().saturating_sub(PREVIEW_LINES)..].iter().map(|s| s.to_string()).collect(),
                prompt: agent.zip(prompts).and_then(|((a, pid), p)| p.last(a, pid)),
            }
        })
        .collect();

    let live: HashSet<&str> = panes.iter().map(|p| p.id.as_str()).collect();
    tracks.retain(|id, _| live.contains(id.as_str()));

    // Longest quiet first; ties keep tmux order.
    rows.sort_by_key(|r| r.changed);
    Snapshot { rows, windows, error: None, spend: Default::default() }
}

fn spend_summary(spend: &mut Spend) -> spend::Summary {
    let mut summary = spend.update();
    for session in &mut summary.sessions {
        (session.place, session.branch) = place_and_branch(std::path::Path::new(&session.workspace));
    }
    summary
}

fn place_and_branch(path: &std::path::Path) -> (String, String) {
    match git::locate(path) {
        Some(g) => {
            let place = match g.worktree {
                Some(wt) if wt != g.repo => format!("{} › {}", g.repo, wt),
                _ => g.repo,
            };
            (place, g.branch)
        }
        None => (short_path(path), String::new()),
    }
}

/// `~/a/b/c` -> `~/…/b/c`
fn short_path(path: &std::path::Path) -> String {
    let full = path.display().to_string();
    let home = std::env::var("HOME").unwrap_or_default();
    let full = match full.strip_prefix(&home) {
        Some(rest) if !home.is_empty() => format!("~{rest}"),
        _ => full,
    };
    let parts: Vec<&str> = full.split('/').collect();
    if parts.len() <= 3 {
        return full;
    }
    format!("{}/…/{}", parts[0], parts[parts.len() - 2..].join("/"))
}

/// Lines with trailing blanks removed, both per line and at the bottom.
fn trimmed_lines(screen: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = screen.lines().map(str::trim_end).collect();
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines
}

/// Agents end their screen in an input box drawn between two rules, with a
/// status bar under it: the same few lines in every agent pane. Cut from the
/// box's top rule down. A permission prompt has a single rule above it, not a
/// pair around one or two lines, so it is kept.
fn without_input_box(mut lines: Vec<&str>) -> Vec<&str> {
    let tail = lines.len().saturating_sub(12);
    let rules: Vec<usize> = (tail..lines.len()).filter(|&i| is_rule(lines[i])).collect();
    let top = rules.windows(2).rev().find(|w| (2..=4).contains(&(w[1] - w[0]))).map(|w| w[0]);
    if let Some(top) = top {
        lines.truncate(top);
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
    }
    lines
}

/// The last line that says something, skipping right-aligned hints.
fn last_meaningful<'a>(lines: &[&'a str]) -> &'a str {
    let has_text = |l: &&&str| l.chars().any(char::is_alphanumeric);
    lines
        .iter()
        .rev()
        .find(|l| has_text(l) && indent(l) < 20)
        .or_else(|| lines.iter().rev().find(has_text))
        .map(|l| l.trim())
        .unwrap_or("")
}

fn is_rule(line: &str) -> bool {
    let line = line.trim();
    line.chars().count() >= 10 && line.chars().all(|c| matches!(c, '─' | '━' | '═' | '▄' | '▀' | '-'))
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

#[cfg(test)]
mod tests {
    use super::{last_meaningful, without_input_box};

    fn cut<'a>(lines: &[&'a str]) -> Vec<&'a str> {
        without_input_box(lines.to_vec())
    }

    #[test]
    fn skips_agent_chrome() {
        let claude = [
            "⏺ The push went through.",
            "",
            "✻ Sautéed for 14s · done 2:09 PM",
            "                                        new task? /clear to save 330.6k tokens",
            "────────────────────────────────────────",
            "❯",
            "────────────────────────────────────────",
            "  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents",
        ];
        assert_eq!(cut(&claude).len(), 4);
        assert_eq!(last_meaningful(&cut(&claude)), "✻ Sautéed for 14s · done 2:09 PM");

        let cursor = [
            "  3. PR 2: exit codes, with 2 for bad flags.",
            "",
            " ▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄",
            "  → Add a follow-up",
            " ▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀",
            "  Claude Opus 5.5 1M High · MAX · 65.2%",
            "  ~/frontierx",
        ];
        assert_eq!(cut(&cursor), ["  3. PR 2: exit codes, with 2 for bad flags."]);

        let shell = ["$ ls", "Cargo.toml  src"];
        assert_eq!(last_meaningful(&cut(&shell)), "Cargo.toml  src");
    }

    #[test]
    fn keeps_permission_prompt() {
        let prompt = [
            "⏺ Bash(rm -rf build)",
            "────────────────────────────────────────",
            " Bash command",
            "   rm -rf build",
            " Do you want to proceed?",
            " ❯ 1. Yes",
            "   2. No",
        ];
        assert_eq!(cut(&prompt).len(), prompt.len());
        assert_eq!(last_meaningful(&prompt), "2. No");
    }
}
