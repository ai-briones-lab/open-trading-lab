//! Runs held days from files, in parallel by day, and writes fills, orders and a summary. The output depends only on
//! the input: days are run independently and written in date order, so any thread count gives the same bytes.
use crate::builtin::Pulse;
use crate::engine::{run_day, DayResult, Lane};
use crate::feed::Feed;
use crate::replay::{day_window, DayFeed, DayIssues, Halts, Res};
use crate::types::*;
use arrow_array::{ArrayRef, Float64Array, Int64Array, RecordBatch, StringArray, UInt32Array, UInt64Array};
use arrow_schema::{DataType, Field, Schema};
use parquet::arrow::ArrowWriter;
use parquet::basic::{Compression, ZstdLevel};
use parquet::file::properties::WriterProperties;
use rayon::prelude::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

pub type Day = (String, Vec<Name>);

/// Lanes for the built-in strategy: the delay settings of step 1 (feed / decide / order / report, ms), each with
/// another fill rule so that every rule is exercised.
pub fn pulse_lanes() -> Vec<Lane> {
    let d = |f: i64, de: i64, o: i64, r: i64| Delays { feed: f * MS, decide: de * MS, order: o * MS, report: r * MS };
    let pulse = || Box::new(Pulse::new(10 * 60 * SEC, 5 * SEC, 100, 60 * SEC));
    vec![
        Lane {
            name: "measured_follow_middle".into(),
            delays: d(60, 1, 69, 60),
            rules: FillRules { market: MarketRule::RestFollows { limit: 2 * SEC }, limit: LimitRule::Middle, stale_after: Some(2 * SEC) },
            strategy: pulse(),
        },
        Lane {
            name: "ms250_cancel_strict".into(),
            delays: d(60, 1, 189, 60),
            rules: FillRules { market: MarketRule::RestUnfilled, limit: LimitRule::Strict, stale_after: None },
            strategy: pulse(),
        },
        Lane {
            name: "s1_follow_generous".into(),
            delays: d(60, 1, 939, 60),
            rules: FillRules { market: MarketRule::RestFollows { limit: 5 * SEC }, limit: LimitRule::Generous, stale_after: Some(5 * SEC) },
            strategy: pulse(),
        },
        Lane {
            name: "study_cancel_middle".into(),
            delays: d(0, 0, 1000, 0),
            rules: FillRules { market: MarketRule::RestUnfilled, limit: LimitRule::Middle, stale_after: None },
            strategy: pulse(),
        },
    ]
}

pub struct DayOut {
    pub date: String,
    pub names: Vec<Name>,
    pub result: DayResult,
    pub issues: DayIssues,
}

/// Stops a feed at `cut`: what a day looks like when it ends there.
struct Cut<'a> {
    feed: &'a mut dyn Feed,
    cut: Ts,
}

impl Feed for Cut<'_> {
    fn next(&mut self) -> Option<Event> {
        self.feed.next().filter(|e| e.ts() < self.cut)
    }
}

/// One day from files, 04:00 to 20:00 New York. With `cut`, the feed ends at that time (the run does not).
pub fn run_file_day(data: &Path, halts: &Halts, day: &Day, lanes: Vec<Lane>, cut: Option<Ts>) -> Res<DayOut> {
    let (date, names) = day;
    let (start, end) = day_window(date)?;
    let mut feed = DayFeed::open(data, date, names, Some(halts), start, end)?;
    let result = match cut {
        None => run_day(&mut feed, names, lanes, start, end),
        Some(cut) => run_day(&mut Cut { feed: &mut feed, cut }, names, lanes, start, end),
    };
    Ok(DayOut { date: date.clone(), names: names.clone(), result, issues: feed.issues() })
}

/// All `days`, in parallel on `threads` threads; results in the order of `days`.
pub fn run_batch(data: &Path, halts: &Halts, days: &[Day], threads: usize, lanes: fn() -> Vec<Lane>) -> Res<Vec<DayOut>> {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().map_err(|e| e.to_string())?;
    pool.install(|| days.par_iter().map(|d| run_file_day(data, halts, d, lanes(), None)).collect())
}

