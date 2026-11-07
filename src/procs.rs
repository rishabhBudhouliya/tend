//! Naming the agent in a pane from the process tree.
//!
//! `pane_current_command` says `node` for cursor-agent, so walk down from the
//! pane's shell and look at each process's argv instead.

use std::collections::{HashMap, VecDeque};
use std::process::Command;

const AGENTS: &[&str] = &[
    "cursor-agent", "claude", "codex", "aider", "gemini", "opencode", "goose", "amp", "crush",
];
const INTERPRETERS: &[&str] = &["node", "bun", "deno", "python", "python3"];

#[derive(Default)]
pub struct Procs {
    children: HashMap<u32, Vec<u32>>,
    args: HashMap<u32, String>,
}

impl Procs {
    /// One `ps` call for the whole refresh.
    pub fn snapshot() -> Procs {
        let mut procs = Procs::default();
        let Ok(out) = Command::new("ps").args(["-A", "-o", "pid=,ppid=,args="]).output() else {
            return procs;
        };
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut f = line.split_whitespace();
            let (Some(pid), Some(ppid)) = (f.next(), f.next()) else { continue };
            let (Ok(pid), Ok(ppid)) = (pid.parse::<u32>(), ppid.parse::<u32>()) else { continue };
            procs.children.entry(ppid).or_default().push(pid);
            procs.args.insert(pid, f.collect::<Vec<_>>().join(" "));
        }
        procs
    }

    /// Whether `pid` is `root` or one of its descendants.
    pub fn is_under(&self, pid: u32, root: u32) -> bool {
        let mut stack = vec![root];
        while let Some(p) = stack.pop() {
            if p == pid {
                return true;
            }
            stack.extend(self.children.get(&p).into_iter().flatten());
        }
        false
    }

    /// The nearest known agent at or below `root`, breadth first, with its pid.
    pub fn agent_under(&self, root: u32) -> Option<(&'static str, u32)> {
        let mut queue = VecDeque::from([(root, 0)]);
        while let Some((pid, depth)) = queue.pop_front() {
            if let Some(name) = self.args.get(&pid).and_then(|a| agent_name(a)) {
                return Some((name, pid));
            }
            if depth < 8 {
                for &child in self.children.get(&pid).into_iter().flatten() {
                    queue.push_back((child, depth + 1));
                }
            }
        }
        None
    }
}

fn agent_name(args: &str) -> Option<&'static str> {
    let mut toks = args.split_whitespace();
    let first = toks.next()?;
    if let Some(name) = match_token(first) {
        return Some(name);
    }
    // `node /path/to/claude-code/cli.js` and friends
    if INTERPRETERS.contains(&basename(first)) {
        return toks.find(|t| !t.starts_with('-')).and_then(match_token);
    }
    None
}

fn match_token(tok: &str) -> Option<&'static str> {
    let base = basename(tok);
    let base = base.strip_suffix(".exe").unwrap_or(base);
    if let Some(&name) = AGENTS.iter().find(|&&a| a == base) {
        return Some(name);
    }
    AGENTS.iter().copied().find(|a| {
        tok.contains(&format!("/{a}/")) || (*a == "claude" && tok.contains("/claude-code/"))
    })
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::agent_name;

    #[test]
    fn names_agents() {
        assert_eq!(
            agent_name("/Users/x/.local/bin/cursor-agent --use-system-ca /Users/x/.local/share/cursor-agent/versions/1/index.js"),
            Some("cursor-agent")
        );
        assert_eq!(agent_name("claude"), Some("claude"));
        assert_eq!(agent_name("node /opt/lib/node_modules/@anthropic-ai/claude-code/cli.js"), Some("claude"));
        assert_eq!(agent_name("-zsh"), None);
        assert_eq!(agent_name("grep claude"), None);
    }
}
