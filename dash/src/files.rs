//! Reading columns of the stored parquet files.
use arrow_array::types::{Float64Type, Int32Type, Int64Type, TimestampMicrosecondType, TimestampNanosecondType};
use arrow_array::{cast::AsArray, Array, RecordBatch};
use parquet::arrow::arrow_reader::{ParquetRecordBatchReader, ParquetRecordBatchReaderBuilder, RowSelection, RowSelector};
use parquet::arrow::ProjectionMask;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use tl_engine::types::SEC;

use crate::times::Unix;

/// Rows of a file: how many to pass over, how many to read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rows {
    pub from: usize,
    pub count: usize,
}

pub fn open(file: &Path, columns: &[&str], rows: Option<Rows>) -> Result<ParquetRecordBatchReader, String> {
    let e = |x: String| format!("{}: {x}", file.display());
    let f = std::fs::File::open(file).map_err(|x| e(x.to_string()))?;
    let b = ParquetRecordBatchReaderBuilder::try_new(f).map_err(|x| e(x.to_string()))?;
    let mask = ProjectionMask::columns(b.parquet_schema(), columns.iter().copied());
    let b = b.with_projection(mask).with_batch_size(8192);
    let b = match rows {
        Some(r) => b.with_row_selection(RowSelection::from(vec![RowSelector::skip(r.from), RowSelector::select(r.count)])),
        None => b,
    };
    b.build().map_err(|x| e(x.to_string()))
}

/// Numbers; an empty place is `None`.
pub fn numbers(b: &RecordBatch, name: &str) -> Result<Vec<Option<f64>>, String> {
    let c = b.column_by_name(name).ok_or_else(|| format!("no column {name}"))?;
    if let Some(a) = c.as_primitive_opt::<Int64Type>() {
        return Ok(a.iter().map(|v| v.map(|v| v as f64)).collect()); // whole shares traded: far below what a float64 holds exactly
    }
    c.as_primitive_opt::<Float64Type>().map(|a| a.iter().collect()).ok_or_else(|| format!("{name} is {}, not a number", c.data_type()))
}

/// Times, stored in nanoseconds or microseconds.
pub fn times(b: &RecordBatch, name: &str) -> Result<Vec<Option<Unix>>, String> {
    let c = b.column_by_name(name).ok_or_else(|| format!("no column {name}"))?;
    if let Some(a) = c.as_primitive_opt::<TimestampNanosecondType>() {
        return Ok(a.iter().map(|v| v.map(|v| Unix(v.div_euclid(SEC)))).collect());
    }
    let a = c.as_primitive_opt::<TimestampMicrosecondType>().ok_or_else(|| format!("{name} is {}, not a time", c.data_type()))?;
    Ok(a.iter().map(|v| v.map(|v| Unix(v.div_euclid(1_000_000)))).collect())
}

/// Texts, stored plainly or as a dictionary. A column that is missing or holds nothing at all gives empty places.
pub fn texts(b: &RecordBatch, name: &str) -> Result<Vec<Option<String>>, String> {
    let Some(c) = b.column_by_name(name) else { return Ok(vec![None; b.num_rows()]) };
    if let Some(a) = c.as_string_opt::<i32>() {
        return Ok(a.iter().map(|v| v.map(str::to_string)).collect());
    }
    if let Some(a) = c.as_string_opt::<i64>() {
        return Ok(a.iter().map(|v| v.map(str::to_string)).collect());
    }
    if let Some(d) = c.as_dictionary_opt::<Int32Type>() {
        let words = d.values().as_string_opt::<i32>().ok_or_else(|| format!("{name}: a dictionary of no texts"))?;
        return Ok(d.keys().iter().map(|k| k.map(|k| words.value(k as usize).to_string())).collect());
    }
    if c.null_count() == c.len() || c.data_type() == &arrow_schema::DataType::Null {
        return Ok(vec![None; b.num_rows()]);
    }
    Err(format!("{name} is {}, not text", c.data_type()))
}

/// The parquet files of a folder, by name.
pub fn listed(folder: &Path) -> Vec<PathBuf> {
    let Ok(d) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut v: Vec<PathBuf> = d.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "parquet")).collect();
    v.sort();
    v
}

pub fn changed(file: &Path) -> Option<SystemTime> {
    std::fs::metadata(file).and_then(|m| m.modified()).ok()
}

pub fn stem(file: &Path) -> &str {
    file.file_stem().and_then(|s| s.to_str()).unwrap_or("")
}
