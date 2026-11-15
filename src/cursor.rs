//! Cursor's usage, fetched from the API behind cursor.com's usage page with the
//! login `cursor-agent` keeps in the macOS keychain. The API isn't documented,
//! so a change on Cursor's side can break this; nothing else depends on it.
//!
//! Fetched events are kept in `~/.local/state/tend/cursor-usage.json`, so an
//! open shows the last known numbers at once and then fetches only what's new.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

use crate::clock;

const API: &str = "https://cursor.com/api";
const PAGE: u64 = 500;
/// How far back the first fetch goes, and how long events are kept.
pub const KEEP_DAYS: u64 = 60;
/// Refetch this far behind the newest known event, for events recorded late.
const OVERLAP_SECS: u64 = 6 * 3600;
const STORE: &str = ".local/state/tend/cursor-usage.json";
const STORE_VERSION: u64 = 1;

/// One request's tokens. `input` excludes both kinds of cached input.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Tokens {
    pub input: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    pub output: u64,
}

impl Tokens {
    /// Everything the model read: uncached, written to the cache and read from it.
    pub fn all_input(&self) -> u64 {
        self.input + self.cache_write + self.cache_read
    }
}

/// One billed agent turn, with all of its model calls.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub id: String,
    /// Unix seconds.
    pub t: u64,
    pub conversation: String,
    pub model: String,
    /// What Cursor billed, its own fee included. This is the Cost column of
    /// the dashboard's CSV export.
    pub cents: f64,
    /// None for the few events Cursor sends without counts.
    pub tokens: Option<Tokens>,
}

/// The billing cycle and how much of the plan it has used, as Cursor reports it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Limits {
    pub cycle_start: u64,
    pub cycle_end: u64,
    /// Percent of the included usage spent on named models.
    pub api_percent: f64,
    /// Percent of the included usage spent on anything, Auto included.
    pub total_percent: f64,
    pub on_demand_cents: f64,
    pub on_demand_limit: Option<f64>,
    pub team_on_demand_cents: f64,
    pub team_on_demand_limit: Option<f64>,
}

pub struct Usage {
    store: Option<PathBuf>,
    /// The Cursor user the events belong to. A login as someone else starts over.
    user: Option<String>,
    events: HashMap<String, Event>,
    pub limits: Option<Limits>,
    /// The raw usage summary, kept so the store can hold it as Cursor sent it.
    summary: Option<Value>,
}

impl Usage {
    pub fn load() -> Usage {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let path = std::env::var_os("TEND_STORE").map(PathBuf::from).unwrap_or_else(|| home.join(STORE));
        let mut usage = Usage { store: Some(path.clone()), user: None, events: HashMap::new(), limits: None, summary: None };
        let doc = fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
        if let Some(doc) = doc.filter(|d| d.get("version").and_then(Value::as_u64) == Some(STORE_VERSION)) {
            usage.user = doc.get("user").and_then(Value::as_str).map(String::from);
            let events = doc.get("events").and_then(Value::as_array).cloned().unwrap_or_default();
            usage.events = events.iter().filter_map(from_stored).map(|e| (e.id.clone(), e)).collect();
            usage.summary = doc.get("summary").cloned();
            usage.limits = usage.summary.as_ref().and_then(parse_limits);
        }
        usage
    }

    /// Events, oldest first.
    pub fn events(&self) -> Vec<Event> {
        let mut events: Vec<Event> = self.events.values().cloned().collect();
        events.sort_by(|a, b| a.t.cmp(&b.t).then_with(|| a.id.cmp(&b.id)));
        events
    }

    /// Fetch what's new since the newest known event, and the plan's usage.
    /// `progress` gets (fetched, total) after each page. Nothing is kept
    /// unless every page arrives, so a failed fetch never leaves a hole.
    pub fn refresh(&mut self, now: u64, mut progress: impl FnMut(u64, u64)) -> Result<(), String> {
        let auth = Auth::from_keychain()?;
        if self.user.as_deref() != Some(auth.user.as_str()) {
            self.events.clear();
            self.user = Some(auth.user.clone());
        }
        let oldest = now.saturating_sub(KEEP_DAYS * 86400);
        let newest = self.events.values().map(|e| e.t).max();
        let from = newest.map_or(oldest, |t| t.saturating_sub(OVERLAP_SECS)).max(oldest);

        let mut fetched = Vec::new();
        for page in 1.. {
            let body = json!({
                "startDate": (from * 1000).to_string(),
                "endDate": ((now + 60) * 1000).to_string(),
                "page": page,
                "pageSize": PAGE,
            });
            let v = auth.request("/dashboard/get-filtered-usage-events", Some(&body))?;
            let total = v.get("totalUsageEventsCount").and_then(Value::as_u64).unwrap_or(0);
            let list = v.get("usageEventsDisplay").and_then(Value::as_array).cloned().unwrap_or_default();
            fetched.extend(list.iter().filter_map(parse_event));
            progress((page * PAGE).min(total), total);
            if (list.len() as u64) < PAGE || page * PAGE >= total {
                break;
            }
        }
        let summary = auth.request("/usage-summary", None)?;

        for e in fetched {
            self.events.insert(e.id.clone(), e);
        }
        self.events.retain(|_, e| e.t >= oldest);
        self.limits = parse_limits(&summary);
        self.summary = Some(summary);
        // The store is only a cache, so a failed write costs a slower start.
        let _ = self.save();
        Ok(())
    }

