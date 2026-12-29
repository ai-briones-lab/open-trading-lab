//! Parquet files read and written by column.
use crate::Res;
use arrow_array::cast::AsArray;
use arrow_array::types::{Date32Type, Float32Type, Float64Type, Int64Type, TimestampMicrosecondType, TimestampMillisecondType, TimestampNanosecondType};
use arrow_array::{Array, ArrayRef, Float64Array, Int64Array, RecordBatch, StringArray, TimestampNanosecondArray};
use arrow_schema::{DataType, TimeUnit};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::arrow::{ArrowWriter, ProjectionMask};
use std::path::Path;
use std::sync::Arc;
use tl_engine::calendar::Day;

pub const DAY_NS: i64 = 86_400_000_000_000;

/// Some columns of a small file, held whole. A value that is missing or not a number is `None`.
pub struct Table {
    name: String,
    batches: Vec<RecordBatch>,
}

/// Runs `each` on every batch of a file, with only the named columns read; columns the file lacks are left out.
pub fn scan(path: &Path, columns: &[&str], mut each: impl FnMut(&RecordBatch) -> Res<()>) -> Res<()> {
    let e = |x: String| format!("{}: {x}", path.display());
    let f = std::fs::File::open(path).map_err(|x| e(x.to_string()))?;
    let b = ParquetRecordBatchReaderBuilder::try_new(f).map_err(|x| e(x.to_string()))?;
    let mask = ProjectionMask::columns(b.parquet_schema(), columns.iter().copied());
    for batch in b.with_projection(mask).with_batch_size(65_536).build().map_err(|x| e(x.to_string()))? {
        each(&batch.map_err(|x| e(x.to_string()))?).map_err(e)?;
    }
    Ok(())
}

impl Table {
    pub fn read(path: &Path, columns: &[&str]) -> Res<Table> {
        let mut batches = Vec::new();
        scan(path, columns, |b| {
            batches.push(b.clone());
            Ok(())
        })?;
        Ok(Table { name: path.display().to_string(), batches })
    }

    pub fn read_all(path: &Path) -> Res<Table> {
        let e = |x: String| format!("{}: {x}", path.display());
        let f = std::fs::File::open(path).map_err(|x| e(x.to_string()))?;
        let r = ParquetRecordBatchReaderBuilder::try_new(f).and_then(|b| b.build()).map_err(|x| e(x.to_string()))?;
        Ok(Table { name: path.display().to_string(), batches: r.collect::<Result<_, _>>().map_err(|x| e(x.to_string()))? })
    }

    pub fn rows(&self) -> usize {
        self.batches.iter().map(RecordBatch::num_rows).sum()
    }
    pub fn names(&self) -> Vec<String> {
        self.batches.first().map(|b| b.schema().fields().iter().map(|f| f.name().clone()).collect()).unwrap_or_default()
    }

    /// One batch of a scan.
    pub fn of(path: &Path, batch: RecordBatch) -> Table {
        Table { name: path.display().to_string(), batches: vec![batch] }
    }

    pub fn has(&self, column: &str) -> bool {
        self.batches.iter().any(|b| b.column_by_name(column).is_some())
    }

    fn each<T>(&self, column: &str, get: impl Fn(&ArrayRef) -> Res<Vec<Option<T>>>) -> Res<Vec<Option<T>>> {
        let mut out = Vec::new();
        for b in &self.batches {
            let c = b.column_by_name(column).ok_or_else(|| format!("{}: no column {column}", self.name))?;
            out.extend(get(c).map_err(|x| format!("{}: {column}: {x}", self.name))?);
        }
        Ok(out)
    }

    pub fn text(&self, column: &str) -> Res<Vec<Option<Arc<str>>>> {
        self.each(column, texts)
    }
    /// UTC times in nanoseconds.
    pub fn time(&self, column: &str) -> Res<Vec<Option<i64>>> {
        self.each(column, |c| match c.as_primitive_opt::<TimestampNanosecondType>() {
            Some(x) => Ok(x.iter().collect()),
            None => Err(format!("{} is not a time in nanoseconds", c.data_type())),
        })
    }
    /// UTC times in nanoseconds, from a column of nano- or microseconds.
    pub fn instant(&self, column: &str) -> Res<Vec<Option<i64>>> {
        self.each(column, |c| match (c.as_primitive_opt::<TimestampNanosecondType>(), c.as_primitive_opt::<TimestampMicrosecondType>()) {
            (Some(x), _) => Ok(x.iter().collect()),
            (None, Some(x)) => Ok(x.iter().map(|v| v.map(|v| v * 1000)).collect()),
            (None, None) => Err(format!("{} is not a time", c.data_type())),
        })
    }
    pub fn number(&self, column: &str) -> Res<Vec<Option<f64>>> {
        self.each(column, numbers)
    }
    pub fn flag(&self, column: &str) -> Res<Vec<Option<bool>>> {
        self.each(column, |c| match c.data_type() {
            DataType::Boolean => Ok(c.as_boolean().iter().collect()),
            DataType::Null => Ok(vec![None; c.len()]),
            t => Err(format!("{t} is not true or false")),
        })
    }
    /// The date of a time stamp without a zone, or of a date.
    pub fn day(&self, column: &str) -> Res<Vec<Option<Day>>> {
        self.each(column, days)
    }
}

