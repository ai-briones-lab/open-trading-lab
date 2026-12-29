//! The files a download adds to: found in the data folder, written to the same place or, for a trial beside the running download, to another
//! folder, which is then read first.
use crate::Res;
use arrow_array::RecordBatch;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::arrow::ArrowWriter;
use parquet::basic::{Compression, ZstdLevel};
use parquet::file::metadata::KeyValue;
use parquet::file::properties::WriterProperties;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

/// What a file says about itself (key `trading_lab` of its metadata).
pub type About = Map<String, Value>;
const KEY: &str = "trading_lab";

pub struct Store {
    pub data: PathBuf,
    pub out: PathBuf,
}

fn err<E: std::fmt::Display>(p: &Path) -> impl Fn(E) -> String + '_ {
    move |x| format!("{}: {x}", p.display())
}

impl Store {
    /// Where a file is read from, `None` when it is in neither folder.
    pub fn find(&self, path: &str) -> Option<PathBuf> {
        [&self.out, &self.data].into_iter().map(|d| d.join(path)).find(|p| p.exists())
    }

    pub fn text(&self, path: &str) -> Res<Option<String>> {
        self.find(path).map(|p| std::fs::read_to_string(&p).map_err(err(&p))).transpose()
    }

    /// The names in a folder, those of both places, sorted, without half-written files.
    pub fn names(&self, folder: &str) -> Res<Vec<String>> {
        let mut out = Vec::new();
        for d in [&self.out, &self.data].map(|d| d.join(folder)) {
            if d.exists() {
                for f in std::fs::read_dir(&d).map_err(err(&d))? {
                    out.push(f.map_err(err(&d))?.file_name().to_string_lossy().into_owned());
                }
            }
        }
        out.retain(|n| !n.starts_with('.'));
        out.sort();
        out.dedup();
        Ok(out)
    }

    /// Writes beside the file first and moves it into place, so that a reader never sees half of it.
    fn place(&self, path: &str, write: impl FnOnce(&Path) -> Res<()>) -> Res<()> {
        let to = self.out.join(path);
        let (Some(folder), Some(name)) = (to.parent(), to.file_name()) else { return Err(format!("{path}: no file name")) };
        std::fs::create_dir_all(folder).map_err(err(folder))?;
        let tmp = folder.join(format!(".{}.tmp{}", name.to_string_lossy(), std::process::id()));
        write(&tmp).inspect_err(|_| {
            // the error itself is reported; what is left of the file is only in the way
            let _ = std::fs::remove_file(&tmp);
        })?;
        std::fs::rename(&tmp, &to).map_err(err(&to))
    }

    pub fn write_text(&self, path: &str, text: &str) -> Res<()> {
        self.write_bytes(path, text.as_bytes())
    }

    pub fn write_bytes(&self, path: &str, bytes: &[u8]) -> Res<()> {
        self.place(path, |p| std::fs::write(p, bytes).map_err(err(p)))
    }

    pub fn write_table(&self, path: &str, table: &RecordBatch, about: Option<&About>) -> Res<()> {
        let level = ZstdLevel::try_new(1).map_err(|x| x.to_string())?;
        let kv = about.map(|a| vec![KeyValue::new(KEY.to_string(), Value::Object(a.clone()).to_string())]);
        let props = WriterProperties::builder().set_compression(Compression::ZSTD(level)).set_key_value_metadata(kv).build();
        self.place(path, |p| {
            let mut w = ArrowWriter::try_new(std::fs::File::create(p).map_err(err(p))?, table.schema(), Some(props)).map_err(err(p))?;
            w.write(table).map_err(err(p))?;
            w.close().map(|_| ()).map_err(err(p))
        })
    }

    /// What a file says about itself; `None` when there is no such file, or it says nothing.
    pub fn about(&self, path: &str) -> Res<Option<About>> {
        let Some(p) = self.find(path) else { return Ok(None) };
        let b = ParquetRecordBatchReaderBuilder::try_new(std::fs::File::open(&p).map_err(err(&p))?).map_err(err(&p))?;
        let kv = b.metadata().file_metadata().key_value_metadata().into_iter().flatten().find(|k| k.key == KEY).and_then(|k| k.value.clone());
        kv.map(|v| serde_json::from_str(&v).map_err(err(&p))).transpose()
    }

    pub fn complete(&self, path: &str) -> Res<bool> {
        Ok(self.about(path)?.is_some_and(|a| a.get("complete") == Some(&Value::Bool(true))))
    }
}
