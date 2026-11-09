//! Agent spend, read from the log a Cursor hook appends to: one JSON line per
//! agent turn, with its conversation, workspace, model and token counts.
//!
//! The log is read only. New lines are picked up each refresh from where the
//! last read stopped, and nothing is kept once the popup closes.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// Where the logger writes unless told otherwise. `TEND_SPEND_LOG` overrides it.
const DEFAULT_LOG: &str = ".local/state/cursor-spend/spend.jsonl";

/// $ per million tokens.
pub struct Rate {
    model: &'static str,
    input: f64,
    cache_write: f64,
    cache_read: f64,
    output: f64,
}

/// Fitted to Cursor's usage export for Oct 19 to Nov 8 2026 with
/// `scripts/fit_rates.py`. Every billed row fits within a cent. Cursor bills
/// above list price, so list prices would read low.
///
/// The Anthropic and GPT models saw almost no uncached input, so their input
/// rate is tied to the cache-write rate. Gemini never wrote to the cache, so
/// its cache writes are priced as input. That one is a guess.
const RATES: &[Rate] = &[
    Rate { model: "claude-opus-5-5-high", input: 5.25, cache_write: 5.25, cache_read: 0.45, output: 20.25 },
    Rate { model: "gpt-5.6-sol-medium", input: 5.24, cache_write: 5.24, cache_read: 0.65, output: 20.25 },
    Rate { model: "claude-fable-5-1-thinking-high", input: 12.75, cache_write: 12.75, cache_read: 0.5, output: 50.38 },
    Rate { model: "gemini-4-argon-high", input: 2.25, cache_write: 2.25, cache_read: 0.35, output: 10.22 },
    Rate { model: "claude-sonnet-5-5-high", input: 2.89, cache_write: 2.89, cache_read: 0.37, output: 9.44 },
];

const EFFORTS: [&str; 6] = ["none", "low", "medium", "high", "xhigh", "max"];

/// The rate for a model, and whether it was borrowed from another effort level
/// of the same model. Four Opus 5.5 medium rows priced at the high rates came
/// within 2 cents, so effort seems not to change the price. `-fast` variants
/// are never matched to plain ones.
fn rate_for(model: &str) -> Option<(&'static Rate, bool)> {
    if let Some(r) = RATES.iter().find(|r| r.model == model) {
        return Some((r, false));
    }
    let base = without_effort(model);
    RATES.iter().find(|r| without_effort(r.model) == base).map(|r| (r, true))
}

/// `claude-opus-5-5-high-fast` -> `claude-opus-5-5-fast`
fn without_effort(model: &str) -> String {
    let mut parts: Vec<&str> = model.split('-').collect();
    let at = if parts.last() == Some(&"fast") { parts.len().checked_sub(2) } else { parts.len().checked_sub(1) };
    if let Some(i) = at.filter(|&i| i > 0 && EFFORTS.contains(&parts[i])) {
        parts.remove(i);
    }
    parts.join("-")
}

/// Token counts for one turn, as the hook sends them. `input` includes both
/// kinds of cached input.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Tokens {
    input: u64,
    cache_write: u64,
    cache_read: u64,
    output: u64,
}

impl Tokens {
    fn cost(&self, r: &Rate) -> f64 {
        let uncached = self.input.saturating_sub(self.cache_read + self.cache_write);
        (uncached as f64 * r.input
            + self.cache_write as f64 * r.cache_write
            + self.cache_read as f64 * r.cache_read
            + self.output as f64 * r.output)
            / 1e6
    }
}

struct Turn {
    t: u64,
    conversation: String,
    workspace: String,
    model: String,
    /// None when the hook sent no counts. Such a turn is unpriced, never $0.
    tokens: Option<Tokens>,
    from_stop: bool,
}

impl Turn {
    fn parse(line: &str) -> Option<(String, Turn)> {
        let v: Value = serde_json::from_str(line).ok()?;
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let n = |k: &str| v.get(k).and_then(Value::as_u64);
        let tokens = match (n("input_tokens"), n("cache_write_tokens"), n("cache_read_tokens"), n("output_tokens")) {
            (Some(input), Some(cache_write), Some(cache_read), Some(output)) => {
                Some(Tokens { input, cache_write, cache_read, output })
            }
            _ => None,
        };
        let turn = Turn {
            t: parse_ts(&s("ts"))?,
            conversation: s("conversation_id"),
            workspace: s("workspace"),
            model: s("model"),
            tokens,
            from_stop: s("event") == "stop",
        };
        Some((s("generation_id"), turn))
    }

