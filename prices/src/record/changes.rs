//! A long list that is asked for many times a day and hardly changes: the first answer of a day is stored whole, of every later one only the rows that are new,
//! different or gone. `fetched.csv` beside them has a line for every answer, so that "nothing changed" and "not asked" stay apart.
//!
//! `<DAY>/<LIST>/<HHMMSS>.parquet` (New York time of the answer), columns of the row, `gone`, and `fetched_at` in the file's own words.
use crate::columns::Table;
use crate::download::{Utc, SECOND};
use crate::files::Store;
use crate::Res;
use arrow_array::{ArrayRef, BooleanArray, RecordBatch};
use std::collections::BTreeMap;
use std::sync::Arc;
use tl_engine::calendar::Day;

pub trait Row: Clone + PartialEq {
    /// The folder of the list.
    const LIST: &'static str;
    type Key: Ord + Clone;
    fn key(&self) -> Self::Key;
    fn columns(rows: &[&Self]) -> Vec<(&'static str, ArrayRef)>;
    fn read(t: &Table) -> Res<Vec<Self>>;
}

/// The list as it stands now, of one day.
pub struct Changes<R: Row> {
    day: Day,
    now: BTreeMap<R::Key, R>,
    last: Option<Utc>,
}

const FETCHED: &str = "fetched.csv";

fn folder<R: Row>(day: Day) -> String {
    format!("{day}/{}", R::LIST)
}

/// `HHMMSS` in New York.
fn clock(at: Utc) -> String {
    let second = (at.0 - at.new_york().at(0)).div_euclid(SECOND);
    format!("{:02}{:02}{:02}", second / 3600, second / 60 % 60, second % 60)
}

/// The answers of a day: when, and in which file if anything had changed.
fn answers<R: Row>(store: &Store, day: Day) -> Res<Vec<(Utc, Option<String>)>> {
    let path = format!("{}/{FETCHED}", folder::<R>(day));
    let line = |l: &str| {
        let (at, file) = l.split_once(',').ok_or_else(|| format!("{path}: {l:?}"))?;
        Ok((Utc::parse(at)?, (!file.is_empty()).then(|| file.to_string())))
    };
    store.text(&path)?.unwrap_or_default().lines().map(line).collect()
}

impl<R: Row> Changes<R> {
    /// Goes on where the stored day ends.
    pub fn open(store: &Store, day: Day) -> Res<Changes<R>> {
        Changes::at(store, day, Utc(i64::MAX))
    }

    /// The list as it was known at a moment of the day.
    pub fn at(store: &Store, day: Day, until: Utc) -> Res<Changes<R>> {
        let mut c = Changes { day, now: BTreeMap::new(), last: None };
        for (at, file) in answers::<R>(store, day)?.into_iter().take_while(|a| a.0 <= until) {
            c.last = Some(at);
            let Some(file) = file else { continue };
            let path = format!("{}/{file}", folder::<R>(day));
            let t = Table::read_all(&store.find(&path).ok_or_else(|| format!("{path}: named in {FETCHED}, not there"))?)?;
            for (row, gone) in R::read(&t)?.into_iter().zip(t.flag("gone")?) {
                match gone.ok_or_else(|| format!("{path}: gone or not?"))? {
                    true => c.now.remove(&row.key()),
                    false => c.now.insert(row.key(), row),
                };
            }
        }
        Ok(c)
    }

    pub fn rows(&self) -> impl Iterator<Item = &R> {
        self.now.values()
    }
    pub fn last(&self) -> Option<Utc> {
        self.last
    }

    /// Stores what an answer changes; how many rows. The file is there before the line that names it, so a stop in between loses only this answer.
    pub fn add(&mut self, store: &Store, at: Utc, rows: Vec<R>) -> Res<usize> {
        if self.last.is_some_and(|l| at <= l) {
            return Err(format!("{}: an answer of {} after a later one", R::LIST, at.exact()));
        }
        let count = rows.len();
        let new: BTreeMap<R::Key, R> = rows.into_iter().map(|r| (r.key(), r)).collect();
        if new.len() != count || count == 0 {
            return Err(format!("{}: {} rows, {} of them different ones", R::LIST, count, new.len()));
        }
        let mut rows: Vec<(&R, bool)> = new.iter().filter(|(k, r)| self.now.get(k) != Some(r)).map(|(_, r)| (r, false)).collect();
        rows.extend(self.now.iter().filter(|(k, _)| !new.contains_key(k)).map(|(_, r)| (r, true)));
        let changed = rows.len();
        let mut file = String::new();
        if changed > 0 {
            file = format!("{}.parquet", clock(at));
            let mut cols = R::columns(&rows.iter().map(|r| r.0).collect::<Vec<_>>());
            cols.push(("gone", Arc::new(BooleanArray::from_iter(rows.iter().map(|r| Some(r.1)))) as ArrayRef));
            let batch = RecordBatch::try_from_iter_with_nullable(cols.into_iter().map(|(n, c)| (n, c, true))).map_err(|x| x.to_string())?;
            let path = format!("{}/{file}", folder::<R>(self.day));
            // two answers within a second would share a name
            if store.find(&path).is_some_and(|_| self.last.is_some_and(|l| clock(l) == clock(at))) {
                return Err(format!("{path}: there already"));
            }
            store.write_table(&path, &batch, None)?;
        }
        let path = format!("{}/{FETCHED}", folder::<R>(self.day));
        let text = store.text(&path)?.unwrap_or_default();
        store.write_text(&path, &format!("{text}{},{file}\n", at.exact()))?;
        (self.now, self.last) = (new, Some(at));
        Ok(changed)
    }
}
