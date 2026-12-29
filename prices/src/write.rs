//! The files of a history, with the names, columns and types that their readers know from the Python build.
use crate::build::{file, Built, Kept};
use crate::columns::{count_col, day_col, number_col, text_col, write, DAY_NS};
use crate::securities::{Listing, Proof};
use crate::{Res, Sid};
use arrow_array::builder::Int16Builder;
use arrow_array::types::{Int16Type, Int8Type};
use arrow_array::{ArrayRef, BooleanArray, Date32Array, DictionaryArray, Float32Array, Float64Array, Int8Array, RecordBatch, StringArray, TimestampNanosecondArray};
use arrow_schema::{DataType, Field, Schema, TimeUnit};
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::metadata::KeyValue;
use parquet::file::properties::WriterProperties;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use tl_engine::calendar::Day;

const GROUP: usize = 1 << 20;

/// Names and the number each has in the file: in alphabetical order.
struct Names<'a> {
    all: ArrayRef,
    at: BTreeMap<&'a str, i16>,
}

impl<'a> Names<'a> {
    fn new(x: BTreeSet<&'a str>) -> Res<Names<'a>> {
        i16::try_from(x.len()).map_err(|_| format!("{} names do not fit the 16-bit numbers of the file", x.len()))?;
        let all = Arc::new(x.iter().map(|s| Some(*s)).collect::<StringArray>());
        Ok(Names { all, at: x.into_iter().zip(0..).collect() })
    }
}

fn schema(built_at: &str, end: Day) -> Schema {
    let dict = |k: DataType| DataType::Dictionary(Box::new(k), Box::new(DataType::Utf8));
    let mut f = vec![Field::new("date", DataType::Timestamp(TimeUnit::Nanosecond, None), true), Field::new("sid", dict(DataType::Int16), true), Field::new("symbol", dict(DataType::Int16), true)];
    let number = |n: &str, t: DataType| Field::new(n, t, true);
    f.extend(["open", "high", "low", "close"].map(|n| number(n, DataType::Float32)));
    f.push(number("volume", DataType::Float64));
    f.extend(["adj_open", "adj_high", "adj_low", "adj_close"].map(|n| number(n, DataType::Float32)));
    f.extend(["ret", "dollar_volume", "delist_ret"].map(|n| number(n, DataType::Float64)));
    f.push(Field::new("type", dict(DataType::Int8), true));
    f.push(Field::new("unexplained", DataType::Boolean, true));
    let about = serde_json::json!({"built_at": built_at, "data_end": end.to_string()}).to_string();
    Schema::new(f).with_metadata(HashMap::from([("history".to_string(), about)]))
}

/// One row group: `part` lists stocks and which of their rows.
fn group(b: &Built, schema: &Arc<Schema>, part: &[(usize, std::ops::Range<usize>)], sids: &Names, symbols: &Names, types: &Names) -> Res<RecordBatch> {
    let bars = &b.bars;
    let each = || part.iter().flat_map(|(s, r)| r.clone().map(move |k| (&b.kept[*s], *s, k)));
    let price = |of: &[f64], adjusted: bool| -> ArrayRef {
        Arc::new(Float32Array::from_iter_values(each().map(|(k, _, i)| (of[k.rows[i] as usize] * if adjusted { k.factor[i] } else { 1.0 }) as f32)))
    };
    let raw = |r: crate::store::Row, of: &[f64]| of[r as usize];
    let ret = |k: &Kept, i: usize| (i > 0).then(|| raw(k.rows[i], &bars.close) * k.factor[i] / (raw(k.rows[i - 1], &bars.close) * k.factor[i - 1]) - 1.0);
    let four = [&bars.open, &bars.high, &bars.low, &bars.close];
    let mut symbol = Int16Builder::new();
    let mut last = (u32::MAX, 0);
    for (k, _, i) in each() {
        let t = bars.ticker[k.rows[i] as usize];
        if t != last.0 {
            last = (t, symbols.at[&*bars.names[t as usize]]);
        }
        symbol.append_value(last.1);
    }
    let e = |x: arrow_schema::ArrowError| x.to_string();
    let number16 = |x: arrow_array::Int16Array, n: &Names| DictionaryArray::<Int16Type>::try_new(x, n.all.clone()).map(|a| Arc::new(a) as ArrayRef).map_err(e);
    let kinds = Int8Array::from_iter_values(each().map(|(_, s, _)| types.at[b.finals[s].paper] as i8));
    let mut c: Vec<ArrayRef> = vec![
        Arc::new(TimestampNanosecondArray::from_iter_values(each().map(|(k, _, i)| bars.day[k.rows[i] as usize].0 as i64 * DAY_NS))),
        number16(each().map(|(k, _, _)| Some(sids.at[&*k.sid])).collect(), sids)?,
        number16(symbol.finish(), symbols)?,
    ];
    c.extend(four.map(|x| price(x, false)));
    c.push(Arc::new(Float64Array::from_iter_values(each().map(|(k, _, i)| raw(k.rows[i], &bars.volume)))));
    c.extend(four.map(|x| price(x, true)));
    c.push(Arc::new(Float64Array::from_iter(each().map(|(k, _, i)| ret(k, i)))));
    c.push(Arc::new(Float64Array::from_iter_values(each().map(|(k, _, i)| raw(k.rows[i], &bars.close) as f32 as f64 * raw(k.rows[i], &bars.volume)))));
    c.push(Arc::new(Float64Array::from_iter(each().map(|(k, s, i)| if i + 1 == k.rows.len() { b.finals[s].exit.ret } else { None }))));
    c.push(Arc::new(DictionaryArray::<Int8Type>::try_new(kinds, types.all.clone()).map_err(e)?));
    c.push(Arc::new(BooleanArray::from_iter(each().map(|(k, _, i)| Some(k.unexplained[i])))));
    RecordBatch::try_new(schema.clone(), c).map_err(e)
}

fn history(b: &Built, path: &Path, built_at: &str) -> Res<()> {
    let e = |x: String| format!("{}: {x}", path.display());
    let end = b.finals.iter().map(|f| f.last).max().ok_or("nothing to write")?;
    let sids = Names::new(b.kept.iter().map(|k| &*k.sid).collect())?;
    let used: BTreeSet<u32> = b.kept.iter().flat_map(|k| k.rows.iter().map(|r| b.bars.ticker[*r as usize])).collect();
    let symbols = Names::new(used.iter().map(|t| &*b.bars.names[*t as usize]).collect())?;
    let types = Names::new(b.finals.iter().map(|f| f.paper).collect())?;
    let schema = Arc::new(schema(built_at, end));
    let about = schema.metadata().iter().map(|(k, v)| KeyValue::new(k.clone(), v.clone())).collect();
    let props = WriterProperties::builder().set_compression(Compression::SNAPPY).set_max_row_group_row_count(Some(GROUP)).set_key_value_metadata(Some(about)).build();
    let mut w = ArrowWriter::try_new(std::fs::File::create(path).map_err(|x| e(x.to_string()))?, schema.clone(), Some(props)).map_err(|x| e(x.to_string()))?;
    let (mut part, mut n) = (Vec::new(), 0);
    for (s, k) in b.kept.iter().enumerate() {
        let mut from = 0;
        while from < k.rows.len() {
            let to = k.rows.len().min(from + GROUP - n);
            part.push((s, from..to));
            n += to - from;
            from = to;
            if n == GROUP {
                w.write(&group(b, &schema, &part, &sids, &symbols, &types)?).map_err(|x| e(x.to_string()))?;
                part.clear();
                n = 0;
            }
        }
    }
    if n > 0 {
        w.write(&group(b, &schema, &part, &sids, &symbols, &types)?).map_err(|x| e(x.to_string()))?;
    }
    w.close().map(|_| ()).map_err(|x| e(x.to_string()))
}

fn date(x: impl Iterator<Item = Option<Day>>) -> ArrayRef {
    Arc::new(Date32Array::from_iter(x.map(|d| d.map(|d| d.0))))
}

fn joined_cusips<S: AsRef<str>>(x: impl IntoIterator<Item = S>) -> Option<String> {
    let v: Vec<String> = x.into_iter().map(|s| s.as_ref().to_string()).collect();
    (!v.is_empty()).then(|| v.join(","))
}

fn securities(all: &[Listing], path: &Path) -> Res<()> {
    let action = |l: &Listing| match &l.proof {
        Proof::Action { kind, day, id, rate, cash } => (Some(kind.name()), Some(*day), id.clone(), *rate, *cash),
        Proof::SameBars => (Some("same_bars"), None, None, None, None),
        Proof::ByHand => (Some("by hand"), None, None, None, None),
        Proof::AsOfBars => (Some("asof bars"), None, None, None, None),
        Proof::None => (None, None, None, None, None),
    };
    let x = || all.iter();
    write(path, vec![
        ("sid", text_col(x().map(|l| Some(&*l.sid)))), ("symbol", text_col(x().map(|l| Some(&*l.symbol)))), ("first_date", date(x().map(|l| Some(l.first)))),
        ("last_date", date(x().map(|l| Some(l.last)))), ("n_bars", count_col(x().map(|l| l.bars as i64))), ("names", text_col(x().map(|l| l.name.as_ref()))),
        ("cusips", text_col(x().map(|l| joined_cusips(&l.cusips)))), ("exchange", text_col(x().map(|l| l.exchange.as_ref()))),
        ("asset_status", text_col(x().map(|l| l.status.as_ref()))), ("ending", text_col(x().map(|l| Some(l.ending.name())))),
        ("end_date", date(x().map(|l| action(l).1))), ("end_action_type", text_col(x().map(|l| action(l).0))), ("end_action_id", text_col(x().map(|l| action(l).2))),
        ("successor", text_col(x().map(|l| l.successor.as_ref()))), ("rate", number_col(x().map(|l| action(l).3))), ("cash_rate", number_col(x().map(|l| action(l).4))),
    ])
}

fn listings(b: &Built, path: &Path) -> Res<()> {
    let x = || b.finals.iter();
    let price = |f: &crate::listings::Final| f.otc.as_ref().and_then(|o| o.1.clone());
    write(path, vec![
        ("sid", text_col(x().map(|f| Some(&*f.sid)))), ("first_date", day_col(x().map(|f| Some(f.first)))), ("last_date", day_col(x().map(|f| Some(f.last)))),
        ("symbol", text_col(x().map(|f| f.symbol.as_ref()))), ("names", text_col(x().map(|f| f.name.as_ref()))), ("kind", text_col(x().map(|f| f.kind.map(|k| k.name())))),
        ("cusips", text_col(x().map(|f| joined_cusips(&f.cusips)))), ("ending", text_col(x().map(|f| Some(f.exit.ending.name())))),
        ("exit_ret", number_col(x().map(|f| f.exit.ret))), ("outcome", text_col(x().map(|f| f.exit.outcome.map(|o| o.name())))),
        ("type", text_col(x().map(|f| Some(f.paper)))), ("type_from", text_col(x().map(|f| Some(f.paper_from)))), ("source", text_col(x().map(|f| f.exit.source.as_ref()))),
        ("otc_state", text_col(x().map(|f| f.otc.as_ref().map(|o| o.0.name())))), ("otc_symbol", text_col(x().map(|f| price(f).map(|p| p.quote.symbol)))),
        ("otc_cusip", text_col(x().map(|f| price(f).map(|p| p.cusip)))), ("otc_date", day_col(x().map(|f| price(f).map(|p| p.quote.day)))),
        ("otc_price", number_col(x().map(|f| price(f).and_then(|p| p.quote.price)))), ("otc_ratio", number_col(x().map(|f| price(f).map(|p| p.ratio)))),
        ("otc_ret", number_col(x().map(|f| price(f).map(|p| p.ret)))), ("otc_file", text_col(x().map(|f| price(f).map(|p| p.quote.file)))),
        ("value_from", text_col(x().map(|f| f.value_from.map(|v| v.name())))),
    ])
}

fn actions(b: &Built, path: &Path) -> Res<()> {
    let at: HashMap<&Sid, &Kept> = b.kept.iter().map(|k| (&k.sid, k)).collect();
    let day = |s: &Sid, r: Option<usize>| r.map(|r| b.bars.day[at[s].rows[r] as usize]);
    let x = || b.found.looked.iter();
    let split = |l: &crate::match_actions::Looked| l.candidate.as_ref().map(|c| c.split.clone());
    write(path, vec![
        ("ex", day_col(x().map(|(_, l)| Some(l.ex)))), ("value", number_col(x().map(|(_, l)| split(l).map(|s| s.ratio)))), ("source", text_col(x().map(|(_, l)| Some(&l.source)))),
        ("listed_under", text_col(x().map(|(_, l)| l.listed_under.as_ref()))), ("how", text_col(x().map(|(_, l)| l.candidate.as_ref().map(|c| c.how.name())))),
        ("old_cusip", text_col(x().map(|(_, l)| split(l).and_then(|s| s.old_cusip)))), ("new_cusip", text_col(x().map(|(_, l)| split(l).and_then(|s| s.new_cusip)))),
        ("id", text_col(x().map(|(_, l)| split(l).and_then(|s| s.id)))), ("row", count_col(x().map(|(_, l)| l.row.map_or(-1, |r| r as i64)))),
        ("step_open", number_col(x().map(|(_, l)| Some(l.step_open)))), ("step_close", number_col(x().map(|(_, l)| Some(l.step_close)))),
        ("verdict", text_col(x().map(|(_, l)| Some(l.verdict.name())))), ("review", text_col(x().map(|(_, l)| l.review.as_ref()))),
        ("date", day_col(x().map(|(s, l)| day(s, l.row)))), ("sid", text_col(x().map(|(s, _)| Some(&**s)))),
    ])
}

/// Every file of the history, into `folder`, the history itself last.
pub fn all(b: &Built, folder: &Path, name: &str, built_at: &str) -> Res<()> {
    std::fs::create_dir_all(folder).map_err(|x| format!("{}: {x}", folder.display()))?;
    let at = |part: &str| file(folder, name, part);
    securities(&b.securities, &at("securities"))?;
    listings(b, &at("listings"))?;
    actions(b, &at("actions"))?;
    let s = || b.splits.iter();
    write(&at("splits"), vec![
        ("symbol", text_col(s().map(|x| Some(&*x.ticker)))), ("sid", text_col(s().map(|x| Some(&*x.sid)))), ("ex_date", day_col(s().map(|x| Some(x.looked.ex)))),
        ("date", day_col(s().map(|x| x.day))), ("value", number_col(s().map(|x| x.looked.candidate.as_ref().map(|c| c.split.ratio)))),
        ("source", text_col(s().map(|x| Some(&x.looked.source)))), ("listed_under", text_col(s().map(|x| x.looked.listed_under.as_ref()))),
        ("how", text_col(s().map(|x| x.looked.candidate.as_ref().map(|c| c.how.name())))), ("verdict", text_col(s().map(|x| Some(x.looked.verdict.name())))),
    ])?;
    let e = || b.found.events.iter();
    write(&at("events"), vec![
        ("ex_date", day_col(e().map(|(_, x)| Some(x.day)))), ("kind", text_col(e().map(|(_, x)| Some(x.kind.name())))), ("value", number_col(e().map(|(_, x)| Some(x.value)))),
        ("source", text_col(e().map(|(_, x)| Some(&x.source)))), ("symbol", text_col(e().map(|(_, x)| x.symbol.as_ref()))), ("why", text_col(e().map(|(_, x)| Some(&x.why)))),
        ("sid", text_col(e().map(|(s, _)| Some(&**s)))),
    ])?;
    let u = || b.found.unexplained.iter();
    write(&at("unexplained"), vec![
        ("step_open", number_col(u().map(|x| Some(x.step.open)))), ("step_close", number_col(u().map(|x| Some(x.step.close)))), ("vol_ratio", number_col(u().map(|x| Some(x.step.volume)))),
        ("gap", number_col(u().map(|x| Some(x.step.gap as f64)))), ("sid", text_col(u().map(|x| Some(&*x.sid)))), ("symbol", text_col(u().map(|x| Some(&*x.ticker)))),
        ("date", day_col(u().map(|x| Some(x.day)))), ("prev_close", number_col(u().map(|x| Some(x.before)))), ("open", number_col(u().map(|x| Some(x.open)))), ("close", number_col(u().map(|x| Some(x.close)))),
    ])?;
    let f = || b.found.repairs.iter();
    write(&at("flags"), vec![
        ("sid", text_col(f().map(|x| Some(&*x.sid)))), ("date", day_col(f().map(|x| Some(x.day)))), ("field", text_col(f().map(|x| Some(x.field)))),
        ("old", number_col(f().map(|x| Some(x.old)))), ("new", number_col(f().map(|x| Some(x.new)))),
    ])?;
    let c = || b.found.cuts.iter();
    write(&at("cuts"), vec![
        ("was", text_col(c().map(|x| Some(&*x.was)))), ("old", text_col(c().map(|x| Some(&*x.old)))), ("new", text_col(c().map(|x| Some(&*x.new)))),
        ("last_date", day_col(c().map(|x| Some(x.last)))), ("first_date", day_col(c().map(|x| Some(x.first)))), ("last_close", number_col(c().map(|x| Some(x.last_close)))),
        ("first_open", number_col(c().map(|x| Some(x.first_open)))), ("ending", text_col(c().map(|x| Some(x.ending.name())))), ("why", text_col(c().map(|x| Some(x.why)))),
    ])?;
    let j = || b.joined.iter();
    write(&at("twins"), vec![
        ("copy", text_col(j().map(|x| Some(&*x.copy)))), ("kept", text_col(j().map(|x| Some(&*x.kept)))), ("old", text_col(j().map(|x| Some(&*x.old)))), ("new", text_col(j().map(|x| Some(&*x.new)))),
        ("first", day_col(j().map(|x| Some(x.first)))), ("last", day_col(j().map(|x| Some(x.last)))), ("n", count_col(j().map(|x| x.n as i64))),
    ])?;
    history(b, &at(""), built_at)
}

/// The time now as text, UTC, to the second.
pub fn now() -> String {
    let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let (day, rest) = (Day(s.div_euclid(86_400) as i32), s.rem_euclid(86_400));
    format!("{day}T{:02}:{:02}:{:02}+00:00", rest / 3600, rest / 60 % 60, rest % 60)
}
