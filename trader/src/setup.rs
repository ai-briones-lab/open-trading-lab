//! The setup: which account, and which books trade what. A JSON file; a word that is not known stops the start.
use crate::bars::Plan;
use crate::calls::Rule;
use crate::fact::Orders;
use crate::names::{plain, BookId, Ticker};
use crate::risk::Limits;
use crate::Res;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use tl_engine::units::Usd;

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Which {
    /// Made-up money.
    Paper {},
    /// Real money. The number has to be that of the account that the keys open, so that no wrong key ever trades.
    Real { number: String },
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    pub account: Which,
    pub prices: Plan,
    pub books: BTreeMap<BookId, BookSetup>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BookSetup {
    pub strategy: Rule,
    /// Each gets an equal part of what the book is worth.
    pub tickers: Vec<Ticker>,
    /// It begins with. Changing it later changes nothing: the record knows what the book has.
    #[serde(with = "plain::usd")]
    pub dollars: Usd,
    pub orders: Orders,
    #[serde(default)]
    pub limits: Limits,
}

impl Setup {
    pub fn read(path: &Path) -> Res<Setup> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Setup::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn parse(text: &str) -> Res<Setup> {
        let s: Setup = serde_json::from_str(text).map_err(|e| e.to_string())?;
        for (id, b) in &s.books {
            let wrong = |what: &str| -> Res<Setup> { Err(format!("book {id}: {what}")) };
            if !(2..=12).contains(&id.0.len()) || !id.0.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) {
                return wrong("a name has 2 to 12 letters a to z or digits");
            }
            if b.tickers.is_empty() || b.tickers.iter().collect::<BTreeSet<_>>().len() < b.tickers.len() {
                return wrong("it needs tickers, each once");
            }
            if b.tickers.iter().any(|t| t.0.is_empty() || !t.0.bytes().all(|c| c.is_ascii_uppercase() || c == b'.')) {
                return wrong("tickers are written in capitals");
            }
            let l = &b.limits;
            if b.dollars <= Usd::ZERO || !(l.most_held > 0.0 && l.daily_loss_percent > 0.0 && l.orders_a_day > 0) {
                return wrong("money and limits are above zero");
            }
            b.strategy.check().map_err(|e| format!("book {id}: {e}"))?;
        }
        if s.books.is_empty() { Err("no books".into()) } else { Ok(s) }
    }

    pub fn tickers(&self) -> Vec<String> {
        self.books.values().flat_map(|b| b.tickers.iter().map(|t| t.0.clone())).collect::<BTreeSet<_>>().into_iter().collect()
    }

    pub fn to_broker(&self) -> bool {
        self.books.values().any(|b| b.orders == Orders::Broker)
    }
}
