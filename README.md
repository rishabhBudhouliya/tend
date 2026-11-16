# tend

A small TUI that opens in a tmux popup and shows what Cursor's agents have cost: how much of the plan this billing cycle has used, spend over time, the most expensive chats, and what the prompt cache saved and missed.

It only reads. It changes nothing in Cursor or in any config, has no daemon, and costs nothing once the popup is closed. The one file it writes is a cache of fetched usage, `~/.local/state/tend/cursor-usage.json`.

## Install

```
cargo install --path .
```

Then add one line to `~/.tmux.conf` and press `prefix g`:

```
bind g display-popup -E -B -w 80% -h 60% tend
```

Drop `-B` to keep tmux's popup border. `tend` also runs fine outside tmux.

## Keys

- Tab, `h` / `l` or the arrow keys switch between overview, sessions and cache. `1`, `2` and `3` jump to one.
- `r` cycles the range of the tables: today, the last 7 days, the last 30 days.
- `j` / `k` scroll the sessions and cache tables.
- `u` fetches now instead of waiting for the next minute.
- `q`, Esc or Ctrl-C close the popup.

## What it shows

**Overview.** The billing cycle and how much of the plan's included usage it has used, for named models and for all models with Auto, as Cursor reports it. On-demand spend, yours and the team's against its limit. Then the spend today, in the last 24 hours, the last 7 days and this cycle, and as height allows:

- Today's cost per 10 minutes, midnight to midnight. A narrow popup widens the buckets to 20, 30 or 60 minutes so the whole day fits.
- Cost per day for up to the last 30 days.
- Cost per model in the range, with turns, cache hit rate, output tokens and share.

**Sessions.** One row per chat in the range, most expensive first, with its repo and branch, the model it spent most on, its turns, subagents, cache hit rate, cache misses and cost. Then, priced at the model of its own latest turn:

- **window**: its current context size, estimated. Cursor reports tokens per turn, summed over every model call inside it, not the size of the context, and every call rereads the whole context. On Claude models a turn's uncached input is two tokens a call and two more, so it counts the calls, and the last turn's total input over its calls is the window; on Cursor's events, consecutive turns' estimates agree within 3% at the median. Other models don't count their calls, so the smallest total input among the chat's last three turns stands in, which is too high when all three made several calls.
- **per call**: window × the model's cache-read rate, what one more tool call would cost just to reread it.
- **resume**: window × the model's cache-write rate, what the next turn would cost to write it all again once the cache has gone cold.
- **warm**: time left on the cache since the chat's own last turn, or `cold` once it's gone — which expensive, idle chat is worth returning to before it gets pricier.
- **reads**, if the popup is wide enough: the chat's cache-read spend in the range.
- **last**: how long ago its last turn was.

A subagent's turns and cost count toward the chat that started it; its window and warm don't, since a subagent reads a context of its own. When a model has too few turns to fit a rate, per call and resume show `–`. A narrow popup drops reads, then per call, then where, branch and model, then misses and subagents.

**Cache.** The share of input tokens read from the prompt cache in the range, the misses, the tokens they wrote again, and about what that cost over reading them. Then one row per miss, most recent first, with its cause:

- `idle 23m`: the chat's last turn was more than five minutes earlier, so the cache had expired. On Cursor's events the median cache write of a turn jumps from about 2k tokens to about 145k past five minutes.
- `switched from <model>`: the last turn ran on another model, whose cache this one can't read.

A turn counts as a miss only if it wrote at least 20k tokens to the cache, so a small new question after a break doesn't.

## Where the numbers come from

Cursor's hooks are never sent token counts, and Cursor keeps none on disk, so `tend` asks cursor.com, the same way its usage page does:

- **Login:** the token `cursor-agent` keeps in the macOS keychain as `cursor-access-token`. Run `cursor-agent login` if it's missing or expired. The token goes to `curl` on stdin, so it never shows in `ps`, and is never written anywhere.
- **Usage events:** one per agent turn, from `/api/dashboard/get-filtered-usage-events`, with its conversation, model, token counts and the cost Cursor charged, its fee included. That is the Cost column of the dashboard's CSV export.
- **The plan:** `/api/usage-summary` gives the billing cycle and the percentages used.
- **Chats:** `~/.cursor/chats/<hash>/<id>/meta.json` gives a conversation's title and directory, and the repo and branch are read from that directory's `.git`. A subagent's transcript sits under its parent's in `~/.cursor/projects/*/agent-transcripts/<parent>/subagents/`, which is how its cost finds its chat.
- **Rates:** the cost of a miss needs each model's cache-write and cache-read rates. They are fitted to the charged cost of every turn on that model, so they follow Cursor's prices on their own. Uncached input is too rare to fit apart and shares the cache-write rate. On Cursor's events the fit is within a cent on every turn.

The first open fetches the last 60 days, 500 events a page. After that, each minute fetches from six hours before the newest known event, in case some are recorded late. A fetch that fails part way keeps nothing, so it never leaves a hole. The cache shows the last numbers at once on the next open; delete it and the next open fetches again. `TEND_STORE` moves it.

## Limits

- The API isn't documented. If Cursor changes it, `tend` says what failed and shows the last saved numbers.
- macOS only, for the keychain.
- The branch is the directory's branch now, not necessarily the one the chat ran on.
- A miss's cost counts every token the turn wrote to the cache, which includes the few a warm turn would have written anyway.
- A session's window is an estimate, not a count: Cursor reports tokens per turn, summed over every model call inside it, not the size of the context itself.

The background is a port of the hero shader on [llm.recurse.com](https://llm.recurse.com/), drawn with half-block characters at 12 fps, redrawing only the cells whose colour has moved.
