//! The corporate actions as listed, one row each, and what they say about tickers that end or change hands.
use crate::columns::Table;
use crate::{Res, Ticker};
use std::path::Path;
use std::sync::Arc;
use tl_engine::calendar::Day;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    CashDividend,
    StockDividend,
    ForwardSplit,
    ReverseSplit,
    UnitSplit,
    NameChange,
    CashMerger,
    StockMerger,
    StockAndCashMerger,
    SpinOff,
    Redemption,
    WorthlessRemoval,
    /// Kinds that move no price here; only their CUSIPs are used.
    Other,
}

impl Kind {
    pub fn parse(s: &str) -> Kind {
        match s {
            "cash_dividends" => Kind::CashDividend,
            "stock_dividends" => Kind::StockDividend,
            "forward_splits" => Kind::ForwardSplit,
            "reverse_splits" => Kind::ReverseSplit,
            "unit_splits" => Kind::UnitSplit,
            "name_changes" => Kind::NameChange,
            "cash_mergers" => Kind::CashMerger,
            "stock_mergers" => Kind::StockMerger,
            "stock_and_cash_mergers" => Kind::StockAndCashMerger,
            "spin_offs" => Kind::SpinOff,
            "redemptions" => Kind::Redemption,
            "worthless_removals" => Kind::WorthlessRemoval,
            _ => Kind::Other,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Kind::CashDividend => "cash_dividends",
            Kind::StockDividend => "stock_dividends",
            Kind::ForwardSplit => "forward_splits",
            Kind::ReverseSplit => "reverse_splits",
            Kind::UnitSplit => "unit_splits",
            Kind::NameChange => "name_changes",
            Kind::CashMerger => "cash_mergers",
            Kind::StockMerger => "stock_mergers",
            Kind::StockAndCashMerger => "stock_and_cash_mergers",
            Kind::SpinOff => "spin_offs",
            Kind::Redemption => "redemptions",
            Kind::WorthlessRemoval => "worthless_removals",
            Kind::Other => "other",
        }
    }
    pub fn merges(self) -> bool {
        matches!(self, Kind::CashMerger | Kind::StockMerger | Kind::StockAndCashMerger)
    }
    /// A forward or reverse split.
    pub fn splits(self) -> bool {
        matches!(self, Kind::ForwardSplit | Kind::ReverseSplit)
    }
}

type Text = Option<Arc<str>>;

/// A listed action. A field that its kind does not have is `None`.
#[derive(Clone, Debug)]
pub struct Action {
    pub kind: Kind,
    pub id: Text,
    pub symbol: Text,
    pub cusip: Text,
    pub old_symbol: Text,
    pub old_cusip: Text,
    pub new_symbol: Text,
    pub new_cusip: Text,
    pub acquiree_symbol: Text,
    pub acquiree_cusip: Text,
    pub acquirer_symbol: Text,
    pub acquirer_cusip: Text,
    pub source_symbol: Text,
    pub source_cusip: Text,
    pub alternate_symbol: Text,
    pub alternate_cusip: Text,
    pub currency: Text,
    pub special: bool,
    pub ex: Option<Day>,
    pub effective: Option<Day>,
    pub process: Option<Day>,
    pub record: Option<Day>,
    pub rate: Option<f64>,
    pub new_rate: Option<f64>,
    pub old_rate: Option<f64>,
    pub acquiree_rate: Option<f64>,
    pub acquirer_rate: Option<f64>,
    pub cash_rate: Option<f64>,
    pub source_rate: Option<f64>,
}

const TEXT: [&str; 20] = [
    "type", "id", "symbol", "cusip", "old_symbol", "old_cusip", "new_symbol", "new_cusip", "acquiree_symbol", "acquiree_cusip", "acquirer_symbol",
    "acquirer_cusip", "source_symbol", "source_cusip", "alternate_symbol", "alternate_cusip", "currency", "ex_date", "effective_date", "process_date",
];
const NUMBER: [&str; 7] = ["rate", "new_rate", "old_rate", "acquiree_rate", "acquirer_rate", "cash_rate", "source_rate"];

/// A listed date; one outside 1990 to 2099 is a slip of the source (one record says 3026) and counts as missing.
fn listed_day(s: &Text) -> Option<Day> {
    let s = s.as_deref()?;
    (("1990".."2100").contains(&s)).then(|| Day::parse(s.get(..10)?).ok()).flatten()
}