pub fn events(r: &DayResult) -> u64 {
    r.counts.quotes + r.counts.trades
}

// ---- output

pub(crate) fn parquet_bytes(cols: Vec<(&str, ArrayRef)>) -> Vec<u8> {
    let schema = Arc::new(Schema::new(
        cols.iter().map(|(n, a)| Field::new(*n, a.data_type().clone(), a.null_count() > 0 || *a.data_type() == DataType::Null)).collect::<Vec<_>>(),
    ));
    let batch = RecordBatch::try_new(schema.clone(), cols.into_iter().map(|(_, a)| a).collect()).expect("columns agree");
    let props = WriterProperties::builder().set_compression(Compression::ZSTD(ZstdLevel::try_new(3).unwrap())).build();
    let mut buf = Vec::new();
    let mut w = ArrowWriter::try_new(&mut buf, schema, Some(props)).expect("writer");
    w.write(&batch).expect("write");
    w.close().expect("close");
    buf
}

fn s(v: Vec<String>) -> ArrayRef {
    Arc::new(StringArray::from(v))
}
fn i64a(v: Vec<i64>) -> ArrayRef {
    Arc::new(Int64Array::from(v))
}
fn u64a(v: Vec<u64>) -> ArrayRef {
    Arc::new(UInt64Array::from(v))
}
fn u32a(v: Vec<u32>) -> ArrayRef {
    Arc::new(UInt32Array::from(v))
}
fn f64a(v: Vec<f64>) -> ArrayRef {
    Arc::new(Float64Array::from(v))
}
fn of64(v: Vec<Option<f64>>) -> ArrayRef {
    Arc::new(Float64Array::from(v))
}
fn oi64(v: Vec<Option<i64>>) -> ArrayRef {
    Arc::new(Int64Array::from(v))
}
fn ou32(v: Vec<Option<u32>>) -> ArrayRef {
    Arc::new(UInt32Array::from(v))
}

/// Fills, one row each: day, lane, order, symbol, side, qty, price, ts (ns UTC) and the quote attached.
pub fn fills_parquet(outs: &[DayOut]) -> Vec<u8> {
    let (mut date, mut lane, mut order, mut sym, mut side, mut qty, mut price, mut ts) =
        (vec![], vec![], vec![], vec![], vec![], vec![], vec![], vec![]);
    let (mut qts, mut bid, mut ask, mut bsz, mut asz) = (vec![], vec![], vec![], vec![], vec![]);
    for d in outs {
        for l in &d.result.lanes {
            for f in &l.fills {
                date.push(d.date.clone());
                lane.push(l.name.clone());
                order.push(f.order);
                sym.push(d.names[f.sym as usize].symbol.clone());
                side.push(format!("{:?}", f.side));
                qty.push(f.qty);
                price.push(f.price);
                ts.push(f.ts);
                qts.push(f.quote.map(|q| q.ts));
                bid.push(f.quote.map(|q| q.bid));
                ask.push(f.quote.map(|q| q.ask));
                bsz.push(f.quote.map(|q| q.bid_size));
                asz.push(f.quote.map(|q| q.ask_size));
            }
        }
    }
    parquet_bytes(vec![
        ("date", s(date)),
        ("lane", s(lane)),
        ("order", u64a(order)),
        ("symbol", s(sym)),
        ("side", s(side)),
        ("qty", u32a(qty)),
        ("price", f64a(price)),
        ("ts", i64a(ts)),
        ("quote_ts", oi64(qts)),
        ("bid", of64(bid)),
        ("ask", of64(ask)),
        ("bid_size", ou32(bsz)),
        ("ask_size", ou32(asz)),
    ])
}

