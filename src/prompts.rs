//! The last prompt you sent each agent, read from the agent's own files.
//! Read only: nothing here writes, and nothing is kept once the popup closes.
//!
//! claude: `~/.claude/sessions/<pid>.json` names the process's session, and
//! `~/.claude/history.jsonl` holds every prompt typed, tagged with its session.
//!
//! cursor-agent: the process keeps its chat's `store.db` open, so `lsof` finds
//! the chat folder, and `prompt_history.json` there lists the prompts typed.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

#[derive(Clone)]
pub struct Prompt {
    pub text: String,
    pub at: Option<SystemTime>,
}

/// A chat can change under a running cursor-agent (`/new`), so look again
/// this often. One `lsof` per agent per look.
const CHAT_RECHECK: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct Prompts {
    /// Bytes of history.jsonl already read. The file only grows, so each
    /// refresh reads just what was appended.
    claude_read: u64,
    claude: HashMap<String, Prompt>,
    cursor_chats: HashMap<u32, (Instant, Option<PathBuf>)>,
}

impl Prompts {
    /// Read prompts appended to claude's history since the last call.
    pub fn update(&mut self) {
        let Some(path) = home(".claude/history.jsonl") else { return };
        let Ok(mut file) = File::open(&path) else { return };
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if len < self.claude_read {
            // rewritten from scratch
            self.claude_read = 0;
            self.claude.clear();
        }
        if len == self.claude_read || file.seek(SeekFrom::Start(self.claude_read)).is_err() {
            return;
        }
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_err() {
            return;
        }
        // Stop at the last full line; a partly written one is read next time.
        let Some(end) = bytes.iter().rposition(|&b| b == b'\n') else { return };
        self.claude_read += end as u64 + 1;
        for line in bytes[..end].split(|&b| b == b'\n') {
            let Ok(entry) = serde_json::from_slice::<Value>(line) else { continue };
            let (Some(session), Some(text)) = (entry["sessionId"].as_str(), entry["display"].as_str()) else {
                continue;
            };
            let at = entry["timestamp"].as_u64().map(|ms| UNIX_EPOCH + Duration::from_millis(ms));
            self.claude.insert(session.to_string(), Prompt { text: text.to_string(), at });
        }
    }

    pub fn last(&self, agent: &str, pid: u32) -> Option<Prompt> {
        match agent {
            "claude" => self.claude_last(pid),
            "cursor-agent" => self.cursor_last(pid),
            _ => None,
        }
    }

    fn claude_last(&self, pid: u32) -> Option<Prompt> {
        let file = home(&format!(".claude/sessions/{pid}.json"))?;
        let session: Value = serde_json::from_str(&fs::read_to_string(file).ok()?).ok()?;
        self.claude.get(session["sessionId"].as_str()?).cloned()
    }

    /// Find the chat each cursor-agent has open, for those not looked at
    /// recently. The `lsof` calls run side by side.
    pub fn find_chats(&mut self, pids: &[u32]) {
        let stale: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|pid| self.cursor_chats.get(pid).is_none_or(|(at, _)| at.elapsed() > CHAT_RECHECK))
            .collect();
        let found: Vec<(u32, Option<PathBuf>)> = std::thread::scope(|s| {
            let handles: Vec<_> = stale.iter().map(|&pid| (pid, s.spawn(move || open_chat(pid)))).collect();
            handles.into_iter().map(|(pid, h)| (pid, h.join().ok().flatten())).collect()
        });
        let now = Instant::now();
        for (pid, dir) in found {
            self.cursor_chats.insert(pid, (now, dir));
        }
    }

    fn cursor_last(&self, pid: u32) -> Option<Prompt> {
        let dir = self.cursor_chats.get(&pid)?.1.as_ref()?;
        let file = dir.join("prompt_history.json");
        let list: Value = serde_json::from_str(&fs::read_to_string(&file).ok()?).ok()?;
        let text = list.as_array()?.last()?.as_str()?.to_string();
        // Appended on each prompt, so its mtime is when the last one was sent.
        let at = fs::metadata(&file).and_then(|m| m.modified()).ok();
        Some(Prompt { text, at })
    }

    /// Forget agents that have exited.
    pub fn retain(&mut self, live: impl Fn(u32) -> bool) {
        self.cursor_chats.retain(|pid, _| live(*pid));
    }
}

/// The chat folder whose `store.db` the process has open. If an old chat is
/// still held open after `/new`, the one written to last is the live one.
fn open_chat(pid: u32) -> Option<PathBuf> {
    let out = Command::new("lsof").args(["-p", &pid.to_string(), "-Fn"]).output().ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix('n'))
        .filter(|p| p.contains("/.cursor/chats/") && p.ends_with("/store.db"))
        .filter_map(|p| Path::new(p).parent().map(Path::to_path_buf))
        .max_by_key(|dir| fs::metadata(dir.join("meta.json")).and_then(|m| m.modified()).ok())
}

fn home(rel: &str) -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join(rel))
}