impl Action {
    /// A split entered by hand: `ratio` new shares for one.
    pub fn split_by_hand(symbol: &str, ex: Day, ratio: f64, source: &str) -> Action {
        let kind = if ratio < 1.0 { Kind::ReverseSplit } else { Kind::ForwardSplit };
        Action { symbol: Some(symbol.into()), ex: Some(ex), new_rate: Some(ratio), old_rate: Some(1.0), id: Some(source.into()), ..Action::empty(kind) }
    }

    pub fn empty(kind: Kind) -> Action {
        Action {
            kind, id: None, symbol: None, cusip: None, old_symbol: None, old_cusip: None, new_symbol: None, new_cusip: None, acquiree_symbol: None,
            acquiree_cusip: None, acquirer_symbol: None, acquirer_cusip: None, source_symbol: None, source_cusip: None, alternate_symbol: None,
            alternate_cusip: None, currency: None, special: false, ex: None, effective: None, process: None, record: None, rate: None, new_rate: None,
            old_rate: None, acquiree_rate: None, acquirer_rate: None, cash_rate: None, source_rate: None,
        }
    }

    /// The day on which it counts for the end or start of a ticker.
    pub fn day(&self) -> Option<Day> {
        self.effective.or(self.process).or(self.ex)
    }

    /// A company that takes over itself: a holding company put on top, ADRs turned into shares. The holders stay.
    pub fn takes_over_itself(&self) -> bool {
        matches!(self.kind, Kind::StockMerger | Kind::StockAndCashMerger) && self.acquiree_symbol.is_some() && self.acquiree_symbol == self.acquirer_symbol
    }
}

/// Every action of the files `YEAR.parquet` in a folder, in the order of the years.
pub fn load(folder: &Path) -> Res<Vec<Action>> {
    let mut files: Vec<_> = std::fs::read_dir(folder).map_err(|x| format!("{}: {x}", folder.display()))?.filter_map(|x| Some(x.ok()?.path())).collect();
    files.retain(|f| f.extension().is_some_and(|x| x == "parquet") && !f.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')));
    files.sort();
    let mut out = Vec::new();
    for f in &files {
        read(f, &mut out)?;
    }
    if out.is_empty() {
        return Err(format!("{}: no corporate actions", folder.display()));
    }
    Ok(out)
}

fn read(file: &Path, out: &mut Vec<Action>) -> Res<()> {
    let columns: Vec<&str> = TEXT.iter().chain(&NUMBER).copied().chain(["special", "record_date"]).collect();
    let t = Table::read(file, &columns)?;
    let kinds = t.text("type")?;
    let n = kinds.len();
    let text = |c: &str| if t.has(c) { t.text(c) } else { Ok(vec![None; n]) };
    let mut x: Vec<Vec<Text>> = TEXT.iter().map(|c| text(c)).collect::<Res<_>>()?;
    let num: Vec<Vec<Option<f64>>> = NUMBER.iter().map(|c| if t.has(c) { t.number(c) } else { Ok(vec![None; n]) }).collect::<Res<_>>()?;
    let special = if t.has("special") { t.flag("special")? } else { vec![None; n] };
    let record = text("record_date")?;
    for i in 0..n {
        let kind = Kind::parse(kinds[i].as_deref().ok_or_else(|| format!("{}: row {i} has no type", file.display()))?);
        let mut s = |k: usize| x[k][i].take();
        out.push(Action {
            kind, id: s(1), symbol: s(2), cusip: s(3), old_symbol: s(4), old_cusip: s(5), new_symbol: s(6), new_cusip: s(7), acquiree_symbol: s(8),
            acquiree_cusip: s(9), acquirer_symbol: s(10), acquirer_cusip: s(11), source_symbol: s(12), source_cusip: s(13), alternate_symbol: s(14),
            alternate_cusip: s(15), currency: s(16), special: special[i] == Some(true), ex: listed_day(&s(17)), effective: listed_day(&s(18)),
            process: listed_day(&s(19)), record: listed_day(&record[i]), rate: num[0][i], new_rate: num[1][i], old_rate: num[2][i],
            acquiree_rate: num[3][i], acquirer_rate: num[4][i], cash_rate: num[5][i], source_rate: num[6][i],
        });
    }
    Ok(())
}

/// X.WI, a paper traded before it is issued, is the company X.
pub fn issued(t: &str) -> Ticker {
    t.strip_suffix(".WI").unwrap_or(t).into()
}
