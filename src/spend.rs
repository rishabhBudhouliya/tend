//! Agent spend, read from the log a Cursor hook appends to: one JSON line per
//! agent turn, with its conversation, workspace, model and token counts.
//!
//! The log is only read. Finished days are folded into a small store,
//! `~/.local/state/tend/spend-days.json`, with the log offset where the
//! unfinished days begin. So opening the popup reads only today's lines, and
//! the graph can still show past days. The store keeps token counts, not
//! dollars, so new rates reprice the past too.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// Where the logger writes unless told otherwise. `TEND_SPEND_LOG` overrides it.
const DEFAULT_LOG: &str = ".local/state/cursor-spend/spend.jsonl";
/// The store for the default log. A log named by `TEND_SPEND_LOG` gets its
/// store beside it instead, so a test log never mixes with the real history.
/// `TEND_SPEND_STORE` overrides both.
const DEFAULT_STORE: &str = ".local/state/tend/spend-days.json";
const STORE_VERSION: u64 = 1;

/// Today's graph: ten-minute buckets.
pub const BUCKET_SECS: u64 = 600;
pub const BUCKETS: usize = 144;
/// How many days the history graph can show.
pub const HISTORY_DAYS: i64 = 30;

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

fn price(r: &Rate, uncached: u64, cache_write: u64, cache_read: u64, output: u64) -> f64 {
    (uncached as f64 * r.input
        + cache_write as f64 * r.cache_write
        + cache_read as f64 * r.cache_read
        + output as f64 * r.output)
        / 1e6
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
    fn uncached(&self) -> u64 {
        self.input.saturating_sub(self.cache_read + self.cache_write)
    }

    fn cost(&self, r: &Rate) -> f64 {
        price(r, self.uncached(), self.cache_write, self.cache_read, self.output)
    }
}

/// One model's turns on one finished day, as kept in the store.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Totals {
    uncached: u64,
    cache_write: u64,
    cache_read: u64,
    output: u64,
    turns: u64,
    /// Turns that came without counts.
    unpriced: u64,
}

impl Totals {
    fn add(&mut self, tokens: Option<Tokens>) {
        self.turns += 1;
        match tokens {
            Some(t) => {
                self.uncached += t.uncached();
                self.cache_write += t.cache_write;
                self.cache_read += t.cache_read;
                self.output += t.output;
            }
            None => self.unpriced += 1,
        }
    }

    fn to_json(self) -> Value {
        json!({
            "uncached": self.uncached, "cache_write": self.cache_write, "cache_read": self.cache_read,
            "output": self.output, "turns": self.turns, "unpriced": self.unpriced,
        })
    }

    fn from_json(v: &Value) -> Totals {
        let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
        Totals {
            uncached: n("uncached"),
            cache_write: n("cache_write"),
            cache_read: n("cache_read"),
            output: n("output"),
            turns: n("turns"),
            unpriced: n("unpriced"),
        }
    }
}

/// Model name to totals, for one day.
type Day = HashMap<String, Totals>;

fn day_cost(day: &Day) -> f64 {
    day.iter()
        .filter_map(|(model, t)| rate_for(model).map(|(r, _)| price(r, t.uncached, t.cache_write, t.cache_read, t.output)))
        .sum()
}

struct Turn {
    t: u64,
    /// Byte offset of its line in the log.
    at: u64,
    conversation: String,
    workspace: String,
    model: String,
    /// None when the hook sent no counts. Such a turn is unpriced, never $0.
    tokens: Option<Tokens>,
    from_stop: bool,
}