/// Orders, one row each, with how they ended.
pub fn orders_parquet(outs: &[DayOut]) -> Vec<u8> {
    let (mut date, mut lane, mut id, mut sym, mut side, mut kind, mut qty, mut limit, mut ttl) =
        (vec![], vec![], vec![], vec![], vec![], vec![], vec![], vec![], vec![]);
    let (mut decided, mut arrived, mut filled, mut done, mut ended) = (vec![], vec![], vec![], vec![], vec![]);
    for d in outs {
        for l in &d.result.lanes {
            for o in &l.orders {
                date.push(d.date.clone());
                lane.push(l.name.clone());
                id.push(o.id);
                sym.push(d.names.get(o.order.sym as usize).map_or(String::new(), |n| n.symbol.clone()));
                side.push(format!("{:?}", o.order.side));
                qty.push(o.order.qty);
                match o.order.kind {
                    k @ (OrderKind::Market | OrderKind::AtClose) => {
                        kind.push(if k == OrderKind::Market { "market" } else { "close" }.to_string());
                        limit.push(None);
                        ttl.push(None);
                    }
                    OrderKind::Limit { price, ttl: t } => {
                        kind.push("limit".to_string());
                        limit.push(Some(price));
                        ttl.push(Some(t));
                    }
                    k @ (OrderKind::Till { price, until, .. } | OrderKind::Stop { price, until, .. }) => {
                        kind.push(if matches!(k, OrderKind::Stop { .. }) { "stop" } else { "till" }.to_string());
                        limit.push(Some(price));
                        ttl.push(Some(until - o.arrived));
                    }
                }
                decided.push(o.decided);
                arrived.push(o.arrived);
                filled.push(o.filled);
                done.push(format!("{:?}", o.done));
                ended.push(o.ended);
            }
        }
    }
    parquet_bytes(vec![
        ("date", s(date)),
        ("lane", s(lane)),
        ("id", u64a(id)),
        ("symbol", s(sym)),
        ("side", s(side)),
        ("kind", s(kind)),
        ("qty", u32a(qty)),
        ("limit", of64(limit)),
        ("ttl", oi64(ttl)),
        ("decided", i64a(decided)),
        ("arrived", i64a(arrived)),
        ("filled", u32a(filled)),
        ("done", s(done)),
        ("ended", i64a(ended)),
    ])
}

/// Nearest-rank percentile of sorted values.
fn pct(v: &[i64], p: f64) -> i64 {
    if v.is_empty() {
        return 0;
    }
    v[(((p / 100.0) * v.len() as f64).ceil() as usize).clamp(1, v.len()) - 1]
}

