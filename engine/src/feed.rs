//! Sources of events. Replay from files and, later, a live stream give the same `Event`s in the same order.
use crate::account::Stop;
use crate::types::*;
use std::collections::VecDeque;

pub trait Feed {
    /// Events in the order of `Event::key`.
    fn next(&mut self) -> Option<Event>;
}

/// Events from memory, put in stream order. For tests.
pub struct VecFeed(std::vec::IntoIter<Event>);

impl VecFeed {
    pub fn new(mut events: Vec<Event>) -> Self {
        events.sort_by_key(Event::key);
        VecFeed(events.into_iter())
    }
}

impl Feed for VecFeed {
    fn next(&mut self) -> Option<Event> {
        self.0.next()
    }
}

/// Says when a source has gone silent: when in regular trading (`Phase::Open` to `Close`) no price of any stock has come for `patience`, an `Event::Stop` with
/// `NoPrices` for every account, and its end at the next price, before anybody sees that one. Goes by the time of the events, so a replay stops where the run
/// itself did. `patience` has to fit how often these stocks trade together.
pub struct Quiet<F> {
    from: F,
    patience: Ts,
    /// The first event after `ready`.
    ahead: Option<Event>,
    /// To be given out.
    ready: VecDeque<Event>,
    /// Since when we wait, in regular trading.
    since: Option<Ts>,
    silent: bool,
}

impl<F: Feed> Quiet<F> {
    pub fn new(mut from: F, patience: Ts) -> Quiet<F> {
        assert!(patience > 0, "every feed is silent between two events");
        let ahead = from.next();
        Quiet { from, patience, ahead, ready: VecDeque::new(), since: None, silent: false }
    }

    fn silence(&mut self) {
        if let Some(since) = self.since.filter(|_| !self.silent) {
            self.ready.push_back(Event::Stop { ts: since + self.patience, who: None, why: Stop::NoPrices, on: true });
            self.silent = true;
        }
    }

    /// Reads the events of the next moment.
    fn moment(&mut self) {
        let Some(ts) = self.ahead.map(|e| e.ts()) else { return self.silence() };
        if self.since.is_some_and(|s| ts > s + self.patience) {
            self.silence();
        }
        let first = self.ready.len();
        while let Some(e) = self.ahead.filter(|e| e.ts() == ts) {
            self.ready.push_back(e);
            self.ahead = self.from.next();
        }
        let price = |e: &Event| matches!(e, Event::Bar(_) | Event::Quote(_) | Event::Trade(_));
        if self.ready.iter().skip(first).any(price) {
            self.since = self.since.map(|_| ts);
            if self.silent {
                self.silent = false;
                self.ready.insert(first, Event::Stop { ts, who: None, why: Stop::NoPrices, on: false });
            }
        }
        for e in self.ready.iter().skip(first) {
            match e {
                Event::Phase { phase: Phase::Open, .. } => self.since = Some(ts),
                Event::Phase { phase: Phase::Close | Phase::Day, .. } => self.since = None,
                Event::Bar(_) | Event::Split { .. } | Event::Dividend { .. } | Event::Gone { .. } | Event::Halt { .. } | Event::Resume { .. } | Event::Stop { .. }
                | Event::Quote(_) | Event::Trade(_) => {}
            }
        }
    }
}

impl<F: Feed> Feed for Quiet<F> {
    fn next(&mut self) -> Option<Event> {
        if self.ready.is_empty() {
            self.moment();
        }
        self.ready.pop_front()
    }
}

/// Class of a print from its condition codes as Alpaca delivers them (`"@,T,I"`, `" ,F"`), tapes A, B and C.
/// - Late: `Z` sold out of sequence, `U` the same outside regular hours, `L` sold last, `G` bunched sold,
///   `P` prior reference price, `2` `3` stopped stock sold last / out of sequence.
/// - Special: `C` cash, `N` next day, `R` seller, `V` contingent, `4` derivatively priced, `7` qualified contingent,
///   `H` price variation, `B` `W` average price and bunched, `M` `Q` official close and open, `9` corrected close.
///
/// Late wins when both apply, then special. An odd lot is `I`, also in an auction; `6` is the closing auction. Everything else is regular, extended hours (`T`) included.
pub fn classify(conditions: &str) -> TradeClass {
    let mut class = TradeClass::Regular;
    for c in conditions.split(',').map(str::trim) {
        match c {
            "Z" | "U" | "L" | "G" | "P" | "2" | "3" => return TradeClass::Late,
            "C" | "N" | "R" | "V" | "4" | "7" | "H" | "B" | "W" | "M" | "Q" | "9" => class = TradeClass::Special,
            "6" if class == TradeClass::Regular => class = TradeClass::Closing,
            "I" if class.sets_last() => class = TradeClass::OddLot,
            _ => {}
        }
    }
    class
}

/// Alpaca gives quote sizes in round lots of 100 up to 2025-10-31 and in shares from 2025-11-03 on.
/// `date` is `YYYY-MM-DD`.
pub fn quote_size_unit(date: &str) -> u32 {
    if date < "2025-11-03" {
        100
    } else {
        1
    }
}
