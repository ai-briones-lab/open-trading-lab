//! The settings of a run, from a JSON file. A setting that is missing or of the wrong kind stops the run with its name.
use crate::calendar::Day;
use crate::replay::Res;
use crate::types::BarShare;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub struct Config {
    json: Value,
    /// The folder that paths in the config start from.
    data: PathBuf,
    /// ... but for those that begin with `./`: the folder of the config.
    here: PathBuf,
}

impl Config {
    /// The config and its text. The data folder comes from `TRADING_LAB_DATA`.
    pub fn read(path: &Path) -> Res<(Config, String)> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let data = std::env::var("TRADING_LAB_DATA").map_err(|_| "TRADING_LAB_DATA is not set")?;
        let json = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let here = path.parent().unwrap_or(Path::new("")).to_path_buf();
        Ok((Config { json, data: data.into(), here }, text))
    }
    pub fn data(&self) -> &Path {
        &self.data
    }
    pub fn has(&self, key: &str) -> bool {
        self.at(key).is_ok()
    }
    /// `a.b.c` is `c` in `b` in `a`.
    pub fn at(&self, key: &str) -> Res<&Value> {
        key.split('.').try_fold(&self.json, |v, k| v.get(k)).ok_or_else(|| format!("config: {key} is missing"))
    }
    pub fn number(&self, key: &str) -> Res<f64> {
        self.at(key)?.as_f64().ok_or_else(|| format!("config: {key} is not a number"))
    }
    pub fn count(&self, key: &str) -> Res<u32> {
        self.at(key)?.as_u64().and_then(|n| n.try_into().ok()).ok_or_else(|| format!("config: {key} is not a whole number"))
    }
    pub fn text(&self, key: &str) -> Res<&str> {
        self.at(key)?.as_str().ok_or_else(|| format!("config: {key} is not a text"))
    }
    pub fn yes(&self, key: &str) -> Res<bool> {
        self.at(key)?.as_bool().ok_or_else(|| format!("config: {key} is true or false"))
    }
    pub fn list(&self, key: &str) -> Res<&[Value]> {
        self.at(key)?.as_array().map(Vec::as_slice).ok_or_else(|| format!("config: {key} is not a list"))
    }
    pub fn file(&self, key: &str) -> Res<PathBuf> {
        let text = self.text(key)?;
        Ok(text.strip_prefix("./").map_or_else(|| self.data.join(text), |own| self.here.join(own)))
    }
    pub fn day(&self, key: &str) -> Res<Day> {
        Day::parse(self.text(key)?)
    }
    pub fn bar_share(&self, key: &str) -> Res<BarShare> {
        let limit_only = format!("{key}.limit_only");
        let limit_only = self.has(&limit_only) && self.yes(&limit_only)?;
        Ok(BarShare { share: self.number(&format!("{key}.share"))?, whole: self.yes(&format!("{key}.whole"))?, limit_only })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_looked_for_in_the_data_folder_or_beside_the_config() {
        let json = serde_json::json!({"bars": "bars/raw", "list": "./list.csv", "own": "/tmp/x"});
        let c = Config { json, data: "/data".into(), here: "/code/examples".into() };
        let file = |k| c.file(k).unwrap().to_string_lossy().into_owned();
        assert_eq!((file("bars"), file("list"), file("own")), ("/data/bars/raw".into(), "/code/examples/list.csv".into(), "/tmp/x".into()));
    }
}