/// Counts of the whole run, per lane: orders by end reason, share filled in full, age of the quote at market fills.
pub fn summary(outs: &[DayOut], lanes: &[Lane]) -> Value {
    let mut c = crate::engine::Counts::default();
    let mut feed = BTreeMap::<&str, Value>::new();
    let (mut missing, mut empty) = (vec![], vec![]);
    let (mut before, mut bad, mut halts, mut halted, mut halt_days) = (0, 0, 0, 0, 0);
    for d in outs {
        let k = &d.result.counts;
        c.quotes += k.quotes;
        c.invalid_quotes += k.invalid_quotes;
        c.trades += k.trades;
        c.late_trades += k.late_trades;
        c.special_trades += k.special_trades;
        missing.extend(d.issues.missing.iter().map(|m| format!("{}/{m}", d.date)));
        empty.extend(d.issues.empty.iter().map(|m| format!("{}/{m}", d.date)));
        before += d.issues.before_start;
        bad += d.issues.bad_prints;
        halts += d.issues.halts;
        halted += d.issues.halted_names;
        halt_days += (d.issues.halts > 0) as u64;
    }
    feed.insert("missing_files", json!(missing));
    feed.insert("empty_files", json!(empty));
    feed.insert("rows_before_04h", json!(before));
    feed.insert("prints_zero_price_or_size", json!(bad));
    feed.insert("halt_intervals", json!(halts));
    feed.insert("stock_days_with_halts", json!(halted));
    feed.insert("days_with_halts", json!(halt_days));

    let mut lanes_out = BTreeMap::<String, Value>::new();
    for (li, lane) in lanes.iter().enumerate() {
        let mut by_end = BTreeMap::<String, u64>::new();
        let (mut n, mut full, mut fills, mut reached) = (0u64, 0u64, 0u64, 0u64);
        let mut by_kind = BTreeMap::<&str, (u64, u64)>::new();
        let mut ages = Vec::new();
        for d in outs {
            let l = &d.result.lanes[li];
            reached += l.quote_reached_limit;
            fills += l.fills.len() as u64;
            for o in &l.orders {
                *by_end.entry(format!("{:?}", o.done)).or_default() += 1;
                let k = if matches!(o.order.kind, OrderKind::Market) { "market" } else { "limit" };
                let e = by_kind.entry(k).or_default();
                e.0 += 1;
                n += 1;
                if o.done != Done::Rejected && o.filled == o.order.qty {
                    full += 1;
                    e.1 += 1;
                }
            }
            for f in &l.fills {
                let o = &l.orders[f.order as usize - 1];
                if matches!(o.order.kind, OrderKind::Market) {
                    if let Some(q) = f.quote {
                        ages.push(f.ts - q.ts);
                    }
                }
            }
        }
        ages.sort_unstable();
        let ms = |x: i64| x as f64 / MS as f64;
        let share = |a: u64, b: u64| if b == 0 { 0.0 } else { (a as f64 / b as f64 * 1e4).round() / 1e4 };
        lanes_out.insert(
            lane.name.clone(),
            json!({
                "delays_ms": [ms(lane.delays.feed), ms(lane.delays.decide), ms(lane.delays.order), ms(lane.delays.report)],
                "rules": format!("{:?}", lane.rules),
                "orders": n,
                "orders_by_end": by_end,
                "filled_in_full_share": share(full, n),
                "filled_in_full_share_by_kind": by_kind.iter().map(|(k, (a, b))| (k.to_string(), json!(share(*b, *a)))).collect::<BTreeMap<_, _>>(),
                "fills": fills,
                "quote_reached_limit": reached,
                "market_fill_quote_age_ms": {
                    "n": ages.len(),
                    "p50": ms(pct(&ages, 50.0)), "p90": ms(pct(&ages, 90.0)), "p99": ms(pct(&ages, 99.0)),
                    "max": ms(ages.last().copied().unwrap_or(0)),
                    "share_over_1s": share(ages.iter().filter(|&&a| a > SEC).count() as u64, ages.len() as u64),
                },
            }),
        );
    }
    json!({
        "days": outs.len(),
        "stock_days": outs.iter().map(|d| d.names.len()).sum::<usize>(),
        "events": outs.iter().map(|d| events(&d.result)).sum::<u64>(),
        "counts": {
            "quotes": c.quotes, "invalid_quotes": c.invalid_quotes,
            "trades": c.trades, "late_trades": c.late_trades, "special_trades": c.special_trades,
        },
        "feed": feed,
        "lanes": lanes_out,
        "not_modelled": "the market's reaction to our own orders; depth beyond the best bid and ask",
    })
}

pub fn summary_text(outs: &[DayOut], lanes: &[Lane]) -> String {
    serde_json::to_string_pretty(&summary(outs, lanes)).unwrap() + "\n"
}

/// Per-second rows of `seconds`: symbol, date, second from 04:00, then the recorded columns.
pub fn seconds_parquet(keys: (Vec<String>, Vec<String>, Vec<u32>), s: crate::builtin::Seconds) -> Vec<u8> {
    parquet_bytes(vec![
        ("symbol", self::s(keys.0)),
        ("date", self::s(keys.1)),
        ("sec", u32a(keys.2)),
        ("bid", f64a(s.bid)),
        ("ask", f64a(s.ask)),
        ("bid_size", u32a(s.bid_size)),
        ("ask_size", u32a(s.ask_size)),
        ("bad", u32a(s.bad.into_iter().map(u32::from).collect())),
        ("vol", u64a(s.vol)),
        ("n", u32a(s.n)),
    ])
}
