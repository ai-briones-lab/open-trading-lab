//! Finds stocks that move, minute by minute, from the bars of the whole market. One scanner for past days, delayed prices and live ones: it sees a minute
//! when it is over and knows of the day nothing else but `Before`, all of it known before 4:00.
//!
//! What it looks for is a list of [`Rule`]s, yours, from a file (`examples/scanner.json`). Each finds a stock at most once a day.
use crate::calendar::{NyClock, Session, EARLY, LATE};
use crate::types::{Bar, SymId, Ts};
use crate::units::Price;

/// A close within a range of prices, so far above yesterday's, once so much has traded.
#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub name: String,
    /// Dollars, both included.
    pub from: f64,
    pub to: f64,
    /// Above yesterday's close: 0.2 is 20%.
    pub up: f64,
    /// Shares since 4:00, as a multiple of a usual day's.
    pub busy: f64,
    pub shares: f64,
    /// Its last bar begins so many minutes before the close.
    pub until: i64,
}

impl Rule {
    /// `[{"name": "riser", "from": 1, "to": 100, "up": 0.2, "busy": 2, "shares": 500000, "until": 60}]`
    pub fn list(text: &str) -> Result<Vec<Rule>, String> {
        let json: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let one = |v: &serde_json::Value| {
            let name = v["name"].as_str().filter(|n| !n.is_empty() && !n.contains([',', '\n'])).ok_or("a rule needs a name, without a comma")?;
            let n = |k: &str| v[k].as_f64().filter(|x| *x >= 0.0).ok_or_else(|| format!("rule {name}: {k} is no number from 0 on"));
            if let Some(k) = v.as_object().into_iter().flat_map(|o| o.keys()).find(|k| !["name", "from", "to", "up", "busy", "shares", "until"].contains(&k.as_str())) {
                return Err(format!("rule {name}: unknown setting {k}"));
            }
            Ok(Rule { name: name.into(), from: n("from")?, to: n("to")?, up: n("up")?, busy: n("busy")?, shares: n("shares")?, until: n("until")? as i64 })
        };
        let rules = json.as_array().ok_or("not a list of rules")?.iter().map(one).collect::<Result<Vec<_>, String>>()?;
        let twice = rules.iter().enumerate().any(|(i, r)| rules[..i].iter().any(|x| x.name == r.name));
        if rules.is_empty() || twice { Err("at least one rule, each with a name of its own".into()) } else { Ok(rules) }
    }

    /// The highest close of yesterday from which a stock can still come into the range.
    pub fn highest(&self) -> f64 {
        self.to / (1.0 + self.up)
    }

    fn fits(&self, close: f64, volume: f64, before: &Before, left: i64) -> bool {
        let busy = volume >= (self.busy * before.usual).max(self.shares);
        busy && (self.from..=self.to).contains(&close) && close >= (1.0 + self.up) * before.close.dollars() && left >= self.until
    }
}

/// Why a stock is not looked for on a day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Unfit {
    /// Neither a common share nor an ADR.
    NotCommon,
    /// No listing covers the day, or it begins on it: yesterday's close may be another company's.
    OwnerUnclear,
    /// A split within a few days: a price that steps is no rise.
    Split,
    /// Yesterday's close differs from the one of the minute bars.
    OtherClose,
    /// The same bars under a second ticker.
    Copy,
}

impl Unfit {
    pub fn name(self) -> &'static str {
        match self {
            Unfit::NotCommon => "not_common",
            Unfit::OwnerUnclear => "owner_unclear",
            Unfit::Split => "split",
            Unfit::OtherClose => "other_close",
            Unfit::Copy => "copy",
        }
    }
}

/// What is known of a stock before the day.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Before {
    pub close: Price,
    /// Shares traded on a usual day: the mean of the days before.
    pub usual: f64,
    pub unfit: Option<Unfit>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    /// The end of the minute that shows it.
    pub ts: Ts,
    /// Its beginning, in minutes after midnight in New York.
    pub minute: i64,
    pub sym: SymId,
    /// The place of the rule in the list.
    pub rule: usize,
    pub price: f64,
    /// Since 4:00.
    pub volume: f64,
    /// Close against the highest price of the day so far: -0.1 is 10% below.
    pub below_high: f64,
    /// Found all the same, so that nothing is left out unseen.
    pub unfit: Option<Unfit>,
}

