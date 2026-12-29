//! Lists of JSON objects whose fields differ from kind to kind (corporate actions, assets), as Parquet files and back.
use crate::columns::Table;
use crate::Res;
use arrow_array::{ArrayRef, BooleanArray, Float64Array, Int64Array, RecordBatch, StringArray};
use serde_json::{Map, Value};
use std::path::Path;
use std::sync::Arc;

pub type Object = Map<String, Value>;

/// Whole numbers of a column without a gap stay whole (assets), or every number is one with decimals (corporate actions, whose files are merged).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Whole {
    Kept,
    AsDecimal,
}

fn text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_) => Some(v.to_string()),
    }
}

/// One column for every field, in the order in which they first appear.
pub fn table(rows: &[Object], whole: Whole) -> Res<RecordBatch> {
    let mut names: Vec<&String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    rows.iter().flat_map(Map::keys).filter(|k| seen.insert(*k)).for_each(|k| names.push(k));
    let column = |n: &String| -> ArrayRef {
        let of = || rows.iter().map(|r| r.get(n).filter(|v| !v.is_null()));
        let mut there = of().flatten().peekable();
        let any = there.peek().is_some();
        if any && of().flatten().all(Value::is_boolean) {
            Arc::new(BooleanArray::from_iter(of().map(|v| v.and_then(Value::as_bool))))
        } else if any && of().flatten().all(Value::is_number) {
            if whole == Whole::Kept && of().all(|v| v.is_some_and(Value::is_i64)) {
                Arc::new(Int64Array::from_iter(of().map(|v| v.and_then(Value::as_i64))))
            } else {
                Arc::new(Float64Array::from_iter(of().map(|v| v.and_then(Value::as_f64))))
            }
        } else {
            Arc::new(of().map(|v| v.and_then(text)).collect::<StringArray>())
        }
    };
    RecordBatch::try_from_iter_with_nullable(names.iter().map(|n| (n.as_str(), column(n), true))).map_err(|x| x.to_string())
}

/// The rows of such a file; a missing value is left out.
pub fn read(path: &Path) -> Res<Vec<Object>> {
    let t = Table::read_all(path)?;
    let mut out: Vec<Object> = vec![Map::new(); t.rows()];
    for c in t.names() {
        let values: Vec<Option<Value>> = if let Ok(x) = t.flag(&c) {
            x.into_iter().map(|v| v.map(Value::Bool)).collect()
        } else if let Ok(x) = t.number(&c) {
            x.into_iter().map(|v| v.and_then(serde_json::Number::from_f64).map(Value::Number)).collect()
        } else {
            t.text(&c)?.into_iter().map(|v| v.map(|s| Value::String(s.to_string()))).collect()
        };
        for (row, v) in out.iter_mut().zip(values) {
            if let Some(v) = v {
                row.insert(c.clone(), v);
            }
        }
    }
    Ok(out)
}
