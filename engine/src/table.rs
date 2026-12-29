//! Results written as parquet files, column by column.
use crate::calendar::Day;
use crate::replay::Res;
use crate::types::{Ts, SEC};
use arrow_array::{ArrayRef, Float64Array, RecordBatch, StringArray, TimestampNanosecondArray};
use parquet::arrow::ArrowWriter;
use std::path::Path;
use std::sync::Arc;

pub fn write(path: &Path, cols: Vec<(&str, ArrayRef)>) -> Res<()> {
    let e = |x: String| format!("{}: {x}", path.display());
    let b = RecordBatch::try_from_iter(cols).map_err(|x| e(x.to_string()))?;
    let mut w = ArrowWriter::try_new(std::fs::File::create(path).map_err(|x| e(x.to_string()))?, b.schema(), None).map_err(|x| e(x.to_string()))?;
    w.write(&b).map_err(|x| e(x.to_string()))?;
    w.close().map(|_| ()).map_err(|x| e(x.to_string()))
}

pub fn dates(x: impl Iterator<Item = Day>) -> ArrayRef {
    Arc::new(TimestampNanosecondArray::from_iter_values(x.map(|d| d.0 as i64 * 86_400 * SEC)))
}
pub fn times(x: impl Iterator<Item = Ts>) -> ArrayRef {
    Arc::new(TimestampNanosecondArray::from_iter_values(x).with_timezone("UTC"))
}
pub fn numbers(x: impl Iterator<Item = f64>) -> ArrayRef {
    Arc::new(Float64Array::from_iter_values(x))
}
pub fn words(x: impl Iterator<Item = String>) -> ArrayRef {
    Arc::new(StringArray::from_iter_values(x))
}
pub fn maybe_times(x: impl Iterator<Item = Option<Ts>>) -> ArrayRef {
    Arc::new(TimestampNanosecondArray::from_iter(x).with_timezone("UTC"))
}
pub fn maybe_numbers(x: impl Iterator<Item = Option<f64>>) -> ArrayRef {
    Arc::new(Float64Array::from_iter(x))
}
