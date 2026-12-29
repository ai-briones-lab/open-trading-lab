//! Made-up prices in the shape of Alpaca's answers, to try everything without a key: random walks without any pattern, so no strategy earns
//! anything on them before costs. Three have the tickers of the examples and nothing else in
//! common with these funds, the fourth is a company that does not exist.
use crate::alpaca::{GetError, Host, Source};
use crate::download::Utc;
use serde_json::{json, Value};
use tl_engine::calendar::{Day, CLOSE, OPEN};

/// Ticker, first price, moves of a year.
const PAPERS: [(&str, f64, f64); 4] = [("SPY", 200.0, 0.17), ("QQQ", 110.0, 0.22), ("IWM", 112.0, 0.23), (COMPANY, 40.0, 0.35)];
const COMPANY: &str = "MADEUP";
/// Monday 4 January 2016.
const FIRST: Day = Day(16_804);
const MINUTES: usize = (CLOSE - OPEN) as usize;

/// Weekdays: the made-up market knows no holidays.
fn trades(d: Day) -> bool {
    (d.0 + 3).rem_euclid(7) < 5
}

/// SplitMix64.
struct Dice(u64);

impl Dice {
    fn share(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }
    /// Of the normal distribution.
    fn bell(&mut self) -> f64 {
        (-2.0 * (1.0 - self.share()).ln()).sqrt() * (std::f64::consts::TAU * self.share()).cos()
    }
}

struct Made {
    time: Utc,
    price: [f64; 4],
    volume: f64,
}

impl Made {
    fn text(&self) -> Value {
        let [o, h, l, c] = self.price;
        json!({"t": self.time.text(), "o": o, "h": h, "l": l, "c": c, "v": self.volume, "n": (self.volume / 100.0) as i64, "vw": ((h + l + c) / 3.0 * 1e4).round() / 1e4})
    }
}

/// The walk from the first day to the last instant asked for; `each` gets the minutes of every day.
fn walk(ticker: &str, to: Utc, mut each: impl FnMut(Day, Vec<Made>)) {
    let Some((_, first, year)) = PAPERS.iter().find(|f| f.0 == ticker) else { return };
    let mut dice = Dice(ticker.bytes().fold(25, |a, b| a * 131 + b as u64));
    let (mut price, mut calm) = (*first, 0.0_f64);
    let cents = |x: f64| (x * 100.0).round() / 100.0;
    for d in (FIRST.0..=to.new_york().0).map(Day).filter(|d| trades(*d)) {
        // some weeks are calm and some are not
        calm = 0.95 * calm + 0.15 * dice.bell();
        let step = year / (252.0 * 1.2 * MINUTES as f64).sqrt() * calm.exp();
        price *= (step * (0.2 * MINUTES as f64).sqrt() * dice.bell()).exp();
        let mut day = Vec::with_capacity(MINUTES);
        for m in 0..MINUTES {
            let open = price;
            price *= (step * dice.bell()).exp();
            let (high, low) = (open.max(price) * (1.0 + 0.3 * step * dice.share()), open.min(price) * (1.0 - 0.3 * step * dice.share()));
            // most is traded after the open and before the close
            let busy = 0.6 + 2.0 * (m as f64 / MINUTES as f64 - 0.5).abs().powi(2) * 4.0;
            let volume = (100_000.0 * busy * (0.4 * dice.bell()).exp()).round();
            day.push(Made { time: Utc(d.at(OPEN + m as i64)), price: [open, high, low, price].map(cents), volume });
        }
        each(d, day);
    }
}

fn whole(d: Day, m: &[Made]) -> Made {
    let of = |k: usize, f: fn(f64, f64) -> f64| m.iter().map(|x| x.price[k]).fold(m[0].price[k], f);
    Made { time: Utc::midnight(d), price: [m[0].price[0], of(1, f64::max), of(2, f64::min), m[m.len() - 1].price[3]], volume: m.iter().map(|x| x.volume).sum() }
}

/// Answers as Alpaca would.
pub struct Demo;

impl Source for Demo {
    fn get(&self, _: Host, path: &str, q: &[(&str, &str)]) -> Result<String, GetError> {
        let of = |k: &str| q.iter().find(|x| x.0 == k).map(|x| x.1).unwrap_or("");
        let failed = GetError::Failed;
        let body = match path {
            "/v2/assets" => {
                let name = |t: &str| if t == COMPANY { "Made-up Company Inc. Common Stock".to_string() } else { format!("Made-up prices, not those of {t}") };
                json!(PAPERS.map(|p| json!({"symbol": p.0, "exchange": "NASDAQ", "status": "active", "name": name(p.0)})))
            }
            "/v2/calendar" => {
                let (from, to) = (Day::parse(of("start")).map_err(failed)?, Day::parse(of("end")).map_err(failed)?);
                let day = |d: Day| json!({"date": d.to_string(), "open": "09:30", "close": "16:00"});
                json!((from.0.max(FIRST.0)..=to.0).map(Day).filter(|d| trades(*d)).map(day).collect::<Vec<_>>())
            }
            // a dividend a year, and a split of a ticker that never trades: with one of each the files have all their columns
            "/v1/corporate-actions" => {
                let (year, _, _) = Day::parse(of("end")).map_err(failed)?.ymd();
                let day = (1..=7).map(|d| Day::civil(year, 6, d)).find(|d| trades(*d)).unwrap_or(FIRST).to_string();
                let paid = |f: &(&str, f64, f64)| json!({"id": format!("{}{year}", f.0), "symbol": f.0, "rate": 1.0, "special": false, "ex_date": day, "record_date": day, "payable_date": day, "process_date": day});
                let split = json!({"id": format!("NONE{year}"), "symbol": "NONE", "old_rate": 1, "new_rate": 2, "ex_date": day, "process_date": day});
                json!({"corporate_actions": {"forward_splits": [split], "cash_dividends": PAPERS.iter().map(paid).collect::<Vec<_>>()}, "next_page_token": null})
            }
            "/v2/stocks/bars" => {
                let (from, to) = (Utc::parse(of("start")).map_err(failed)?, Utc::parse(of("end")).map_err(failed)?);
                let daily = of("timeframe") == "1Day";
                // a year and a ticker a page
                let tickers: Vec<&str> = of("symbols").split(',').filter(|t| PAPERS.iter().any(|f| f.0 == *t)).collect();
                let years = from.date().ymd().0..=to.date().ymd().0;
                let pages: Vec<(&str, i32)> = tickers.iter().flat_map(|t| years.clone().map(move |y| (*t, y))).collect();
                let at: usize = of("page_token").parse().unwrap_or(0);
                let mut bars = serde_json::Map::new();
                if let Some(&(t, year)) = pages.get(at) {
                    let mut out: Vec<Value> = Vec::new();
                    walk(t, to, |d, m| {
                        if d.ymd().0 == year {
                            let m = if daily { vec![whole(d, &m)] } else { m };
                            out.extend(m.iter().filter(|b| b.time >= from && b.time <= to).map(Made::text));
                        }
                    });
                    bars.insert(t.into(), Value::Array(out));
                }
                json!({"bars": bars, "next_page_token": (at + 1 < pages.len()).then(|| (at + 1).to_string())})
            }
            _ => return Err(failed(format!("{path}: not made up"))),
        };
        Ok(body.to_string())
    }
}
