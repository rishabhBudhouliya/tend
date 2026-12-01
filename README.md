# tend

A small TUI that opens in a tmux popup and shows what Cursor's agents have cost: how much of the plan this billing cycle has used, spend over time, the most expensive chats, and what the prompt cache saved and missed.

It only reads. It changes nothing in Cursor or in any config, has no daemon, and costs nothing once the popup is closed. The one file it writes is a cache of fetched usage, `~/.local/state/tend/cursor-usage.json`.

![Overview: billing cycle, plan usage, spend today and over 30 days, cost per model](docs/overview.png)

![Sessions: each active chat's prompts by estimated context length, with its spend](docs/sessions.png)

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
- The popup opens on today. Press `r` to cycle through today, the last 7 days, and the billing cycle reported by Cursor.
- `j` / `k` scroll the sessions and cache views.
- `v` switches between the Sessions chart and list.
- `u` fetches now instead of waiting for the next minute.
- `q`, Esc or Ctrl-C close the popup.

## Status line

`tend status` prints one line for tmux's status bar — the chat going cold soonest, if any chat is both warm and worth at least 50 cents to resume — and exits. It does no fetching of its own. Add it to `~/.tmux.conf`, keeping whatever your `status-right` already shows after it:

```
set -g status-interval 15
set -g status-right-length 100
set -g status-right '#(tend status)  %H:%M'
```

Prices come from the last fetch tend made, so they're only as fresh as that: open the popup or press `u` in it to refresh. Warmth doesn't depend on a fetch at all — it comes from the chat transcripts, which Cursor writes to live.

## What it shows

**Overview.** The billing cycle and how much of the plan's included usage it has used, for named models and for all models with Auto, as Cursor reports it. On-demand spend, yours and the team's against its limit. Then the spend today, in the last 24 hours, the last 7 days and this cycle, and as height allows:

- Today's cost per 10 minutes, midnight to midnight. A narrow popup widens the buckets to 20, 30 or 60 minutes so the whole day fits.
- Cost per day for up to the last 30 days, or for the billing cycle when selected.
- Cost per model in the range, with turns, cache hit rate, output tokens and share.

**Sessions.** Up to five chats with a billed turn or transcript update in the last 30 minutes, ranked by recorded spend. Each filled ridge shows how many prompts in the selected range fell into each estimated context-length bucket. The ridges overlap and share the same token axis and prompt-count scale. The top spender is highlighted. The chart uses the parent chat's billed turns with token counts. When some counts are missing, the prompt label shows how many turns could be plotted. Spend carries across midnight and turns amber at $2 and red at $3. The chart updates as Cursor reports new turns.

Press `v` for the list, which shows the active chats with billed turns in the selected range. A wide popup includes repo and branch, model, turns, subagents, cache hit rate, cache misses and cost. It also shows these values at the model of the chat's latest turn in that range:

- **window**: its current context size, estimated. Cursor reports tokens per turn, summed over every model call inside it, not the size of the context, and every call rereads the whole context. On Claude models a turn's uncached input is two tokens a call and two more, so it counts the calls, and the last turn's total input over its calls is the window; on Cursor's events, consecutive turns' estimates agree within 3% at the median. Other models don't count their calls, so the smallest total input among the chat's last three turns stands in, which is too high when all three made several calls.
- **per call**: window × the model's cache-read rate, what one more tool call would cost just to reread it.
- **resume**: window × the model's cache-write rate, what the next turn would cost to write it all again once the cache has gone cold.
- **warm**: time left on the cache since the chat's own last turn, or `cold` once it's gone — which expensive, idle chat is worth returning to before it gets pricier. The chat's own transcript file is written to live, so its mtime stands in whenever it's later than the chat's last known event, which can lag the actual end of a turn.
- **reads**, if the popup is wide enough: the chat's cache-read spend in the range.
- **last**: how long ago its last turn was.

A subagent's turns and cost count toward the chat that started it; its window and warm don't, since a subagent reads a context of its own. When a model has too few turns to fit a rate, per call and resume show `–`. A narrow popup shows session, context, turns and cost.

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

## License

MIT. See [LICENSE](LICENSE).
