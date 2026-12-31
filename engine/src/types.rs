//! Events, orders, fills, settings.
use crate::account::{Refusal, Stop};
use crate::fees::Role;
use crate::house::AccountId;

/// Nanoseconds since 1970 UTC.
pub type Ts = i64;
/// Index into the day's names, which are sorted by symbol: comparing ids is comparing symbols.
pub type SymId = u32;
pub type OrderId = u64;

pub const MS: Ts = 1_000_000;
pub const SEC: Ts = 1_000 * MS;
/// Two prices closer than this are equal.
pub const EPS: f64 = 1e-9;

/// Best bid and ask of all exchanges. Sizes are in shares (the feed converts round lots).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quote {
    pub ts: Ts,
    pub sym: SymId,
    pub bid: f64,
    pub ask: f64,
    pub bid_size: u32,
    pub ask_size: u32,
}

impl Quote {
    /// A quote that can be traded on. Zero, crossed and locked prices and zero sizes are not valid.
    /// Locked quotes count as invalid because most are two exchanges seen at slightly different moments;
    /// this also avoids fills at a zero spread.
    pub fn valid(&self) -> bool {
        self.bid > 0.0 && self.ask > self.bid + EPS && self.bid_size > 0 && self.ask_size > 0
    }
    pub fn mid(&self) -> f64 {
        (self.bid + self.ask) / 2.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TradeClass {
    /// Seen by strategies, can fill resting orders, sets the last price.
    Regular,
    /// The same but for the last price: no stop goes by it, no closing price, and no bar has it as its high or low.
    OddLot,
    /// The closing auction of an exchange: a trade like others, and what orders for the close get.
    Closing,
    /// Reported late or out of sequence: carries an old time but was not visible then.
    Late,
    /// Not a trade at the market of that moment (average price, derivative, cash, official open/close, ...).
    Special,
}

impl TradeClass {
    /// A trade at the market of its moment, of any size.
    pub fn at_market(self) -> bool {
        match self {
            TradeClass::Regular | TradeClass::OddLot | TradeClass::Closing => true,
            TradeClass::Late | TradeClass::Special => false,
        }
    }

    /// Sets the last price, and with it stops, the high and the low.
    pub fn sets_last(self) -> bool {
        match self {
            TradeClass::Regular | TradeClass::Closing => true,
            TradeClass::OddLot | TradeClass::Late | TradeClass::Special => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Trade {
    pub ts: Ts,
    pub sym: SymId,
    pub price: f64,
    pub size: u32,
    /// Printed off exchange (trade reporting facility, exchange code `D`).
    pub off_exchange: bool,
    pub class: TradeClass,
}

/// A minute of trading, seen when it is over: `ts` is its last nanosecond, so that it comes before all that happens at the full minute,
/// an order's end too. For stocks and days without ticks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    pub ts: Ts,
    pub sym: SymId,
    pub open: f64,
    pub low: f64,
    pub high: f64,
    pub close: f64,
    /// Average price of the shares traded.
    pub vwap: f64,
    pub volume: f64,
}

pub const MINUTE: Ts = 60 * SEC;

impl Bar {
    pub fn began(&self) -> Ts {
        self.ts + 1 - MINUTE
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// A trading day begins, before its first trade. Nothing of the day before is in force any more.
    Day,
    /// Regular trading begins.
    Open,
    /// Regular trading ends.
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Bar(Bar),
    /// For all names.
    Phase { ts: Ts, phase: Phase },
    /// A share has become `ratio` shares (0.1: ten became one). 1: only the ticker is new. The broker has ended all orders.
    Split { ts: Ts, sym: SymId, ratio: f64 },
    /// Who held a share at the last close is paid `a_share`: a dividend, or what a part split off was worth. Orders stay.
    Dividend { ts: Ts, sym: SymId, a_share: f64 },
    /// The stock has ended and pays `a_share` for each share: a takeover, or nothing.
    Gone { ts: Ts, sym: SymId, a_share: f64 },
    Halt { ts: Ts, sym: SymId },
    Resume { ts: Ts, sym: SymId },
    /// From outside the run: the purchases of an account, or of all (`None`), stop for this reason, or it is over (`on` false). Sales go on.
    /// Who watches the prices says so with `NoPrices` (`feed::Quiet`), who asks the broker with `BrokerDiffers` (`House::differences`).
    Stop { ts: Ts, who: Option<AccountId>, why: Stop, on: bool },
    Quote(Quote),
    Trade(Trade),
}

impl Event {
    pub fn ts(&self) -> Ts {
        match self {
            Event::Halt { ts, .. } | Event::Resume { ts, .. } => *ts,
            Event::Stop { ts, .. } | Event::Phase { ts, .. } | Event::Split { ts, .. } | Event::Dividend { ts, .. } | Event::Gone { ts, .. } => *ts,
            Event::Bar(b) => b.ts,
            Event::Quote(q) => q.ts,
            Event::Trade(t) => t.ts,
        }
    }
    pub fn sym(&self) -> SymId {
        match self {
            Event::Halt { sym, .. } | Event::Resume { sym, .. } => *sym,
            Event::Phase { .. } | Event::Stop { .. } => 0,
            Event::Split { sym, .. } | Event::Dividend { sym, .. } | Event::Gone { sym, .. } => *sym,
            Event::Bar(b) => b.sym,
            Event::Quote(q) => q.sym,
            Event::Trade(t) => t.sym,
        }
    }
    /// Order of the stream: time, then stops and bars (the minute that has just ended), splits, dividends and ends of stocks, phases of the day, halts and
    /// resumes, quotes, trades, then symbol. So nobody who acts at the start of a day still counts in yesterday's shares.
    /// Events equal in all three keep their order in the file.
    pub fn key(&self) -> (Ts, u8, SymId) {
        let kind = match self {
            Event::Stop { .. } | Event::Bar(_) => 0,
            Event::Split { .. } | Event::Dividend { .. } | Event::Gone { .. } => 1,
            Event::Phase { .. } => 2,
            Event::Halt { .. } | Event::Resume { .. } => 3,
            Event::Quote(_) => 4,
            Event::Trade(_) => 5,
        };
        (self.ts(), kind, self.sym())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OrderKind {
    Market,
    /// Market at the close of regular trading: with `BarRule::market` the closing price of the day's bars, on ticks
    /// that of the first closing auction that traded at least as many shares, and when none comes within ten minutes the last regular print, odd lots apart. Taken from the beginning of the day (`Phase::Day`) on. A feed without phases has no close.
    AtClose,
    /// Rests at the limit until filled, cancelled or `ttl` after it reached the market.
    Limit { price: f64, ttl: Ts },
    /// Rests at the limit until a moment, which may be days away, and works only in its hours.
    Till { price: f64, until: Ts, hours: Hours },
    /// Becomes a market order once the stock trades at `price` or beyond it: above it for a purchase, below it for a sale.
    Stop { price: f64, until: Ts, hours: Hours },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hours {
    Regular,
    All,
}

impl OrderKind {
    pub fn limit(&self) -> Option<f64> {
        match *self {
            OrderKind::Market | OrderKind::AtClose | OrderKind::Stop { .. } => None,
            OrderKind::Limit { price, .. } | OrderKind::Till { price, .. } => Some(price),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NewOrder {
    pub sym: SymId,
    pub side: Side,
    pub qty: u32,
    pub kind: OrderKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fill {
    pub order: OrderId,
    pub sym: SymId,
    pub side: Side,
    pub qty: u32,
    pub price: f64,
    /// Market time of the fill.
    pub ts: Ts,
    /// The last valid quote at the fill, for results at 0 and 2x costs. `None` only for a print that filled
    /// a resting order before any valid quote.
    pub quote: Option<Quote>,
    /// Whether the order met one that was waiting, or waited itself: brokers charge for the first.
    pub role: Role,
}

/// Why an order ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Done {
    Filled,
    /// `RestUnfilled`: part or nothing filled at the quote in force, the rest cancelled.
    SizeExhausted,
    /// Market order under `RestUnfilled` met no quote it could trade on.
    NoQuote,
    InvalidQuote,
    StaleQuote,
    Halted,
    /// `follow` (market) or `ttl` (limit) ran out.
    Expired,
    Cancelled,
    /// By the broker, because of a split, a new ticker or the end of the stock.
    Removed,
    /// An exit (`Ctx::exit`) whose shares are gone: another exit took them, or its order ended without a fill.
    NothingLeft,
    /// Sent before the name's `t_active`, or with zero quantity. Never reached the market.
    Rejected,
    /// Our own account refused it (`account`). Never reached the market.
    Refused(Refusal),
    /// Still open when the run ended.
    EndOfRun,
}

/// What happens to the part of a market order that the quote in force does not show.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MarketRule {
    RestUnfilled,
    /// Fills at the following valid quotes until done or `limit` after the order reached the market.
    RestFollows { limit: Ts },
}

/// Which prints fill a resting limit order. The queue position is unknown, so these stay separate answers.
/// "Through" is below the limit of a buy, above the limit of a sell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitRule {
    /// Exchange print of 100 shares or more, through the limit.
    Strict,
    /// Any exchange print through the limit.
    Middle,
    /// Any print, off-exchange too, at the limit or through it.
    Generous,
    /// As `Middle`, and a valid quote whose far side reaches the limit fills too: who offers at our limit or
    /// beyond would have traded with us. Up to the size shown, at the limit price.
    MiddleOrQuote,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FillRules {
    pub market: MarketRule,
    pub limit: LimitRule,
    /// A quote older than this fills nothing. `None`: a quote stays in force until the next one.
    pub stale_after: Option<Ts>,
}

/// How minute bars fill resting orders: of the dollars that traded in the bar beyond the limit, taken as spread evenly from its low to
/// its high, this share is ours. It stands for the queue, which bars do not show. An order meets only bars that began after it
/// had arrived. Paid is the limit; only when the first minute of regular trading lies wholly beyond the limit, its price nearest to the limit.
/// A market order gets the opening price of the next minute that trades, worse by half the spread, and no more shares than its share of the
/// bar's; the rest goes on to the next minute, until the close.
/// A stop is met in every minute that reaches its price, the one that began when it arrived included, and before a limit of the same position: which came first
/// is not seen. Paid is its price, or the opening beyond it, worse by half the spread. Only a limit that the minute already opens beyond comes before it.
/// With `MiddleOrQuote` an order that waited for the open also takes a quote of that minute beyond its limit, at the quote's price.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarRule {
    pub buy: BarShare,
    pub sell: BarShare,
    /// Half the spread as a part of the price. `None`: market orders and stops need ticks.
    pub market: Option<f64>,
    /// What an order that waited overnight gets at the opening is charged as waiting, not as taking. The auction's own fee lies between the two.
    pub opening_waits: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarShare {
    pub share: f64,
    /// Only a minute that traded wholly beyond the limit counts: the stricter proof.
    pub whole: bool,
    /// An opening beyond the limit pays the limit too, never better: the cautious assumption, since what an opening pays a small order is not known.
    pub limit_only: bool,
}

impl BarRule {
    /// The same for both sides, a minute counts with the part of it that lies beyond the limit.
    pub fn both(share: f64) -> BarRule {
        let s = BarShare { share, whole: false, limit_only: false };
        BarRule { buy: s, sell: s, market: None, opening_waits: false }
    }
}

/// All constant within a run, so a run is repeatable. The compute time really used is measured and reported
/// apart from the results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Delays {
    /// Event time at the source -> strategy sees it.
    pub feed: Ts,
    /// Strategy sees it -> order leaves.
    pub decide: Ts,
    /// Order (or cancel) leaves -> reaches the market.
    pub order: Ts,
    /// Fill or end of an order at the market -> strategy knows.
    pub report: Ts,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Name {
    pub symbol: String,
    /// First moment the name was known as a candidate. Earlier events reach the strategy (they were public),
    /// earlier orders are rejected.
    pub t_active: Ts,
}