impl Turn {
    fn parse(line: &str, at: u64) -> Option<(String, Turn)> {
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
            at,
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
    /// Today's cost per ten minutes, from local midnight. Empty when unread.
    pub buckets: Vec<f64>,
    /// Cost per day, oldest first, ending today. Starts at the first day with
    /// any turns, at most `HISTORY_DAYS` back.
    pub days: Vec<DayCost>,
    pub error: Option<String>,
}

pub struct DayCost {
    pub month: i64,
    pub day: i64,
    pub cost: f64,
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
    /// None keeps nothing on disk.
    store: Option<PathBuf>,
    /// Finished days, keyed `YYYY-MM-DD` in local time.
    days: BTreeMap<String, Day>,
    /// How far into the log has been read.
    offset: u64,
    /// The start of a line still being written when the log was last read.
    partial: Vec<u8>,
    /// Unfinished days' turns, keyed by generation so a turn both hooks report
    /// counts once.
    turns: HashMap<String, Turn>,
    unkeyed: u64,
    utc_offset: i64,
}

impl Spend {
    pub fn new() -> Spend {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let named = std::env::var_os("TEND_SPEND_LOG").map(PathBuf::from);
        let store = match (std::env::var_os("TEND_SPEND_STORE"), &named) {
            (Some(store), _) => PathBuf::from(store),
            (None, Some(log)) => PathBuf::from(format!("{}.days.json", log.display())),
            (None, None) => home.join(DEFAULT_STORE),
        };
        let path = named.unwrap_or_else(|| home.join(DEFAULT_LOG));
        let (offset, days) = load_store(&store, &path);
        Spend {
            path,
            store: Some(store),
            days,
            offset,
            partial: Vec::new(),
            turns: HashMap::new(),
            unkeyed: 0,
            utc_offset: local_utc_offset(),
        }
    }

    /// Read what was appended since the last call, then sum up.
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
            // Truncated or replaced: read it again. Days already in the store
            // are skipped, so they don't count twice.
            self.offset = 0;
            self.partial.clear();
            self.turns.clear();
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let mut at = self.offset - self.partial.len() as u64;
        self.offset += bytes.len() as u64;
        self.partial.extend_from_slice(&bytes);
        let Some(end) = self.partial.iter().rposition(|&b| b == b'\n') else { return Ok(()) };
        let done: Vec<u8> = self.partial.drain(..=end).collect();
        for line in done.split(|&b| b == b'\n') {
            if let Ok(text) = std::str::from_utf8(line) {
                self.add_line(text, at);
            }
            at += line.len() as u64 + 1;
        }
        Ok(())
    }

    fn add_line(&mut self, line: &str, at: u64) {
        let Some((generation, turn)) = Turn::parse(line, at) else { return };
        if self.days.contains_key(&self.day_key(turn.t)) {
            return;
        }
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

    /// Move whole days into the store once they ended more than an hour ago,
    /// so the last-hour figure never needs a stored day. A whole day moves at
    /// once, so a day is either all stored or all read from the log.
    fn fold(&mut self, now: u64) {
        let cutoff = local_midnight(now.saturating_sub(3600), self.utc_offset);
        let old: Vec<String> = self.turns.iter().filter(|(_, t)| t.t < cutoff).map(|(k, _)| k.clone()).collect();
        if old.is_empty() {
            return;
        }
        for key in old {
            let Some(turn) = self.turns.remove(&key) else { continue };
            let day = self.day_key(turn.t);
            self.days.entry(day).or_default().entry(turn.model).or_default().add(turn.tokens);
        }
        // Next time, start reading where the oldest day still in memory starts.
        let resume = self.turns.values().map(|t| t.at).min().unwrap_or(self.offset - self.partial.len() as u64);
        // The store is only a cache of the log, so a failed write costs a
        // slower start next time, nothing more.
        let _ = self.save(resume);
    }

    fn save(&self, offset: u64) -> std::io::Result<()> {
        let Some(path) = &self.store else { return Ok(()) };
        let days: serde_json::Map<String, Value> = self
            .days
            .iter()
            .map(|(day, models)| {
                let models: serde_json::Map<String, Value> =
                    models.iter().map(|(m, t)| (m.clone(), t.to_json())).collect();
                (day.clone(), Value::Object(models))
            })
            .collect();
        let doc = json!({ "version": STORE_VERSION, "log": self.path, "offset": offset, "days": days });
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        // Write then rename, so a reader never sees half a file.
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, doc.to_string())?;
        fs::rename(&tmp, path)
    }

