//! All that is recorded of a day, asked for when it is due. One list that fails holds up no other. After a failure it is asked
//! again later and later (`longest`): a site that refuses us must not be asked a thousand times a day, it could shut out the whole server.
//!
//! The minutes and the scanner go by the time `delay` behind the clock. The lists of halts, stocks and loans say what is true now; their rows carry the time they
//! were asked for, which is when they were known.
use super::bars::{stored, Fresh, Market};
use super::changes::Changes;
use super::finds::Finds;
use super::halts::{Halts, List};
use super::offers::{assets, loans, Asset, Loan};
use crate::alpaca::{Host, Source};
use crate::download::{Utc, SECOND};
use crate::files::Store;
use crate::{Res, Ticker};
use std::collections::BTreeMap;
use tl_engine::calendar::{Day, Session, LATE};
use tl_engine::scan::{Before, Rule};
use tl_engine::types::MINUTE;

/// Everything that is asked for: the real thing, or stored answers of a past day.
pub trait Outside: Source {
    fn halts(&self, list: List) -> Res<String>;
    fn loans(&self) -> Res<String>;
}

const OFFERS_EVERY: i64 = 15;

/// New York's list has nearly all halts and answers always; Nasdaq's site refuses programs that ask often.
const fn halts_every(list: List) -> i64 {
    match list {
        List::Nasdaq => 10,
        List::NewYork => 1,
    }
}

/// Minutes after a failure, twice as many after each further one.
const FIRST_WAIT: i64 = 2;
/// New York's list is the only source of halts: it is asked more often than the others, so that little is missed once it answers again.
fn longest(what: &str) -> i64 {
    if what == List::NewYork.name() { 10 } else { 60 }
}
/// Minutes without an answer, beyond the usual pause, after which somebody is told.
const SILENT: i64 = 10;

/// Which source has not answered since when, and whether that was told.
struct Silence(BTreeMap<&'static str, (Utc, bool)>);

impl Silence {
    /// What to tell, once when a source falls silent and once when it answers again. `answered`: whether it did just now.
    fn hear(&mut self, what: &'static str, every: i64, now: Utc, answered: bool) -> Option<Alert> {
        let x = self.0.entry(what).or_insert((now, false));
        let minutes = (now.0 - x.0 .0) / MINUTE;
        if answered {
            let told = std::mem::replace(x, (now, false)).1;
            return told.then(|| Alert { silent: false, text: format!("Recorder: {what} answers again after {minutes} minutes") });
        }
        if x.1 || minutes < every + SILENT {
            return None;
        }
        x.1 = true;
        Some(Alert { silent: true, text: format!("Recorder: {what} has not answered for {minutes} minutes") })
    }
}

/// For the dashboard.
#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    /// A source fell silent; otherwise it answers again.
    pub silent: bool,
    pub text: String,
}

