//! Repo, worktree and branch, read from files instead of spawning `git`.

use std::fs;
use std::path::{Path, PathBuf};

pub struct GitInfo {
    pub repo: String,
    pub worktree: Option<String>,
    pub branch: String,
}

pub fn locate(start: &Path) -> Option<GitInfo> {
    let mut dir = start;
    loop {
        let dot_git = dir.join(".git");
        if dot_git.is_dir() {
            return Some(GitInfo {
                repo: name_of(dir),
                worktree: None,
                branch: read_head(&dot_git)?,
            });
        }
        if dot_git.is_file() {
            return from_gitdir_file(dir, &dot_git);
        }
        dir = dir.parent()?;
    }
}

/// A `.git` file holds `gitdir: <path>`. For a worktree that path is
/// `<main>/.git/worktrees/<name>`; for a submodule it is `.git/modules/<name>`.
fn from_gitdir_file(dir: &Path, dot_git: &Path) -> Option<GitInfo> {
    let text = fs::read_to_string(dot_git).ok()?;
    let rel = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
    let gitdir: PathBuf = dir.join(rel);
    let branch = read_head(&gitdir)?;

    let mut parts = gitdir.components().rev();
    let is_worktree = parts.nth(1).is_some_and(|c| c.as_os_str() == "worktrees");
    if is_worktree {
        // <main>/.git/worktrees/<name> -> <main>
        let main = gitdir.parent()?.parent()?.parent()?;
        return Some(GitInfo {
            repo: name_of(main),
            worktree: Some(name_of(dir)),
            branch,
        });
    }
    Some(GitInfo { repo: name_of(dir), worktree: None, branch })
}

fn read_head(gitdir: &Path) -> Option<String> {
    let head = fs::read_to_string(gitdir.join("HEAD")).ok()?;
    let head = head.trim();
    Some(match head.strip_prefix("ref: ") {
        Some(r) => r.strip_prefix("refs/heads/").unwrap_or(r).to_string(),
        None => head.chars().take(7).collect(),
    })
}

fn name_of(dir: &Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| dir.display().to_string())
}