    fn summary(&mut self, now: u64) -> Summary {
        self.fold(now);
        let midnight = local_midnight(now, self.utc_offset);

        let mut s = Summary { buckets: vec![0.0; BUCKETS], ..Summary::default() };
        let mut by_day: HashMap<String, f64> = HashMap::new();
        let mut sessions: HashMap<&str, Session> = HashMap::new();
        for turn in self.turns.values() {
            let cost = turn.cost();
            let c = cost.map_or(0.0, |(c, _)| c);
            *by_day.entry(self.day_key(turn.t)).or_default() += c;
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
            s.buckets[(((turn.t - midnight) / BUCKET_SECS) as usize).min(BUCKETS - 1)] += c;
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

        let today = local_day(now, self.utc_offset);
        let mut first_seen = None;
        for n in today - (HISTORY_DAYS - 1)..=today {
            let (year, month, day) = civil_from_days(n);
            let key = format!("{year:04}-{month:02}-{day:02}");
            let stored = self.days.get(&key);
            let fresh = by_day.get(&key);
            if first_seen.is_none() && (stored.is_some() || fresh.is_some()) {
                first_seen = Some(s.days.len());
            }
            let cost = stored.map_or(0.0, day_cost) + fresh.copied().unwrap_or(0.0);
            s.days.push(DayCost { month, day, cost });
        }
        s.days.drain(..first_seen.unwrap_or(s.days.len() - 1));
        s
    }

    fn day_key(&self, t: u64) -> String {
        let (y, m, d) = civil_from_days(local_day(t, self.utc_offset));
        format!("{y:04}-{m:02}-{d:02}")
    }
}

/// The store's log offset and days. A store that can't be read, or was
/// written for another log, starts over from the top of the log, which
/// rebuilds it.
fn load_store(path: &PathBuf, log: &std::path::Path) -> (u64, BTreeMap<String, Day>) {
    let empty = (0, BTreeMap::new());
    let Ok(text) = fs::read_to_string(path) else { return empty };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return empty };
    if v.get("version").and_then(Value::as_u64) != Some(STORE_VERSION)
        || v.get("log").and_then(Value::as_str) != log.to_str()
    {
        return empty;
    }
    let offset = v.get("offset").and_then(Value::as_u64).unwrap_or(0);
    let days = v
        .get("days")
        .and_then(Value::as_object)
        .map(|days| {
            days.iter()
                .map(|(day, models)| {
                    let models = models
                        .as_object()
                        .map(|m| m.iter().map(|(name, t)| (name.clone(), Totals::from_json(t))).collect())
                        .unwrap_or_default();
                    (day.clone(), models)
                })
                .collect()
        })
        .unwrap_or_default();
    (offset, days)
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

/// Days since 1970-01-01 in local time.
fn local_day(t: u64, utc_offset: i64) -> i64 {
    (t as i64 + utc_offset).div_euclid(86400)
}

fn local_midnight(now: u64, utc_offset: i64) -> u64 {
    (local_day(now, utc_offset) * 86400 - utc_offset) as u64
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

/// The inverse of `days_from_civil`: (year, month, day).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spend() -> Spend {
        Spend {
            path: PathBuf::new(),
            store: None,
            days: BTreeMap::new(),
            offset: 0,
            partial: Vec::new(),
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

    fn ts(s: &str) -> u64 {
        parse_ts(s).unwrap()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tend-spend-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn timestamps() {
        assert_eq!(parse_ts("1970-01-01T00:00:00+00:00"), Some(0));
        assert_eq!(parse_ts("2026-11-09T19:52:24+00:00"), Some(1_794_253_944));
        assert_eq!(parse_ts("2026-11-09T14:52:24-05:00"), Some(1_794_253_944));
        assert_eq!(parse_ts("2026-11-09T19:52:24Z"), Some(1_794_253_944));
        assert_eq!(parse_ts("yesterday"), None);
        // 2026-11-09 19:52 UTC is 14:52 in New York; midnight there is 05:00 UTC.
        assert_eq!(local_midnight(1_794_253_944, -5 * 3600), ts("2026-11-09T05:00:00+00:00"));
        for n in [-1, 0, 59, 60, 365, 20_401, 20_766] {
            let (y, m, d) = civil_from_days(n);
            assert_eq!(days_from_civil(y, m, d), n);
        }
        assert_eq!(civil_from_days(days_from_civil(2026, 2, 28) + 1), (2026, 3, 1));
        assert_eq!(spend().day_key(ts("2026-11-09T04:59:59+00:00")), "2026-11-08");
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
        let t = "2026-11-09T19:00:00+00:00";
        s.add_line(&line("stop", "g1", t, Some([2_000_000, 0, 1_000_000, 0])), 0);
        s.add_line(&line("afterAgentResponse", "g1", t, Some([1_000_000, 0, 0, 0])), 0);
        s.add_line(&line("afterAgentResponse", "g1", t, Some([1_000_000, 0, 0, 0])), 0);
        s.add_line(&line("stop", "g1", t, Some([2_000_000, 0, 1_000_000, 0])), 0);
        let sum = s.summary(ts("2026-11-09T19:01:00+00:00"));
        assert_eq!(sum.sessions.len(), 1);
        assert!((sum.today - 5.25).abs() < 1e-9, "{}", sum.today);
    }

    #[test]
    fn stop_fills_in_a_response_without_counts() {
        let mut s = spend();
        let t = "2026-11-09T19:00:00+00:00";
        s.add_line(&line("afterAgentResponse", "g1", t, None), 0);
        s.add_line(&line("stop", "g1", t, Some([1_000_000, 0, 0, 0])), 0);
        // A late line without counts doesn't undo it.
        s.add_line(&line("afterAgentResponse", "g1", t, None), 0);
        let sum = s.summary(ts("2026-11-09T19:01:00+00:00"));
        assert_eq!(sum.unpriced, 0);
        assert!((sum.today - 5.25).abs() < 1e-9);
    }

    #[test]
    fn windows_and_unpriced() {
        let mut s = spend();
        let m = 1_000_000;
        s.add_line(&line("afterAgentResponse", "a", "2026-11-09T04:30:00+00:00", Some([m, 0, 0, 0])), 0); // yesterday local, 90 min ago
        s.add_line(&line("afterAgentResponse", "b", "2026-11-09T05:30:00+00:00", Some([m, 0, 0, 0])), 0); // 30 min ago
        s.add_line(&line("afterAgentResponse", "c", "2026-11-09T05:55:00+00:00", Some([0, 0, 0, m])), 0); // 5 min ago
        s.add_line(&line("afterAgentResponse", "d", "2026-11-09T05:56:00+00:00", None), 0);
        let sum = s.summary(ts("2026-11-09T06:00:00+00:00"));
        assert!((sum.today - (5.25 + 20.25)).abs() < 1e-9, "{}", sum.today);
        assert!((sum.last_hour - (5.25 + 20.25)).abs() < 1e-9);
        assert!((sum.last_10m - 20.25).abs() < 1e-9);
        assert_eq!(sum.unpriced, 1);
        assert!(sum.sessions[0].partial);
        assert_eq!(sum.sessions[0].output, m);
        // 05:30 UTC is 00:30 local, the fourth ten-minute bucket.
        assert!((sum.buckets[3] - 5.25).abs() < 1e-9);
        assert!((sum.buckets[5] - 20.25).abs() < 1e-9);
        // Yesterday was folded away from the turns, but still shows as a day.
        let days: Vec<_> = sum.days.iter().map(|d| (d.day, (d.cost * 100.0).round() / 100.0)).collect();
        assert_eq!(days, [(8, 5.25), (9, 25.5)]);
    }

    #[test]
    fn reads_only_whole_lines() {
        let dir = scratch("lines");
        let path = dir.join("spend.jsonl");
        let first = line("afterAgentResponse", "g1", "2026-11-09T19:00:00+00:00", Some([1_000_000, 0, 0, 0]));
        let second = line("afterAgentResponse", "g2", "2026-11-09T19:00:00+00:00", Some([1_000_000, 0, 0, 0]));
        fs::write(&path, format!("{first}\n{}", &second[..10])).unwrap();
        let mut s = Spend { path: path.clone(), ..spend() };
        s.read_new().unwrap();
        assert_eq!(s.turns.len(), 1);
        fs::write(&path, format!("{first}\n{second}\n")).unwrap();
        s.read_new().unwrap();
        assert_eq!(s.turns.len(), 2);
        assert_eq!(s.turns["g2"].at, first.len() as u64 + 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn finished_days_move_to_the_store() {
        let dir = scratch("store");
        let log = dir.join("spend.jsonl");
        let store = dir.join("days.json");
        let m = 1_000_000;
        let lines = [
            line("afterAgentResponse", "a", "2026-11-07T15:00:00+00:00", Some([0, 0, 0, m])),
            line("afterAgentResponse", "b", "2026-11-08T15:00:00+00:00", Some([m, 0, 0, 0])),
            line("afterAgentResponse", "b", "2026-11-08T15:00:00+00:00", Some([m, 0, 0, 0])),
            line("afterAgentResponse", "c", "2026-11-08T16:00:00+00:00", None),
            line("afterAgentResponse", "d", "2026-11-09T15:00:00+00:00", Some([0, 0, m, 0])),
        ];
        fs::write(&log, lines.join("\n") + "\n").unwrap();
        let now = ts("2026-11-09T16:00:00+00:00");

        let mut first = Spend { path: log.clone(), store: Some(store.clone()), ..spend() };
        first.read_new().unwrap();
        let sum = first.summary(now);
        assert_eq!(first.turns.len(), 1, "only today stays in memory");
        let costs: Vec<f64> = sum.days.iter().map(|d| (d.cost * 100.0).round() / 100.0).collect();
        assert_eq!(costs, [20.25, 5.25, 0.45]);

        // A fresh start reads the store, and the log only from today's line.
        let (offset, days) = load_store(&store, &log);
        assert!(load_store(&store, std::path::Path::new("/other/log")).1.is_empty(), "another log's store is ignored");
        let today_at = lines[..4].iter().map(|l| l.len() as u64 + 1).sum::<u64>();
        assert_eq!(offset, today_at);
        assert_eq!(days["2026-11-08"]["claude-opus-5-5-high"].turns, 2);
        assert_eq!(days["2026-11-08"]["claude-opus-5-5-high"].unpriced, 1);
        let mut second = Spend { path: log.clone(), store: Some(store.clone()), days, offset, ..spend() };
        second.read_new().unwrap();
        let again: Vec<f64> = second.summary(now).days.iter().map(|d| (d.cost * 100.0).round() / 100.0).collect();
        assert_eq!(again, costs);

        // Read from the top again, as after a truncated log: stored days are
        // skipped, not counted twice.
        let (_, days) = load_store(&store, &log);
        let mut third = Spend { path: log, store: Some(store), days, ..spend() };
        third.read_new().unwrap();
        let from_top: Vec<f64> = third.summary(now).days.iter().map(|d| (d.cost * 100.0).round() / 100.0).collect();
        assert_eq!(from_top, costs);
        fs::remove_dir_all(&dir).unwrap();
    }
}
