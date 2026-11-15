//! Which chat and repo each conversation belongs to, from the files Cursor
//! keeps for its agents. Read only.
//!
//! - `~/.cursor/chats/<hash>/<id>/meta.json` gives a chat's title and directory.
//! - A subagent runs as a conversation of its own, with its transcript under
//!   its parent's: `~/.cursor/projects/<slug>/agent-transcripts/<parent>/subagents/<id>.jsonl`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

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
