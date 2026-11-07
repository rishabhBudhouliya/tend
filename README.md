# tend

A small TUI that opens in a tmux popup and shows, on one screen, what every pane is doing: which agent runs there, which repo and branch it's on, how long it has been quiet, and what you last asked it.

It only reads. It changes nothing in tmux, in the agents or in any config, has no daemon, keeps no state on disk, and costs nothing once the popup is closed.

## Install

```
cargo install --path .
```

Then add one line to `~/.tmux.conf` and press `prefix g`:

```
bind g display-popup -E -B -w 80% -h 60% tend
```

Drop `-B` to keep tmux's popup border.

## Keys

- `j` / `k` or the arrow keys move the selection.
- Enter jumps to the pane and closes the popup.
- `q`, Esc or Ctrl-C close the popup.

## What it shows

One row per pane, longest quiet first:

| Column | Source |
| -- | -- |
| Target | `session:window.pane` |
| Agent | `cursor-agent`, `claude`, … found by walking the pane's process tree, else the command name |
| Where | Repo and worktree, from the pane's directory |
| Branch | Read from `.git/HEAD` directly |
| State | `active`, or `quiet 4m`; `~` means estimated from the window's activity until the pane itself has been watched |
| Last line | The last line of text above the agent's input box |

Under the table, the selected pane: the last prompt you sent it, with how long ago, and its latest output.

## How it works

- **Panes:** one `tmux list-panes`, one `ps` and one `capture-pane` per pane, each second.
- **Activity:** each capture is hashed; a pane whose hash changed in the last 5 seconds is `active`.
- **Your last prompt** comes from the agents' own files, read only:
  - claude: `~/.claude/sessions/<pid>.json` gives the session, `~/.claude/history.jsonl` the prompts.
  - cursor-agent: `lsof` finds the chat it has open, whose `prompt_history.json` lists the prompts.
- **Background:** a port of the hero shader on [llm.recurse.com](https://llm.recurse.com/), drawn with half-block characters at 12 fps, redrawing only the cells whose colour has moved.

## Limits

- `quiet` doesn't tell finished apart from waiting for approval.
- tmux keeps activity per window, not per pane, so a quiet pane next to a busy one reads `active` until it has been watched for a few seconds.
- The agents' file layouts aren't public formats. If one changes, the prompt line disappears and nothing else breaks.
- One tmux server, the default socket, this machine only.