    fn save(&self) -> std::io::Result<()> {
        let Some(path) = &self.store else { return Ok(()) };
        let events: Vec<Value> = self.events().iter().map(to_stored).collect();
        let doc = json!({ "version": STORE_VERSION, "user": self.user, "summary": self.summary, "events": events });
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        // Write then rename, so a reader never sees half a file.
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, doc.to_string())?;
        fs::rename(&tmp, path)
    }
}

struct Auth {
    user: String,
    cookie: String,
}

impl Auth {
    fn from_keychain() -> Result<Auth, String> {
        let out = Command::new("security")
            .args(["find-generic-password", "-s", "cursor-access-token", "-w"])
            .output()
            .map_err(|e| format!("can't run security: {e}"))?;
        if !out.status.success() {
            return Err("no Cursor login in the keychain; run `cursor-agent login`".into());
        }
        let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let user = jwt_subject(&token)
            .and_then(|sub| sub.rsplit('|').next().map(String::from))
            .ok_or("the Cursor login in the keychain can't be read; run `cursor-agent login`")?;
        let cookie = format!("WorkosCursorSessionToken={user}%3A%3A{token}");
        Ok(Auth { user, cookie })
    }

    /// GET, or POST with a JSON body. The request goes to curl on stdin, so the
    /// token never shows in `ps`.
    fn request(&self, path: &str, body: Option<&Value>) -> Result<Value, String> {
        let mut config = format!(
            "url = \"{API}{path}\"\nheader = \"Cookie: {}\"\nheader = \"Origin: https://cursor.com\"\n\
             silent\nshow-error\nmax-time = 30\nwrite-out = \"\\n%{{http_code}}\"\n",
            quoted(&self.cookie)
        );
        if let Some(body) = body {
            config += "header = \"Content-Type: application/json\"\n";
            config += &format!("data = \"{}\"\n", quoted(&body.to_string()));
        }
        let mut child = Command::new("curl")
            .args(["--config", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("can't run curl: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(config.as_bytes()).map_err(|e| format!("curl: {e}"))?;
        }
        let out = child.wait_with_output().map_err(|e| format!("curl: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout);
        let (body, code) = text.rsplit_once('\n').unwrap_or(("", &text));
        match code.trim() {
            "200" => serde_json::from_str(body).map_err(|e| format!("cursor.com sent something unexpected: {e}")),
            "401" | "403" => Err("the Cursor login has expired; run `cursor-agent login`".into()),
            "000" | "" => Err(String::from_utf8_lossy(&out.stderr).trim().trim_start_matches("curl: ").to_string()),
            c => Err(format!("cursor.com answered {c} for {path}")),
        }
    }
}

/// Escape for a double-quoted string in a curl config file.
fn quoted(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// The `sub` claim of a JWT, read without checking the signature.
fn jwt_subject(token: &str) -> Option<String> {
    let payload = base64url(token.split('.').nth(1)?)?;
    let v: Value = serde_json::from_slice(&payload).ok()?;
    v.get("sub")?.as_str().map(String::from)
}

fn base64url(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes().take_while(|&c| c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

fn number(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64)
}

fn parse_event(v: &Value) -> Option<Event> {
    let s = |k: &str| v.get(k).and_then(Value::as_str);
    let tokens = v.get("tokenUsage").map(|u| {
        let n = |k: &str| number(u, k).unwrap_or(0.0) as u64;
        Tokens { input: n("inputTokens"), cache_write: n("cacheWriteTokens"), cache_read: n("cacheReadTokens"), output: n("outputTokens") }
    });
    Some(Event {
        id: s("usageEventId")?.to_string(),
        t: s("timestamp")?.parse::<u64>().ok()? / 1000,
        conversation: s("conversationId").unwrap_or("").to_string(),
        model: s("model").unwrap_or("").to_string(),
        cents: number(v, "chargedCents").unwrap_or(0.0),
        tokens,
    })
}

fn parse_limits(v: &Value) -> Option<Limits> {
    let at = |path: &[&str]| path.iter().try_fold(v, |v, k| v.get(k));
    let n = |path: &[&str]| at(path).and_then(Value::as_f64);
    let ts = |k: &str| v.get(k).and_then(Value::as_str).and_then(clock::parse_ts);
    Some(Limits {
        cycle_start: ts("billingCycleStart")?,
        cycle_end: ts("billingCycleEnd")?,
        api_percent: n(&["individualUsage", "plan", "apiPercentUsed"]).unwrap_or(0.0),
        total_percent: n(&["individualUsage", "plan", "totalPercentUsed"]).unwrap_or(0.0),
        on_demand_cents: n(&["individualUsage", "onDemand", "used"]).unwrap_or(0.0),
        on_demand_limit: n(&["individualUsage", "onDemand", "limit"]),
        team_on_demand_cents: n(&["teamUsage", "onDemand", "used"]).unwrap_or(0.0),
        team_on_demand_limit: n(&["teamUsage", "onDemand", "limit"]),
    })
}

fn to_stored(e: &Event) -> Value {
    let tokens = e.tokens.map(|t| json!([t.input, t.cache_write, t.cache_read, t.output]));
    json!({ "id": e.id, "t": e.t, "c": e.conversation, "m": e.model, "cents": e.cents, "tokens": tokens })
}

fn from_stored(v: &Value) -> Option<Event> {
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(String::from);
    let tokens = v.get("tokens").and_then(Value::as_array).and_then(|a| {
        let n = |i: usize| a.get(i).and_then(Value::as_u64);
        Some(Tokens { input: n(0)?, cache_write: n(1)?, cache_read: n(2)?, output: n(3)? })
    });
    Some(Event {
        id: s("id")?,
        t: v.get("t")?.as_u64()?,
        conversation: s("c").unwrap_or_default(),
        model: s("m").unwrap_or_default(),
        cents: number(v, "cents").unwrap_or(0.0),
        tokens,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_an_event() {
        let v = json!({
            "timestamp": "1794772101932", "model": "claude-opus-5-5-high", "kind": "USAGE_EVENT_KIND_INCLUDED_IN_BUSINESS",
            "tokenUsage": { "inputTokens": 40, "outputTokens": 12289, "cacheWriteTokens": 65852, "cacheReadTokens": 982558, "totalCents": 77.17 },
            "chargedCents": 103.69, "conversationId": "c1", "usageEventId": "e1",
        });
        let e = parse_event(&v).unwrap();
        assert_eq!(e.t, 1_794_772_101);
        assert_eq!(e.tokens, Some(Tokens { input: 40, cache_write: 65852, cache_read: 982558, output: 12289 }));
        assert_eq!(e.cents, 103.69);
        assert_eq!(from_stored(&to_stored(&e)), Some(e.clone()));

        let bare = json!({ "timestamp": "1794772101932", "usageEventId": "e2", "model": "m" });
        let e = parse_event(&bare).unwrap();
        assert_eq!((e.tokens, e.cents), (None, 0.0));
        assert_eq!(from_stored(&to_stored(&e)), Some(e));
    }

    #[test]
    fn reads_limits() {
        let v = json!({
            "billingCycleStart": "2026-11-15T17:10:12.000Z", "billingCycleEnd": "2026-12-15T17:10:12.000Z",
            "individualUsage": {
                "plan": { "used": 105, "limit": 2000, "apiPercentUsed": 0.525, "totalPercentUsed": 0.084 },
                "onDemand": { "used": 0, "limit": null },
            },
            "teamUsage": { "onDemand": { "used": 0, "limit": 500000 } },
        });
        let l = parse_limits(&v).unwrap();
        assert_eq!(l.cycle_start, clock::parse_ts("2026-11-15T17:10:12Z").unwrap());
        assert_eq!((l.api_percent, l.total_percent), (0.525, 0.084));
        assert_eq!((l.on_demand_limit, l.team_on_demand_limit), (None, Some(500000.0)));
    }

    #[test]
    fn reads_the_login() {
        // {"sub":"auth0|user_01","exp":1}
        let token = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhdXRoMHx1c2VyXzAxIiwiZXhwIjoxfQ.sig";
        assert_eq!(jwt_subject(token).as_deref(), Some("auth0|user_01"));
        assert_eq!(jwt_subject("not a token"), None);
        assert_eq!(quoted(r#"{"a":"b\c"}"#), r#"{\"a\":\"b\\c\"}"#);
    }
}