pub fn texts(c: &ArrayRef) -> Res<Vec<Option<Arc<str>>>> {
    match c.data_type() {
        DataType::Utf8 => Ok(c.as_string::<i32>().iter().map(|x| x.map(Arc::from)).collect()),
        DataType::LargeUtf8 => Ok(c.as_string::<i64>().iter().map(|x| x.map(Arc::from)).collect()),
        DataType::Null => Ok(vec![None; c.len()]),
        DataType::Dictionary(..) => {
            let d = c.as_any_dictionary();
            let names = texts(d.values())?;
            let keys = d.normalized_keys();
            Ok(keys.iter().enumerate().map(|(i, &k)| if d.is_null(i) { None } else { names[k].clone() }).collect())
        }
        t => Err(format!("{t} is not text")),
    }
}

pub fn numbers(c: &ArrayRef) -> Res<Vec<Option<f64>>> {
    match c.data_type() {
        DataType::Float64 => Ok(c.as_primitive::<Float64Type>().iter().map(|x| x.filter(|v| !v.is_nan())).collect()),
        DataType::Float32 => Ok(c.as_primitive::<Float32Type>().iter().map(|x| x.filter(|v| !v.is_nan()).map(f64::from)).collect()),
        DataType::Int64 => Ok(c.as_primitive::<Int64Type>().iter().map(|x| x.map(|v| v as f64)).collect()),
        DataType::Null => Ok(vec![None; c.len()]),
        t => Err(format!("{t} is not a number")),
    }
}

fn days(c: &ArrayRef) -> Res<Vec<Option<Day>>> {
    let per = |x: Option<i64>, unit: i64| x.map(|v| Day(v.div_euclid(unit) as i32));
    match c.data_type() {
        DataType::Date32 => Ok(c.as_primitive::<Date32Type>().iter().map(|x| x.map(Day)).collect()),
        DataType::Timestamp(TimeUnit::Nanosecond, None) => Ok(c.as_primitive::<TimestampNanosecondType>().iter().map(|x| per(x, DAY_NS)).collect()),
        DataType::Timestamp(TimeUnit::Microsecond, None) => Ok(c.as_primitive::<TimestampMicrosecondType>().iter().map(|x| per(x, DAY_NS / 1000)).collect()),
        DataType::Timestamp(TimeUnit::Millisecond, None) => Ok(c.as_primitive::<TimestampMillisecondType>().iter().map(|x| per(x, DAY_NS / 1_000_000)).collect()),
        DataType::Null => Ok(vec![None; c.len()]),
        t => Err(format!("{t} is not a day")),
    }
}

/// Columns of a file to write; a missing value and a number that is none (NaN) are written as null.
pub fn text_col<S: AsRef<str>>(x: impl Iterator<Item = Option<S>>) -> ArrayRef {
    Arc::new(x.collect::<StringArray>())
}
pub fn number_col(x: impl Iterator<Item = Option<f64>>) -> ArrayRef {
    Arc::new(Float64Array::from_iter(x.map(|v| v.filter(|v| !v.is_nan()))))
}
pub fn count_col(x: impl Iterator<Item = i64>) -> ArrayRef {
    Arc::new(Int64Array::from_iter_values(x))
}
pub fn day_col(x: impl Iterator<Item = Option<Day>>) -> ArrayRef {
    Arc::new(TimestampNanosecondArray::from_iter(x.map(|d| d.map(|d| d.0 as i64 * DAY_NS))))
}

pub fn write(path: &Path, cols: Vec<(&str, ArrayRef)>) -> Res<()> {
    let e = |x: String| format!("{}: {x}", path.display());
    let b = RecordBatch::try_from_iter_with_nullable(cols.into_iter().map(|(n, c)| (n, c, true))).map_err(|x| e(x.to_string()))?;
    let f = std::fs::File::create(path).map_err(|x| e(x.to_string()))?;
    let mut w = ArrowWriter::try_new(f, b.schema(), None).map_err(|x| e(x.to_string()))?;
    w.write(&b).map_err(|x| e(x.to_string()))?;
    w.close().map(|_| ()).map_err(|x| e(x.to_string()))
}