/// When a list is asked for next, and how often in a row it has failed.
#[derive(Default)]
struct Due(BTreeMap<&'static str, (Utc, u32)>);

impl Due {
    fn now(&self, what: &'static str, now: Utc) -> bool {
        self.0.get(what).is_none_or(|x| x.0 <= now)
    }
    /// Some seconds early, so that a slow answer does not cost a minute.
    fn after(now: Utc, minutes: i64) -> Utc {
        Utc(now.0 + minutes * MINUTE - 10 * SECOND)
    }
    fn answered(&mut self, what: &'static str, every: i64, now: Utc) {
        self.0.insert(what, (Due::after(now, every), 0));
    }
    fn failed(&mut self, what: &'static str, every: i64, now: Utc) {
        let n = self.0.get(what).map_or(0, |x| x.1);
        let wait = (FIRST_WAIT << n.min(8)).min(longest(what).max(every));
        self.0.insert(what, (Due::after(now, wait), n + 1));
    }
}

pub struct Recording {
    day: Day,
    delay: i64,
    market: Market,
    finds: Finds,
    assets: Changes<Asset>,
    loans: Changes<Loan>,
    halts: Halts,
    /// The lists of halts that are asked for.
    lists: Vec<List>,
    due: Due,
    silence: Silence,
}

/// What a turn brought.
#[derive(Default)]
pub struct Turn {
    pub fresh: Vec<Fresh>,
    pub finds: Vec<String>,
    pub failed: Vec<String>,
    pub alerts: Vec<Alert>,
}

impl Recording {
    /// Goes on where the stored day ends: the scanner sees its minutes once more. `delay` in minutes.
    pub fn open(store: &Store, session: Session, rules: &[Rule], stocks: &BTreeMap<Ticker, Before>, delay: i64, lists: &[List]) -> Res<Recording> {
        let day = session.day;
        let mut finds = Finds::open(store, session, rules, stocks)?;
        finds.add(store, &Fresh { minutes: stored(store, day)?, ..Fresh::default() })?;
        let (assets, loans) = (Changes::open(store, day)?, Changes::open(store, day)?);
        let mut due = Due::default();
        assets.last().into_iter().for_each(|t| due.answered("assets", OFFERS_EVERY, t));
        loans.last().into_iter().for_each(|t| due.answered("loans", OFFERS_EVERY, t));
        let mut market = Market::open(store, day)?;
        market.watch(watched(&assets));
        Ok(Recording { day, delay, market, finds, assets, loans, halts: Halts::open(store, day)?, lists: lists.to_vec(), due, silence: Silence(BTreeMap::new()) })
    }

    /// The day's last minute is stored.
    pub fn over(&self) -> bool {
        self.market.until() >= Utc(self.day.at(LATE))
    }

    /// Asks for all that is due at `now`.
    pub fn turn(&mut self, out: &dyn Outside, store: &Store, now: Utc) -> Turn {
        let mut t = Turn::default();
        for list in self.lists.clone() {
            let r = self.ask(list.name(), halts_every(list), now, |r| r.halts.add(store, r.day, list, now, list.parse(&out.halts(list)?)?));
            t.failed.extend(r.err());
        }
        let r = self.ask("assets", OFFERS_EVERY, now, |r| {
            let text = out.get(Host::Trading, "/v2/assets", &[("status", "active"), ("asset_class", "us_equity")]).map_err(|x| x.text())?;
            r.assets.add(store, now, assets(&text)?)
        });
        t.failed.extend(r.err());
        self.market.watch(watched(&self.assets));
        let r = self.ask("loans", OFFERS_EVERY, now, |r| r.loans.add(store, now, loans(&out.loans()?)?.1));
        t.failed.extend(r.err());
        let r = self.minutes(out, store, now, &mut t.fresh, &mut t.finds);
        t.alerts.extend(self.silence.hear("minutes", 1, now, r.is_ok()));
        t.failed.extend(r.err().map(|x| format!("minutes: {x}")));
        t.alerts.extend(self.lists.clone().into_iter().filter_map(|l| self.heard(l.name(), halts_every(l), now)));
        t.alerts.extend(["assets", "loans"].into_iter().filter_map(|l| self.heard(l, OFFERS_EVERY, now)));
        t
    }

    /// Whether the last request, made now or earlier, was answered.
    fn heard(&mut self, what: &'static str, every: i64, now: Utc) -> Option<Alert> {
        let answered = self.due.0.get(what).is_some_and(|x| x.1 == 0);
        self.silence.hear(what, every, now, answered)
    }

    fn ask(&mut self, what: &'static str, every: i64, now: Utc, f: impl FnOnce(&mut Recording) -> Res<usize>) -> Res<()> {
        if !self.due.now(what, now) {
            return Ok(());
        }
        match f(self) {
            Ok(_) => self.due.answered(what, every, now),
            Err(x) => {
                self.due.failed(what, every, now);
                return Err(format!("{what}: {x}"));
            }
        }
        Ok(())
    }

    fn minutes(&mut self, out: &dyn Outside, store: &Store, now: Utc, fresh: &mut Vec<Fresh>, finds: &mut Vec<String>) -> Res<()> {
        while let Some(x) = self.market.step(out, store, Utc(now.0 - self.delay * MINUTE), now)? {
            finds.extend(self.finds.add(store, &x)?);
            fresh.push(x);
        }
        Ok(())
    }
}

fn watched(a: &Changes<Asset>) -> Vec<Ticker> {
    a.rows().filter(|a| a.watched()).map(|a| a.symbol.clone()).collect()
}
