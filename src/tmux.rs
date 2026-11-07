//! Everything `tend` asks of tmux. Reads only, except `jump`.

use std::io;
use std::path::PathBuf;
use std::process::Command;

pub struct Pane {
    pub id: String,
    pub pid: u32,
    pub session: String,
    /// `session:window.pane`
    pub target: String,
    /// `session:window`, used to count windows.
    pub window: String,
    /// Unix seconds of the window's last activity. tmux keeps no per-pane time.
    pub window_activity: u64,
    pub command: String,
    pub path: PathBuf,
}

const FORMAT: &str = "#{pane_id}\t#{pane_pid}\t#{session_name}\t#{window_index}\t#{pane_index}\t#{window_activity}\t#{pane_current_command}\t#{pane_current_path}";

pub fn list_panes() -> io::Result<Vec<Pane>> {
    let out = Command::new("tmux")
        .args(["list-panes", "-a", "-F", FORMAT])
        .output()?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(io::Error::other(msg));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text.lines().filter_map(parse_pane).collect())
}

fn parse_pane(line: &str) -> Option<Pane> {
    let mut f = line.splitn(8, '\t');
    let id = f.next()?.to_string();
    let pid = f.next()?.parse().ok()?;
    let session = f.next()?.to_string();
    let window = f.next()?;
    let pane = f.next()?;
    let window_activity = f.next()?.parse().unwrap_or(0);
    let command = f.next()?.to_string();
    let path = PathBuf::from(f.next()?);
    Some(Pane {
        target: format!("{session}:{window}.{pane}"),
        window: format!("{session}:{window}"),
        id,
        pid,
        session,
        window_activity,
        command,
        path,
    })
}

/// The visible screen plus 10 lines of history, as plain text.
pub fn capture(id: &str) -> Option<String> {
    let out = Command::new("tmux")
        .args(["capture-pane", "-p", "-t", id, "-S", "-10"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The one write: move the popup's client to the pane.
pub fn jump(session: &str, id: &str) {
    let _ = Command::new("tmux")
        .args([
            "switch-client", "-t", session, ";",
            "select-window", "-t", id, ";",
            "select-pane", "-t", id,
        ])
        .status();
}
