//! Requests to Alpaca: one shared limit of requests a minute, retries, and answers as text.
use crate::Res;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GetError {
    /// the request itself is refused (400, 422): one of its tickers is not known there
    Refused(String),
    Failed(String),
}

impl GetError {
    pub fn text(self) -> String {
        match self {
            GetError::Refused(x) | GetError::Failed(x) => x,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    /// accounts and assets
    Trading,
    Data,
}

/// Where answers come from: Alpaca, or a made-up one in a test.
pub trait Source: Sync {
    fn get(&self, host: Host, path: &str, query: &[(&str, &str)]) -> Result<String, GetError>;
}

/// Spaces requests evenly, those of all threads together.
struct Limiter {
    every: Duration,
    next: Mutex<Instant>,
}

impl Limiter {
    fn wait(&self) {
        let now = Instant::now();
        let slot = {
            // a thread that panicked while it held the time leaves a time that is still good
            let mut next = self.next.lock().unwrap_or_else(|x| x.into_inner());
            let slot = now.max(*next);
            *next = slot + self.every;
            slot
        };
        std::thread::sleep(slot.saturating_duration_since(now));
    }
    fn pause(&self, d: Duration) {
        let mut next = self.next.lock().unwrap_or_else(|x| x.into_inner());
        *next = (*next).max(Instant::now() + d);
    }
}

const TRIES: u32 = 7;

pub struct Alpaca {
    agent: ureq::Agent,
    key: String,
    secret: String,
    limiter: Limiter,
    /// Others share the limit and come first: the first answer "too many requests" ends all asking.
    yields: bool,
    limited: AtomicBool,
}

impl Alpaca {
    pub fn that_yields(self) -> Alpaca {
        Alpaca { yields: true, ..self }
    }
    pub fn gave_way(&self) -> bool {
        self.yields && self.limited.load(Ordering::Relaxed)
    }

    /// The keys are read from the environment, else from a file of KEY=VALUE lines.
    pub fn new(env_file: Option<&Path>, per_minute: u32) -> Res<Alpaca> {
        let text = env_file.map_or(Ok(String::new()), |f| std::fs::read_to_string(f).map_err(|x| format!("{}: {x}", f.display())))?;
        let named = |name: &str| {
            let line = |l: &str| l.trim().trim_start_matches("export ").split_once('=').filter(|(k, _)| k.trim() == name).map(|(_, v)| v.trim().trim_matches(['"', '\'']).to_string());
            std::env::var(name).ok().or_else(|| text.lines().find_map(line)).filter(|v| !v.is_empty()).ok_or_else(|| format!("{name} is not set"))
        };
        let agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(60))).http_status_as_error(false).build().into();
        let limiter = Limiter { every: Duration::from_secs(60) / per_minute.max(1), next: Mutex::new(Instant::now()) };
        Ok(Alpaca { agent, key: named("APCA_API_KEY_ID")?, secret: named("APCA_API_SECRET_KEY")?, limiter, yields: false, limited: AtomicBool::new(false) })
    }

    /// One request: the status, the seconds until the limit is reset, the text.
    fn once(&self, url: &str, query: &[(&str, &str)]) -> Result<(u16, Option<u64>, String), String> {
        let r = self.agent.get(url).header("APCA-API-KEY-ID", &self.key).header("APCA-API-SECRET-KEY", &self.secret).query_pairs(query.iter().copied());
        let mut r = r.call().map_err(|x| x.to_string())?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let reset = r.headers().get("X-Ratelimit-Reset").and_then(|v| v.to_str().ok()?.parse::<u64>().ok()).map(|t| t.saturating_sub(now));
        let text = r.body_mut().with_config().limit(500 << 20).read_to_string().map_err(|x| x.to_string())?;
        Ok((r.status().as_u16(), reset, text))
    }
}

impl Source for Alpaca {
    fn get(&self, host: Host, path: &str, query: &[(&str, &str)]) -> Result<String, GetError> {
        let url = match host {
            Host::Trading => format!("https://paper-api.alpaca.markets{path}"),
            Host::Data => format!("https://data.alpaca.markets{path}"),
        };
        let mut why = String::new();
        for n in 0..TRIES {
            if self.gave_way() {
                return Err(GetError::Failed(format!("{path}: too many requests, and others come first")));
            }
            self.limiter.wait();
            match self.once(&url, query) {
                Ok((200..=299, _, text)) => return Ok(text),
                Ok((429, reset, _)) => {
                    why = "too many requests".into();
                    self.limited.store(true, Ordering::Relaxed);
                    if self.yields {
                        continue;
                    }
                    self.limiter.pause(Duration::from_secs(reset.unwrap_or(60).min(120) + 1));
                    continue;
                }
                Ok((s @ 400..=499, _, text)) => {
                    let what = format!("{path}: {s}: {}", text.chars().take(300).collect::<String>());
                    return Err(if matches!(s, 400 | 422) { GetError::Refused(what) } else { GetError::Failed(what) });
                }
                Ok((s, _, _)) => why = format!("answer {s}"),
                Err(x) => why = x,
            }
            if n + 1 < TRIES {
                std::thread::sleep(Duration::from_secs(1 << n));
            }
        }
        Err(GetError::Failed(format!("{path}: given up after {TRIES} tries: {why}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_that_yields_asks_nothing_more_once_there_were_too_many() {
        let a = Alpaca {
            agent: ureq::agent(), key: String::new(), secret: String::new(), limiter: Limiter { every: Duration::ZERO, next: Mutex::new(Instant::now()) }, yields: false,
            limited: AtomicBool::new(true),
        };
        assert!(!a.gave_way(), "the others wait and go on");
        let a = a.that_yields();
        assert!(a.gave_way());
        assert!(a.get(Host::Data, "/v2/x", &[]).unwrap_err().text().contains("others come first"));
    }
}
