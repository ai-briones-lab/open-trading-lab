//! Alpaca: the account (paper or real), and the prices.
//!
//! A question is asked up to three times. An order is sent once: when no clear answer comes back it is looked for by our own name for it, and if that says
//! nothing either, its fate is [`Sent::Unknown`]. Errors never hold the keys.
use crate::bars::{Change, Market, Minutes, Source, Traded};
use crate::fact::{End, NewOrder, Said};
use crate::gateway::{Account, Execution, Gateway, Looked, MarketHours, Offer, Sent};
use crate::names::{plain, OrderId, Ticker};
use crate::times::{moment, text};
use crate::Res;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;
use tl_engine::calendar::{Day, Session, CLOSE, OPEN};
use tl_engine::types::{Ts, SEC};
use tl_engine::units::{Price, Shares, Usd};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    /// Orders with made-up money.
    Paper,
    /// Orders with real money.
    Real,
    Prices,
}

impl Host {
    fn url(self) -> &'static str {
        match self {
            Host::Paper => "https://paper-api.alpaca.markets",
            Host::Real => "https://api.alpaca.markets",
            Host::Prices => "https://data.alpaca.markets",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Get { path: String, query: Vec<(&'static str, String)> },
    Post { path: String, json: String },
    Delete { path: String },
}

impl Request {
    fn path(&self) -> &str {
        match self {
            Request::Get { path, .. } | Request::Post { path, .. } | Request::Delete { path } => path,
        }
    }
}

/// The way to a server and back: status and text, or why there was no answer.
pub trait Web {
    fn once(&self, host: Host, r: &Request) -> Result<(u16, String), String>;
    fn pause(&self, d: Duration);
}

pub struct Https {
    agent: ureq::Agent,
    key: String,
    secret: String,
}

impl Https {
    /// The keys come from the environment, else from a file of KEY=VALUE lines.
    pub fn new(keys: Option<&Path>) -> Res<Https> {
        let file = keys.map_or(Ok(String::new()), |f| std::fs::read_to_string(f).map_err(|x| format!("{}: {x}", f.display())))?;
        let named = |name: &str| {
            let line = |l: &str| l.trim().trim_start_matches("export ").split_once('=').filter(|(k, _)| k.trim() == name).map(|(_, v)| v.trim().trim_matches(['"', '\'']).to_string());
            std::env::var(name).ok().or_else(|| file.lines().find_map(line)).filter(|v| !v.is_empty()).ok_or_else(|| format!("{name} is not set"))
        };
        let agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(15))).http_status_as_error(false).build().into();
        Ok(Https { agent, key: named("APCA_API_KEY_ID")?, secret: named("APCA_API_SECRET_KEY")? })
    }
}

impl Web for Https {
    fn once(&self, host: Host, r: &Request) -> Result<(u16, String), String> {
        const KEY: &str = "APCA-API-KEY-ID";
        const SECRET: &str = "APCA-API-SECRET-KEY";
        let url = format!("{}{}", host.url(), r.path());
        let answer = match r {
            Request::Get { query, .. } => {
                let query = query.iter().map(|(k, v)| (*k, v.as_str()));
                self.agent.get(url).header(KEY, &self.key).header(SECRET, &self.secret).query_pairs(query).call()
            }
            Request::Post { json, .. } => self.agent.post(url).header(KEY, &self.key).header(SECRET, &self.secret).header("Content-Type", "application/json").send(json),
            Request::Delete { .. } => self.agent.delete(url).header(KEY, &self.key).header(SECRET, &self.secret).call(),
        };
        let mut answer = answer.map_err(|x| x.to_string())?;
        let text = answer.body_mut().with_config().limit(64 << 20).read_to_string().map_err(|x| x.to_string())?;
        Ok((answer.status().as_u16(), text))
    }
    fn pause(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

pub struct Alpaca<W> {
    web: W,
    /// `Host::Paper` or `Host::Real`.
    orders: Host,
}

/// An answer that is not what was asked for.
enum Bad {
    NotFound,
    /// Refused for certain (a status of 400 to 499 but for 408 and 429).
    Refused(String),
    NoAnswer(String),
}

impl Bad {
    fn text(self) -> String {
        match self {
            Bad::NotFound => "not found".into(),
            Bad::Refused(x) | Bad::NoAnswer(x) => x,
        }
    }
}

impl<W: Web> Alpaca<W> {
    pub fn new(web: W, real_money: bool) -> Alpaca<W> {
        Alpaca { web, orders: if real_money { Host::Real } else { Host::Paper } }
    }

    fn once(&self, host: Host, r: &Request) -> Result<String, Bad> {
        let path = r.path();
        let (status, text) = self.web.once(host, r).map_err(|x| Bad::NoAnswer(format!("{path}: {x}")))?;
        let what = || format!("{path}: {status}: {}", text.chars().take(300).collect::<String>());
        match status {
            200..=299 => Ok(text),
            404 => Err(Bad::NotFound),
            408 | 429 => Err(Bad::NoAnswer(what())),
            400..=499 => Err(Bad::Refused(what())),
            _ => Err(Bad::NoAnswer(what())),
        }
    }

    fn get<T: DeserializeOwned>(&self, host: Host, path: &str, query: Vec<(&'static str, String)>) -> Result<T, Bad> {
        let r = Request::Get { path: path.into(), query };
        let mut tries = 0;
        loop {
            tries += 1;
            match self.once(host, &r) {
                Ok(text) => return serde_json::from_str(&text).map_err(|e| Bad::NoAnswer(format!("{path}: {e}"))),
                Err(Bad::NoAnswer(_)) if tries < 3 => self.web.pause(Duration::from_secs(tries)),
                Err(e) => return Err(e),
            }
        }
    }

    fn order(&self, id: &OrderId) -> Result<Looked, Bad> {
        let o: OrderSaid = self.get(self.orders, "/v2/orders:by_client_order_id", vec![("client_order_id", id.0.clone())])?;
        o.looked().map_err(Bad::NoAnswer)
    }
}

/// Alpaca writes most numbers as text.
#[derive(Deserialize)]
#[serde(untagged)]
enum Number {
    Text(String),
    Plain(f64),
}

impl Number {
    fn read(&self) -> Res<f64> {
        let x = match self {
            Number::Text(s) => s.parse().map_err(|_| format!("not a number: {s:?}"))?,
            Number::Plain(x) => *x,
        };
        if f64::is_finite(x) { Ok(x) } else { Err(format!("not a number: {x}")) }
    }
    fn price(&self) -> Res<Price> {
        let x = self.read()?;
        Price::new(x).ok_or_else(|| format!("not a price: {x}"))
    }
    /// Our orders are for whole shares, so are their fills.
    fn shares(&self) -> Res<Shares> {
        let x = self.read()?;
        if x >= 0.0 && x.fract() == 0.0 && x < 1e12 { Ok(Shares::new(x as u64)) } else { Err(format!("not a number of whole shares: {x}")) }
    }
}

#[derive(Deserialize)]
struct OrderSaid {
    id: String,
    status: String,
    filled_qty: Number,
}

impl OrderSaid {
    fn looked(self) -> Res<Looked> {
        let end = match self.status.as_str() {
            "new" | "accepted" | "pending_new" | "partially_filled" | "pending_cancel" | "pending_replace" | "accepted_for_bidding" | "held" | "calculated" | "done_for_day"
            | "stopped" | "suspended" => None,
            "filled" => Some(End::Filled),
            // we never replace an order: who did it by hand has ended ours
            "canceled" | "replaced" => Some(End::Cancelled),
            "expired" => Some(End::Expired),
            "rejected" => Some(End::Rejected),
            s => return Err(format!("order {}: unknown status {s:?}", self.id)),
        };
        Ok(Looked { filled: self.filled_qty.shares()?, broker: self.id, end })
    }
}

#[derive(Deserialize)]
struct ClockSaid {
    is_open: bool,
    next_open: String,
    next_close: String,
}

#[derive(Deserialize)]
struct AccountSaid {
    account_number: String,
    status: String,
    equity: Number,
    cash: Number,
    #[serde(default)]
    trading_blocked: bool,
    #[serde(default)]
    account_blocked: bool,
    #[serde(default)]
    trade_suspended_by_user: bool,
}

#[derive(Deserialize)]
struct PositionSaid {
    symbol: String,
    qty: Number,
    side: String,
}

#[derive(Deserialize)]
struct FillSaid {
    id: String,
    order_id: String,
    qty: Number,
    price: Number,
    transaction_time: String,
}

const PAGE: usize = 100;

impl<W: Web> Gateway for Alpaca<W> {
    fn hours(&self) -> Res<MarketHours> {
        let c: ClockSaid = self.get(self.orders, "/v2/clock", vec![]).map_err(Bad::text)?;
        Ok(MarketHours { open: c.is_open, opens: moment(&c.next_open)?, closes: moment(&c.next_close)? })
    }

    fn account(&self) -> Res<Account> {
        let a: AccountSaid = self.get(self.orders, "/v2/account", vec![]).map_err(Bad::text)?;
        let said = Said { worth: Usd::new(a.equity.read()?), cash: Usd::new(a.cash.read()?) };
        let may_trade = a.status == "ACTIVE" && !a.trading_blocked && !a.account_blocked && !a.trade_suspended_by_user;
        Ok(Account { number: a.account_number, said, may_trade })
    }

    fn positions(&self) -> Res<BTreeMap<Ticker, f64>> {
        let all: Vec<PositionSaid> = self.get(self.orders, "/v2/positions", vec![]).map_err(Bad::text)?;
        let read = |p: PositionSaid| {
            let n = p.qty.read()?.abs();
            match p.side.as_str() {
                "long" => Ok((Ticker(p.symbol), n)),
                "short" => Ok((Ticker(p.symbol), -n)),
                s => Err(format!("position in {}: unknown side {s:?}", p.symbol)),
            }
        };
        all.into_iter().map(read).collect()
    }

    fn send(&self, o: &NewOrder) -> Sent {
        let json = serde_json::json!({"symbol": o.ticker.0, "qty": o.shares.count().to_string(), "side": plain::word(o.side), "type": "market", "time_in_force": "day",
            "client_order_id": o.id.0});
        let sent = self.once(self.orders, &Request::Post { path: "/v2/orders".into(), json: json.to_string() });
        let why = match sent {
            Ok(text) => match serde_json::from_str::<OrderSaid>(&text) {
                Ok(o) => return Sent::There(o.id),
                Err(e) => format!("/v2/orders: {e}"),
            },
            Err(Bad::Refused(why)) => return Sent::Refused(why),
            Err(e) => e.text(),
        };
        match self.order(&o.id) {
            Ok(l) => Sent::There(l.broker),
            // "not found" is no proof yet: the order can still be on its way
            Err(_) => Sent::Unknown(why),
        }
    }

    fn look(&self, id: &OrderId) -> Res<Option<Looked>> {
        match self.order(id) {
            Ok(l) => Ok(Some(l)),
            Err(Bad::NotFound) => Ok(None),
            Err(e) => Err(e.text()),
        }
    }

    fn cancel(&self, broker: &str) -> Res<()> {
        match self.once(self.orders, &Request::Delete { path: format!("/v2/orders/{broker}") }) {
            // 404 and 422: it has ended meanwhile
            Ok(_) | Err(Bad::NotFound) => Ok(()),
            Err(Bad::Refused(why)) if why.contains(": 422: ") => Ok(()),
            Err(e) => Err(e.text()),
        }
    }

    fn fills(&self, since: Ts) -> Res<Vec<Execution>> {
        let mut out = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let mut query = vec![("direction", "asc".into()), ("page_size", PAGE.to_string()), ("after", text(since))];
            query.extend(after.map(|a| ("page_token", a)));
            let page: Vec<FillSaid> = self.get(self.orders, "/v2/account/activities/FILL", query).map_err(Bad::text)?;
            let (full, last) = (page.len() == PAGE, page.last().map(|f| f.id.clone()));
            for f in page {
                // somebody else's fill may be a fraction of a share
                let Ok(shares) = f.qty.shares() else { continue };
                out.push(Execution { exec: f.id, order: f.order_id, shares, price: f.price.price()?, traded: moment(&f.transaction_time)? });
            }
            if !full {
                return Ok(out);
            }
            after = last;
        }
    }

    fn offer(&self, t: &Ticker) -> Res<Offer> {
        #[derive(Deserialize, Default)]
        struct Quote {
            bp: Option<f64>,
            ap: Option<f64>,
        }
        #[derive(Deserialize)]
        struct Trade {
            p: Option<f64>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Now {
            latest_quote: Option<Quote>,
            latest_trade: Option<Trade>,
        }
        let mut all: BTreeMap<String, Option<Now>> =
            self.get(Host::Prices, "/v2/stocks/snapshots", vec![("symbols", t.0.clone()), ("feed", "iex".into())]).map_err(Bad::text)?;
        let now = all.remove(&t.0).flatten().ok_or_else(|| format!("no quote of {t}"))?;
        let q = now.latest_quote.unwrap_or_default();
        Ok(Offer { bid: q.bp.and_then(Price::new), ask: q.ap.and_then(Price::new), last: now.latest_trade.and_then(|x| Price::new(x.p?)) })
    }
}

#[derive(Deserialize)]
struct BarSaid {
    t: String,
    o: f64,
    h: f64,
    l: f64,
    c: f64,
    v: f64,
    vw: Option<f64>,
}

impl<W: Web> Market for Alpaca<W> {
    fn sessions(&self, from: Day, to: Day) -> Res<Vec<Session>> {
        #[derive(Deserialize)]
        struct Said {
            date: String,
            open: String,
            close: String,
        }
        let all: Vec<Said> = self.get(self.orders, "/v2/calendar", vec![("start", from.to_string()), ("end", to.to_string())]).map_err(Bad::text)?;
        let minute = |s: &str| s.split_once(':').and_then(|(h, m)| Some(h.parse::<i64>().ok()? * 60 + m.parse::<i64>().ok()?)).ok_or_else(|| format!("not a time of day: {s:?}"));
        let read = |s: &Said| {
            let (open, close) = (minute(&s.open)?, minute(&s.close)?);
            // the strategies know no other opening
            if open == OPEN && (OPEN + 1..=CLOSE).contains(&close) { Ok(Session { day: Day::parse(&s.date)?, close }) } else { Err(format!("{}: a session from {} to {}", s.date, s.open, s.close)) }
        };
        all.iter().map(read).collect()
    }

    fn minutes(&self, ticker: &str, from: Ts, to: Ts, source: Source) -> Res<Minutes> {
        #[derive(Deserialize)]
        struct Page {
            bars: Option<Vec<BarSaid>>,
            next_page_token: Option<String>,
        }
        let mut out = Minutes::new();
        let mut token: Option<String> = None;
        while from < to {
            let feed = match source {
                Source::AllExchanges => "sip",
                Source::Iex => "iex",
            };
            let mut query = vec![("timeframe", "1Min".into()), ("start", text(from)), ("end", text(to - SEC)), ("adjustment", "raw".into()), ("feed", feed.into()), ("limit", "10000".into())];
            query.extend(token.take().map(|t| ("page_token", t)));
            let page: Page = self.get(Host::Prices, &format!("/v2/stocks/{ticker}/bars"), query).map_err(Bad::text)?;
            for b in page.bars.unwrap_or_default() {
                out.insert(moment(&b.t)?, Traded { open: b.o, high: b.h, low: b.l, close: b.c, volume: b.v, vwap: b.vw.unwrap_or(0.0) });
            }
            token = page.next_page_token;
            if token.is_none() {
                break;
            }
        }
        Ok(out)
    }

    fn changes(&self, ticker: &str, from: Day, to: Day) -> Res<Vec<(Day, Change)>> {
        #[derive(Deserialize)]
        struct Dividend {
            ex_date: String,
            rate: f64,
        }
        #[derive(Deserialize)]
        struct Split {
            ex_date: String,
            new_rate: f64,
            old_rate: f64,
        }
        #[derive(Deserialize, Default)]
        struct Actions {
            #[serde(default)]
            cash_dividends: Vec<Dividend>,
            #[serde(default)]
            forward_splits: Vec<Split>,
            #[serde(default)]
            reverse_splits: Vec<Split>,
        }
        #[derive(Deserialize)]
        struct Page {
            corporate_actions: Option<Actions>,
            next_page_token: Option<String>,
        }
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut query = vec![("symbols", ticker.into()), ("start", from.to_string()), ("end", to.to_string()), ("types", "cash_dividend,forward_split,reverse_split".into())];
            query.extend(token.take().map(|t| ("page_token", t)));
            let page: Page = self.get(Host::Prices, "/v1/corporate-actions", query).map_err(Bad::text)?;
            let a = page.corporate_actions.unwrap_or_default();
            for d in a.cash_dividends {
                out.push((Day::parse(&d.ex_date)?, Change::Dividend(d.rate)));
            }
            for s in a.forward_splits.into_iter().chain(a.reverse_splits) {
                let ratio = s.new_rate / s.old_rate;
                if !(ratio.is_finite() && ratio > 0.0) {
                    return Err(format!("{ticker}: a split of {} for {}", s.new_rate, s.old_rate));
                }
                out.push((Day::parse(&s.ex_date)?, Change::Split(ratio)));
            }
            token = page.next_page_token;
            if token.is_none() {
                return Ok(out);
            }
        }
    }
}
