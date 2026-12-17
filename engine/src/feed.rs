//! Sources of events. Replay from files and, later, a live stream give the same `Event`s in the same order.
use crate::types::*;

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

/// Class of a print from its condition codes as Alpaca delivers them (`"@,T,I"`, `" ,F"`), tapes A, B and C.
/// - Late: `Z` sold out of sequence, `U` the same outside regular hours, `L` sold last, `G` bunched sold,
///   `P` prior reference price, `2` `3` stopped stock sold last / out of sequence.
/// - Special: `C` cash, `N` next day, `R` seller, `V` contingent, `4` derivatively priced, `7` qualified contingent,
///   `H` price variation, `B` `W` average price and bunched, `M` `Q` official close and open, `9` corrected close.
///
/// Late wins when both apply. Everything else is regular, odd lots (`I`) and extended hours (`T`) included.
pub fn classify(conditions: &str) -> TradeClass {
    let mut class = TradeClass::Regular;
    for c in conditions.split(',').map(str::trim) {
        match c {
            "Z" | "U" | "L" | "G" | "P" | "2" | "3" => return TradeClass::Late,
            "C" | "N" | "R" | "V" | "4" | "7" | "H" | "B" | "W" | "M" | "Q" | "9" => class = TradeClass::Special,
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
