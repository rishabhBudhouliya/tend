//! Which chat and repo each conversation belongs to, from the files Cursor
//! keeps for its agents. Read only.
//!
//! - `~/.cursor/chats/<hash>/<id>/meta.json` gives a chat's title and directory.
//! - A subagent runs as a conversation of its own, with its transcript under
//!   its parent's: `~/.cursor/projects/<slug>/agent-transcripts/<parent>/subagents/<id>.jsonl`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::git;

pub struct Chat {
    pub title: String,
    /// Repo and worktree, or a short path outside a repo.
    pub place: String,
    /// The directory's branch now, which may not be the one it ran on.
    pub branch: String,
}

#[derive(Default)]
pub struct Chats {
    pub chats: HashMap<String, Chat>,
    /// Subagent conversation to the conversation that started it.
    pub parents: HashMap<String, String>,
    /// A chat's own transcript's last-modified time, in Unix seconds.
    /// Cursor writes to it live, so this can be later than the chat's
    /// latest known event.
    pub mtimes: HashMap<String, u64>,
}

impl Chats {
    pub fn scan() -> Chats {
        let cursor = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cursor");
        let mut out = Chats::default();
        for meta in children(&cursor.join("chats")).flat_map(|d| children(&d)).map(|d| d.join("meta.json")) {
            let Some(v) = fs::read_to_string(&meta).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
                continue;
            };
            let Some(id) = meta.parent().and_then(Path::file_name) else { continue };
            let title = v.get("title").and_then(Value::as_str).unwrap_or("").to_string();
            let (place, branch) = match v.get("cwd").and_then(Value::as_str) {
                Some(cwd) => place_and_branch(Path::new(cwd)),
                None => (String::new(), String::new()),
            };
            out.chats.insert(id.to_string_lossy().into_owned(), Chat { title, place, branch });
        }
        for parent in children(&cursor.join("projects")).flat_map(|p| children(&p.join("agent-transcripts"))) {
            let Some(parent_id) = parent.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
            if let Some(t) = mtime_secs(&parent.join(format!("{parent_id}.jsonl"))) {
                out.mtimes.insert(parent_id.clone(), t);
            }
            for sub in children(&parent.join("subagents")) {
                if let Some(id) = sub.file_stem() {
                    out.parents.insert(id.to_string_lossy().into_owned(), parent_id.clone());
                }
            }
        }
        out
    }

    /// The conversation a subagent's cost belongs to: its parent's, all the way up.
    pub fn root<'a>(&'a self, mut id: &'a str) -> &'a str {
        for _ in 0..8 {
            match self.parents.get(id) {
                Some(p) => id = p,
                None => break,
            }
        }
        id
    }
}

fn children(dir: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path())
}

/// A file's last-modified time, in Unix seconds. One `stat`, so cheap to
/// call for every chat `scan` already visits.
fn mtime_secs(path: &Path) -> Option<u64> {
    fs::metadata(path).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

fn place_and_branch(path: &Path) -> (String, String) {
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
fn short_path(path: &Path) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mtime_secs_reads_a_real_file() {
        let path = std::env::temp_dir().join(format!("tend-chats-test-{}", std::process::id()));
        fs::write(&path, "x").unwrap();
        let t = mtime_secs(&path).unwrap();
        let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        assert!(t <= now && now - t < 5, "just-written file should be ~now, got {t} vs {now}");
        assert_eq!(mtime_secs(&path.join("missing")), None);
        fs::remove_file(&path).unwrap();
    }
}