    fn cost(&self) -> Option<(f64, bool)> {
        let (rate, borrowed) = rate_for(&self.model)?;
        Some((self.tokens?.cost(rate), borrowed))
    }
}

#[derive(Default)]
pub struct Summary {
    pub today: f64,
    pub last_hour: f64,
    pub last_10m: f64,
    /// Turns today with no counts, or a model with no rate.
    pub unpriced: usize,
    pub sessions: Vec<Session>,
    pub error: Option<String>,
}

pub struct Session {
    pub workspace: String,
    /// Repo and worktree, and branch, filled in by the watcher.
    pub place: String,
    pub branch: String,
    pub model: String,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub cost: f64,
    /// Some turns are unpriced, so `cost` is a lower bound.
    pub partial: bool,
    /// Some turns used a rate borrowed from another effort level.
    pub estimated: bool,
    /// Unix seconds of the last turn.
    pub last: u64,
}

pub struct Spend {
    path: PathBuf,
    offset: u64,
    /// A line still being written when the file was last read.
    partial: String,
    /// Keyed by generation, so a turn both hooks report counts once.
    turns: HashMap<String, Turn>,
    unkeyed: u64,
    utc_offset: i64,
}

impl Spend {
    pub fn new() -> Spend {
        let path = std::env::var_os("TEND_SPEND_LOG").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(DEFAULT_LOG)
        });
        Spend {
            path,
            offset: 0,
            partial: String::new(),
            turns: HashMap::new(),
            unkeyed: 0,
            utc_offset: local_utc_offset(),
        }
    }

    /// Read what was appended since the last call, then sum up today.
    pub fn update(&mut self) -> Summary {
        if let Err(e) = self.read_new() {
            let error = if e.kind() == std::io::ErrorKind::NotFound {
                format!("no spend log at {}", self.path.display())
            } else {
                format!("{}: {e}", self.path.display())
            };
            return Summary { error: Some(error), ..Summary::default() };
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        self.summary(now)
    }

    fn read_new(&mut self) -> std::io::Result<()> {
        let mut file = File::open(&self.path)?;
        let len = file.metadata()?.len();
        if len < self.offset {
            // Truncated or replaced: start over.
            self.offset = 0;
            self.partial.clear();
            self.turns.clear();
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        self.offset += bytes.len() as u64;
        self.partial.push_str(&String::from_utf8_lossy(&bytes));
        let done = match self.partial.rfind('\n') {
            Some(i) => i + 1,
            None => return Ok(()),
        };
        let lines: String = self.partial.drain(..done).collect();
        for line in lines.lines() {
            self.add_line(line);
        }
        Ok(())
    }

    fn add_line(&mut self, line: &str) {
        let Some((generation, turn)) = Turn::parse(line) else { return };
        let key = if generation.is_empty() {
            self.unkeyed += 1;
            format!("unkeyed-{}", self.unkeyed)
        } else {
            generation
        };
        // Counts beat no counts. Then the response hook beats stop, which only
        // fills in a turn the response hook missed or sent without counts.
        let rank = |t: &Turn| (t.tokens.is_some(), !t.from_stop);
        if self.turns.get(&key).is_none_or(|old| rank(&turn) > rank(old)) {
            self.turns.insert(key, turn);
        }
    }

    fn summary(&mut self, now: u64) -> Summary {
        let midnight = local_midnight(now, self.utc_offset);
        // Keep what the last hour still needs across midnight.
        let keep_from = midnight.min(now.saturating_sub(3600));
        self.turns.retain(|_, t| t.t >= keep_from);

        let mut s = Summary::default();
        let mut sessions: HashMap<&str, Session> = HashMap::new();
        for turn in self.turns.values() {
            let cost = turn.cost();
            let c = cost.map_or(0.0, |(c, _)| c);
            if turn.t + 3600 >= now {
                s.last_hour += c;
            }
            if turn.t + 600 >= now {
                s.last_10m += c;
            }
            if turn.t < midnight {
                continue;
            }
            s.today += c;
            if cost.is_none() {
                s.unpriced += 1;
            }
            let row = sessions.entry(turn.conversation.as_str()).or_insert_with(|| Session {
                workspace: turn.workspace.clone(),
                place: String::new(),
                branch: String::new(),
                model: turn.model.clone(),
                cache_read: 0,
                cache_write: 0,
                output: 0,
                cost: 0.0,
                partial: false,
                estimated: false,
                last: 0,
            });
            if let Some(tk) = turn.tokens {
                row.cache_read += tk.cache_read;
                row.cache_write += tk.cache_write;
                row.output += tk.output;
            }
            row.cost += c;
            row.partial |= cost.is_none();
            row.estimated |= cost.is_some_and(|(_, borrowed)| borrowed);
            if turn.t >= row.last {
                row.last = turn.t;
                row.model = turn.model.clone();
                row.workspace = turn.workspace.clone();
            }
        }
        s.sessions = sessions.into_values().collect();
        s.sessions.sort_by(|a, b| b.last.cmp(&a.last));
        s
    }
}

/// Seconds east of UTC, from `date`. std has no time zone support.
fn local_utc_offset() -> i64 {
    let out = Command::new("date").arg("+%z").output().ok();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    parse_offset(&text).unwrap_or(0)
}

/// `-0500` or `-05:00` -> -18000
fn parse_offset(s: &str) -> Option<i64> {
    let sign = match s.chars().next()? {
        '+' => 1,
        '-' => -1,
        _ => return None,
    };
    let digits: String = s[1..].chars().filter(|c| *c != ':').collect();
    if digits.len() != 4 {
        return None;
    }
    let h: i64 = digits[..2].parse().ok()?;
    let m: i64 = digits[2..].parse().ok()?;
    Some(sign * (h * 3600 + m * 60))
}

fn local_midnight(now: u64, utc_offset: i64) -> u64 {
    let local = now as i64 + utc_offset;
    (local - local.rem_euclid(86400) - utc_offset) as u64
}

/// `2026-11-09T19:52:24+00:00` -> Unix seconds.
fn parse_ts(s: &str) -> Option<u64> {
    if s.len() < 19 || s.as_bytes()[10] != b'T' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let rest = &s[19..];
    let offset = if rest.is_empty() || rest == "Z" { 0 } else { parse_offset(rest)? };
    let t = days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + sec - offset;
    u64::try_from(t).ok()
}

/// Days since 1970-01-01 for a proleptic Gregorian date. Howard Hinnant's algorithm.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spend() -> Spend {
        Spend {
            path: PathBuf::new(),
            offset: 0,
            partial: String::new(),
            turns: HashMap::new(),
            unkeyed: 0,
            utc_offset: -5 * 3600,
        }
    }

    fn line(event: &str, generation: &str, ts: &str, tokens: Option<[u64; 4]>) -> String {
        let mut v = serde_json::json!({
            "ts": ts, "event": event, "conversation_id": "c1", "generation_id": generation,
            "workspace": "/repo", "model": "claude-opus-5-5-high",
        });
        if let Some([i, w, r, o]) = tokens {
            v["input_tokens"] = i.into();
            v["cache_write_tokens"] = w.into();
            v["cache_read_tokens"] = r.into();
            v["output_tokens"] = o.into();
        }
        v.to_string()
    }

    #[test]
    fn timestamps() {
        assert_eq!(parse_ts("1970-01-01T00:00:00+00:00"), Some(0));
        assert_eq!(parse_ts("2026-11-09T19:52:24+00:00"), Some(1_794_253_944));
        assert_eq!(parse_ts("2026-11-09T14:52:24-05:00"), Some(1_794_253_944));
        assert_eq!(parse_ts("2026-11-09T19:52:24Z"), Some(1_794_253_944));
        assert_eq!(parse_ts("yesterday"), None);
        // 2026-11-09 19:52 UTC is 14:52 in New York; midnight there is 05:00 UTC.
        assert_eq!(local_midnight(1_794_253_944, -5 * 3600), parse_ts("2026-11-09T05:00:00+00:00").unwrap());
    }

    #[test]
    fn prices_like_the_export() {
        // A row from the export: 315 cache write, 4 input, 189,479 cache read,
        // 60 output, billed $0.09. The hook's input includes the cached tokens.
        let t = Tokens { input: 4 + 315 + 189_479, cache_write: 315, cache_read: 189_479, output: 60 };
        let (rate, _) = rate_for("claude-opus-5-5-high").unwrap();
        assert!((t.cost(rate) - 0.09).abs() < 0.005, "{}", t.cost(rate));
    }

    #[test]
    fn effort_levels_share_a_rate() {
        assert_eq!(without_effort("claude-opus-5-5-xhigh"), "claude-opus-5-5");
        assert_eq!(without_effort("claude-opus-5-5-high-fast"), "claude-opus-5-5-fast");
        assert!(matches!(rate_for("claude-opus-5-5-high"), Some((_, false))));
        assert!(matches!(rate_for("claude-opus-5-5-medium"), Some((_, true))));
        assert!(rate_for("claude-opus-5-5-high-fast").is_none());
        assert!(rate_for("composer-2.5").is_none());
    }

    #[test]
    fn one_turn_from_two_hooks_counts_once() {
        let mut s = spend();
        let ts = "2026-11-09T19:00:00+00:00";
        s.add_line(&line("stop", "g1", ts, Some([2_000_000, 0, 1_000_000, 0])));
        s.add_line(&line("afterAgentResponse", "g1", ts, Some([1_000_000, 0, 0, 0])));
        s.add_line(&line("afterAgentResponse", "g1", ts, Some([1_000_000, 0, 0, 0])));
        s.add_line(&line("stop", "g1", ts, Some([2_000_000, 0, 1_000_000, 0])));
        let sum = s.summary(parse_ts("2026-11-09T19:01:00+00:00").unwrap());
        assert_eq!(sum.sessions.len(), 1);
        assert!((sum.today - 5.25).abs() < 1e-9, "{}", sum.today);
    }

    #[test]
    fn stop_fills_in_a_response_without_counts() {
        let mut s = spend();
        let ts = "2026-11-09T19:00:00+00:00";
        s.add_line(&line("afterAgentResponse", "g1", ts, None));
        s.add_line(&line("stop", "g1", ts, Some([1_000_000, 0, 0, 0])));
        // A late line without counts doesn't undo it.
        s.add_line(&line("afterAgentResponse", "g1", ts, None));
        let sum = s.summary(parse_ts("2026-11-09T19:01:00+00:00").unwrap());
        assert_eq!(sum.unpriced, 0);
        assert!((sum.today - 5.25).abs() < 1e-9);
    }

    #[test]
    fn windows_and_unpriced() {
        let mut s = spend();
        let m = 1_000_000;
        s.add_line(&line("afterAgentResponse", "a", "2026-11-09T04:30:00+00:00", Some([m, 0, 0, 0]))); // yesterday local, 90 min ago
        s.add_line(&line("afterAgentResponse", "b", "2026-11-09T05:30:00+00:00", Some([m, 0, 0, 0]))); // 30 min ago
        s.add_line(&line("afterAgentResponse", "c", "2026-11-09T05:55:00+00:00", Some([0, 0, 0, m]))); // 5 min ago
        s.add_line(&line("afterAgentResponse", "d", "2026-11-09T05:56:00+00:00", None));
        let sum = s.summary(parse_ts("2026-11-09T06:00:00+00:00").unwrap());
        assert!((sum.today - (5.25 + 20.25)).abs() < 1e-9, "{}", sum.today);
        assert!((sum.last_hour - (5.25 + 20.25)).abs() < 1e-9);
        assert!((sum.last_10m - 20.25).abs() < 1e-9);
        assert_eq!(sum.unpriced, 1);
        assert!(sum.sessions[0].partial);
        assert_eq!(sum.sessions[0].output, m);
    }

    #[test]
    fn reads_only_whole_lines() {
        let dir = std::env::temp_dir().join(format!("tend-spend-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("spend.jsonl");
        let first = line("afterAgentResponse", "g1", "2026-11-09T19:00:00+00:00", Some([1_000_000, 0, 0, 0]));
        let second = line("afterAgentResponse", "g2", "2026-11-09T19:00:00+00:00", Some([1_000_000, 0, 0, 0]));
        std::fs::write(&path, format!("{first}\n{}", &second[..10])).unwrap();
        let mut s = Spend { path: path.clone(), ..spend() };
        s.read_new().unwrap();
        assert_eq!(s.turns.len(), 1);
        std::fs::write(&path, format!("{first}\n{second}\n")).unwrap();
        s.read_new().unwrap();
        assert_eq!(s.turns.len(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
