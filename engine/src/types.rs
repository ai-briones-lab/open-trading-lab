//! Events, orders, fills, settings.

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
    /// Seen by strategies, can fill resting orders.
    Regular,
    /// Reported late or out of sequence: carries an old time but was not visible then.
    Late,
    /// Not a trade at the market of that moment (average price, derivative, cash, official open/close, ...).
    Special,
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Halt { ts: Ts, sym: SymId },
    Resume { ts: Ts, sym: SymId },
    Quote(Quote),
    Trade(Trade),
}

impl Event {
    pub fn ts(&self) -> Ts {
        match self {
            Event::Halt { ts, .. } | Event::Resume { ts, .. } => *ts,
            Event::Quote(q) => q.ts,
            Event::Trade(t) => t.ts,
        }
    }
    pub fn sym(&self) -> SymId {
        match self {
            Event::Halt { sym, .. } | Event::Resume { sym, .. } => *sym,
            Event::Quote(q) => q.sym,
            Event::Trade(t) => t.sym,
        }
    }
    /// Order of the stream: time, then halts and resumes before quotes before trades, then symbol.
    /// Events equal in all three keep their order in the file.
    pub fn key(&self) -> (Ts, u8, SymId) {
        let kind = match self {
            Event::Halt { .. } | Event::Resume { .. } => 0,
            Event::Quote(_) => 1,
            Event::Trade(_) => 2,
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
    /// Rests at the limit until filled, cancelled or `ttl` after it reached the market.
    Limit { price: f64, ttl: Ts },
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
    /// Sent before the name's `t_active`, or with zero quantity. Never reached the market.
    Rejected,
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
