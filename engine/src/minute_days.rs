//! One row per stock and day from raw minute bars (session hours only, 04:00-20:00 New York), and the reading of such bars.
use crate::calendar::{Day, NyClock};
use crate::replay::{times, Res};
use crate::types::Ts;
use arrow_array::{Array, Float64Array, Int64Array, RecordBatch};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::arrow::ProjectionMask;
use std::borrow::Cow;
use std::path::Path;

pub const MIN_DOLLARS: f64 = 5000.0;
pub const COLS: [&str; 14] = [
    "p1550", "popen", "dv_to", "hi_to", "lo_to", "dv_pre", "hi_pre", "lo_pre", "dv_rth", "hi_rth", "lo_rth", "dv_post", "hi_post", "lo_post",
];

#[derive(Clone, Copy, Debug)]
pub struct Bar {
    /// Nanoseconds since 1970, UTC.
    pub ts: i64,
    pub close: f64,
    pub volume: f64,
    pub vwap: f64,
}

/// `v`: in the order of `COLS`; NaN where there is no value.
#[derive(Clone, Debug)]
pub struct DayRow {
    pub day: Day,
    pub v: [f32; 14],
}

#[derive(Clone, Copy)]
struct Part {
    dv: f64,
    hi: f64,
    lo: f64,
}

struct Acc {
    open: bool,
    p1550: f64,
    popen: f64,
    parts: [Part; 4], // to, pre, rth, post
}

impl Acc {
    fn new() -> Self {
        Acc { open: false, p1550: f64::NAN, popen: f64::NAN, parts: [Part { dv: 0.0, hi: f64::NEG_INFINITY, lo: f64::INFINITY }; 4] }
    }

    fn row(&self, day: Day) -> DayRow {
        let mut v = [0f32; 14];
        (v[0], v[1]) = (self.p1550 as f32, self.popen as f32);
        let known = |x: f64| if x.is_finite() { x as f32 } else { f32::NAN };
        for (i, p) in self.parts.iter().enumerate() {
            (v[2 + 3 * i], v[3 + 3 * i], v[4 + 3 * i]) = (p.dv as f32, known(p.hi), known(p.lo));
        }
        DayRow { day, v }
    }
}

/// Bars of one symbol in time order. A day that goes backwards is an error, never a silent wrong row.
pub fn summarize(bars: &[Bar]) -> Res<Vec<DayRow>> {
    let mut out: Vec<DayRow> = Vec::new();
    let mut clock = NyClock::default();
    let mut now: Option<(Day, Acc)> = None;
    for b in bars {
        let (day, m) = clock.split(b.ts);
        if !(240..1200).contains(&m) {
            continue;
        }
        if now.as_ref().map(|x| x.0) != Some(day) {
            if let Some((d, a)) = now.take() {
                if day < d {
                    return Err(format!("bars not in time order: day {day} after {d}"));
                }
                out.push(a.row(d));
            }
            now = Some((day, Acc::new()));
        }
        let a = &mut now.as_mut().unwrap().1;
        let p = if b.vwap > 0.0 { b.vwap } else { b.close };
        let dv = p * b.volume;
        let rth = (570..960).contains(&m);
        if rth {
            if m < 950 {
                a.p1550 = b.close;
            }
            if !a.open {
                (a.open, a.popen) = (true, p);
            }
        }
        for (part, hit) in a.parts.iter_mut().zip([m < 945, m < 570, rth, m >= 960]) {
            if hit {
                part.dv += dv;
                if dv >= MIN_DOLLARS {
                    part.hi = part.hi.max(p);
                    part.lo = part.lo.min(p);
                }
            }
        }
    }
    if let Some((d, a)) = now {
        out.push(a.row(d));
    }
    Ok(out)
}

/// Adds the bars of one month's file. A missing value or another type of column is an error.
pub fn read_bars(path: &Path, out: &mut Vec<Bar>) -> Res<()> {
    read_minutes(path, ["close", "volume", "vwap"], |ts, [close, volume, vwap]| out.push(Bar { ts, close, volume, vwap }))
}

/// Every row of a file of minute bars: the minute it began, UTC, and these columns.
pub fn read_minutes<const N: usize>(path: &Path, columns: [&str; N], mut each: impl FnMut(Ts, [f64; N])) -> Res<()> {
    let e = |x: String| format!("{}: {x}", path.display());
    let f = std::fs::File::open(path).map_err(|x| e(x.to_string()))?;
    let b = ParquetRecordBatchReaderBuilder::try_new(f).map_err(|x| e(x.to_string()))?;
    let mask = ProjectionMask::columns(b.parquet_schema(), columns.into_iter().chain(["timestamp"]));
    for batch in b.with_projection(mask).with_batch_size(65536).build().map_err(|x| e(x.to_string()))? {
        let batch: RecordBatch = batch.map_err(|x| e(x.to_string()))?;
        let col = |n: &str| batch.column_by_name(n).filter(|c| c.null_count() == 0).ok_or_else(|| e(format!("{n} missing or with gaps")));
        let ts = times(col("timestamp")?.as_ref()).map_err(e)?;
        let mut num: Vec<Cow<[f64]>> = Vec::with_capacity(N);
        for n in columns {
            let c = col(n)?.as_any();
            // files asked for company by company hold whole numbers of shares as such
            let whole = |x: &Int64Array| x.values().iter().map(|&v| v as f64).collect::<Vec<f64>>();
            let doubles = c.downcast_ref::<Float64Array>().map(|x| Cow::Borrowed(&x.values()[..]));
            num.push(doubles.or_else(|| Some(Cow::Owned(whole(c.downcast_ref()?)))).ok_or_else(|| e(format!("{n} is not a number")))?);
        }
        for (i, &t) in ts.iter().enumerate() {
            each(t, std::array::from_fn(|c| num[c][i]));
        }
    }
    Ok(())
}
