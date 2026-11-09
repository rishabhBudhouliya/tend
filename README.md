# tend

A small TUI that opens in a tmux popup and shows, on one screen, what every pane is doing: which agent runs there, which repo and branch it's on, how long it has been quiet, and what you last asked it. A second view shows what the agents have cost today.

It only reads. It changes nothing in tmux, in the agents or in any config, has no daemon, and costs nothing once the popup is closed. The one file it writes is a small store of past days' spend, `~/.local/state/tend/spend-days.json`.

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
- `s` switches between the panes and the spend view.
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

## Spend

The spend view reads one log, `~/.local/state/cursor-spend/spend.jsonl`, or the path in `TEND_SPEND_LOG`. A Cursor hook outside this repo appends one JSON line per agent turn, with the conversation, workspace, model and token counts. `tend` never writes it.

The header shows today's total, the last hour and the last 10 minutes. Under it are two bar graphs, as the popup's height allows:

- Today's cost per 10 minutes, midnight to midnight. A narrow popup widens the buckets to 20, 30 or 60 minutes so the whole day fits.
- Cost per day for up to the last 30 days.

Each graph labels its peak. Under them is one row per conversation today, most recent first, with its repo and branch, model, cache reads, cache writes, output tokens, cost and how long ago its last turn was.

- Cost uses the per-model rates in `src/spend.rs`. They are fitted to a Cursor usage export with `scripts/fit_rates.py`, because Cursor bills above list price.
- A model with no rate of its own borrows the rate of the same model at another effort level. Its cost is marked `~`.
- A turn with no token counts, or a model with no rate at all, is unpriced. It counts in the header, and its row's cost is marked `≥` because it's a lower bound.
- A turn reported by both the response hook and the stop hook counts once.

### The store

Re-reading the whole log on every open would get slow as it grows. So an hour after midnight, `tend` folds the finished day into `~/.local/state/tend/spend-days.json`, together with the log offset where the unfinished days start. The next open reads only from there.

- The store keeps token counts per model, not dollars, so new rates reprice past days too.
- A day is folded whole. Log lines for a day already in the store are skipped, so re-reading the log from the top never counts a day twice.
- The store names the log it came from. A store for another log is ignored and rebuilt.
- With `TEND_SPEND_LOG` set, the store goes beside that log as `<log>.days.json`, so a test log never mixes with the real history. `TEND_SPEND_STORE` overrides the path.
- It is only a cache of the log. Delete it and the next open rebuilds it.

## How it works

- **Panes:** one `tmux list-panes`, one `ps` and one `capture-pane` per pane, each second.
- **Activity:** each capture is hashed; a pane whose hash changed in the last 5 seconds is `active`.
- **Your last prompt** comes from the agents' own files, read only:
  - claude: `~/.claude/sessions/<pid>.json` gives the session, `~/.claude/history.jsonl` the prompts.
  - cursor-agent: `lsof` finds the chat it has open, whose `prompt_history.json` lists the prompts.
- **Spend:** each second, the lines appended to the spend log since the last read. The day store is written once a day, when a day is folded.
- **Background:** a port of the hero shader on [llm.recurse.com](https://llm.recurse.com/), drawn with half-block characters at 12 fps, redrawing only the cells whose colour has moved.

## Limits

- `quiet` doesn't tell finished apart from waiting for approval.
- tmux keeps activity per window, not per pane, so a quiet pane next to a busy one reads `active` until it has been watched for a few seconds.
- The agents' file layouts aren't public formats. If one changes, the prompt line disappears and nothing else breaks.
- One tmux server, the default socket, this machine only.
- The spend rates go stale when Cursor changes prices. Fit them again from a new export.
