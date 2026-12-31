//! The scanner on the minutes as they are handed on, and its finds as text, a line a find: day, stock, rule, minute, price, volume since 4:00, distance from the
//! day's high, why unfit.
use super::bars::Fresh;
use crate::files::Store;
use crate::{Res, Ticker};
use std::collections::{BTreeMap, HashMap, HashSet};
use tl_engine::calendar::{Day, Session};
use tl_engine::scan::{Before, Hit, Rule, Scanner, Unfit};
use tl_engine::types::{Bar, SymId, Ts};

pub const HEAD: &str = "day,symbol,rule,minute,price,volume,below_high,unfit\n";

pub fn line(day: Day, names: &[Ticker], rules: &[Rule], h: &Hit) -> String {
    let why = h.unfit.map_or("", Unfit::name);
    format!("{day},{},{},{},{},{},{:.6},{why}\n", names[h.sym as usize], rules[h.rule].name, h.minute, h.price, h.volume, h.below_high)
}

/// The finds of a day, `<DAY>/finds.csv`.
pub struct Finds {
    day: Day,
    names: Vec<Ticker>,
    id: HashMap<Ticker, SymId>,
    scanner: Scanner,
    text: String,
    /// Day, stock and rule of every line: after a restart the day runs through the scanner again, and what is written stays as it is.
    known: HashSet<String>,
}

fn key(line: &str) -> String {
    line.splitn(4, ',').take(3).collect::<Vec<_>>().join(",")
}

impl Finds {
    pub fn open(store: &Store, session: Session, rules: &[Rule], stocks: &BTreeMap<Ticker, Before>) -> Res<Finds> {
        let names: Vec<Ticker> = stocks.keys().cloned().collect();
        let text = store.text(&path(session.day))?.unwrap_or_else(|| HEAD.into());
        Ok(Finds {
            day: session.day, id: names.iter().enumerate().map(|(i, n)| (n.clone(), i as SymId)).collect(), names,
            scanner: Scanner::new(session, rules.to_vec(), stocks.values().copied().map(Some).collect()), known: text.lines().map(key).collect(), text,
        })
    }

    /// The new lines, stored already.
    pub fn add(&mut self, store: &Store, fresh: &Fresh) -> Res<Vec<String>> {
        let ours = |x: &[super::bars::Minute]| x.iter().filter_map(|m| Some(m.bar(*self.id.get(&m.ticker)?))).collect::<Vec<Bar>>();
        let (late, minutes) = (ours(&fresh.late), ours(&fresh.minutes));
        self.scanner.late(&late);
        let mut by: BTreeMap<Ts, Vec<Bar>> = BTreeMap::new();
        minutes.into_iter().for_each(|b| by.entry(b.ts).or_default().push(b));
        let mut new = Vec::new();
        for bars in by.values() {
            for h in self.scanner.minute(bars)? {
                let l = line(self.day, &self.names, self.scanner.rules(), &h);
                if self.known.insert(key(&l)) {
                    new.push(l);
                }
            }
        }
        if !new.is_empty() {
            self.text += &new.concat();
            store.write_text(&path(self.day), &self.text)?;
        }
        Ok(new)
    }
}

fn path(day: Day) -> String {
    format!("{day}/finds.csv")
}