#[derive(Clone, Default)]
struct Today {
    volume: f64,
    high: f64,
    /// By rule.
    found: Vec<bool>,
    unfit: Option<Unfit>,
}

impl Today {
    fn add(&mut self, b: &Bar) {
        self.volume += b.volume;
        self.high = self.high.max(b.high);
    }
}

/// One day.
pub struct Scanner {
    session: Session,
    rules: Vec<Rule>,
    clock: NyClock,
    /// By name of the run; `None`: not looked at.
    before: Vec<Option<Before>>,
    today: Vec<Today>,
    seen: Ts,
}

impl Scanner {
    pub fn new(session: Session, rules: Vec<Rule>, before: Vec<Option<Before>>) -> Scanner {
        let today = before.iter().map(|b| Today { unfit: b.and_then(|b| b.unfit), found: vec![false; rules.len()], ..Today::default() }).collect();
        Scanner { session, rules, clock: NyClock::default(), before, today, seen: Ts::MIN }
    }

    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// The bars of one minute that is over, of all stocks, in any order. A minute is given once and never after a later one: what was found cannot be
    /// taken back, so anything else is refused, and the caller decides what a late bar means.
    pub fn minute(&mut self, bars: &[Bar]) -> Result<Vec<Hit>, String> {
        let Some(first) = bars.first() else { return Ok(Vec::new()) };
        let (day, minute) = self.clock.split(first.began());
        if day != self.session.day || !(EARLY..LATE).contains(&minute) {
            return Err(format!("a bar of {day}, minute {minute}: the scanner is for {}", self.session.day));
        }
        if first.ts <= self.seen || bars.iter().any(|b| b.ts != first.ts) {
            return Err(format!("{day}, minute {minute}: bars of several minutes, or of one already seen"));
        }
        self.seen = first.ts;
        let mut bars: Vec<(&Bar, Before)> = bars.iter().filter_map(|b| Some((b, (*self.before.get(b.sym as usize)?)?))).collect();
        bars.sort_by_key(|(b, _)| b.sym);
        if let Some(w) = bars.windows(2).find(|w| w[0].0.sym == w[1].0.sym) {
            return Err(format!("{day}, minute {minute}: two bars of name {}", w[0].0.sym));
        }
        let mut found = Vec::new();
        for (b, before) in &bars {
            let t = &mut self.today[b.sym as usize];
            t.add(b);
            for (i, r) in self.rules.iter().enumerate() {
                if !t.found[i] && r.fits(b.close, t.volume, before, self.session.close - minute) {
                    t.found[i] = true;
                    found.push((*b, i));
                }
            }
        }
        self.mark_copies(&found);
        Ok(found.into_iter().map(|(b, rule)| self.hit(b, minute, rule)).collect())
    }

    /// Bars that came after their minute was given, or before the stock was watched: they count for the day's volume and high from the next minute on. What was
    /// found stays found.
    pub fn late(&mut self, bars: &[Bar]) {
        for b in bars.iter().filter(|b| self.before.get(b.sym as usize).is_some_and(Option::is_some)) {
            self.today[b.sym as usize].add(b);
        }
    }

    /// Of stocks found in one minute at the same price and volume only the first is a stock of its own.
    fn mark_copies(&mut self, found: &[(&Bar, usize)]) {
        let mut kept: Vec<(f64, f64, SymId)> = Vec::new();
        for (b, _) in found {
            let t = &mut self.today[b.sym as usize];
            if t.unfit.is_none() {
                match kept.iter().any(|k| (k.0, k.1) == (b.close, t.volume) && k.2 != b.sym) {
                    true => t.unfit = Some(Unfit::Copy),
                    false => kept.push((b.close, t.volume, b.sym)),
                }
            }
        }
    }

    fn hit(&self, b: &Bar, minute: i64, rule: usize) -> Hit {
        let t = &self.today[b.sym as usize];
        Hit { ts: b.ts, minute, sym: b.sym, rule, price: b.close, volume: t.volume, below_high: b.close / t.high - 1.0, unfit: t.unfit }
    }
}
