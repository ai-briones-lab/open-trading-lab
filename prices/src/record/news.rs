//! The archive of Alpaca's news, `news/alpaca/<UTC DAY>.jsonl.gz`, an article a line, without its pictures. Alpaca itself keeps some months only.
use crate::alpaca::{Host, Source};
use crate::files::Store;
use crate::Res;
use serde_json::{Map, Value};
use std::io::Write;
use tl_engine::calendar::Day;

/// Nothing older was served when the archive began.
pub const FIRST: Day = Day(20_572);
/// The last days are asked for again: articles are added and changed.
const AGAIN: i32 = 2;

type Article = Map<String, Value>;

#[derive(serde::Deserialize)]
struct Page {
    #[serde(default)]
    news: Vec<Article>,
    next_page_token: Option<String>,
}

fn of_day(source: &dyn Source, day: Day) -> Res<Vec<Article>> {
    let (from, to) = (format!("{day}T00:00:00Z"), format!("{}T00:00:00Z", Day(day.0 + 1)));
    let (mut out, mut token): (Vec<Article>, Option<String>) = (Vec::new(), None);
    loop {
        let mut q = vec![("start", from.as_str()), ("end", &to), ("limit", "50"), ("sort", "asc")];
        q.extend(token.as_deref().map(|t| ("page_token", t)));
        let text = source.get(Host::Data, "/v1beta1/news", &q).map_err(|x| x.text())?;
        let p: Page = serde_json::from_str(&text).map_err(|x| format!("news of {day} cannot be read: {x}"))?;
        out.extend(p.news);
        token = p.next_page_token.filter(|t| !t.is_empty());
        if token.is_none() {
            break;
        }
    }
    // the end of the window belongs to it
    let ours = |a: &Article| a.get("created_at").and_then(Value::as_str).map(|t| t.starts_with(&day.to_string()));
    if out.iter().any(|a| ours(a).is_none()) {
        return Err(format!("news of {day}: an article without a time"));
    }
    out.retain(|a| ours(a) == Some(true));
    out.iter_mut().for_each(|a| drop(a.remove("images")));
    Ok(out)
}

/// The missing days up to `today`, and the last ones again. The days that failed, each with its reason.
pub fn update(source: &dyn Source, store: &Store, today: Day) -> Vec<String> {
    let path = |d: Day| format!("news/alpaca/{d}.jsonl.gz");
    let one = |d: Day| -> Res<()> {
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        for a in of_day(source, d)? {
            writeln!(z, "{}", Value::Object(a)).map_err(|x| x.to_string())?;
        }
        store.write_bytes(&path(d), &z.finish().map_err(|x| x.to_string())?)
    };
    let due = (FIRST.0..=today.0).rev().map(Day).filter(|d| today.0 - d.0 < AGAIN || store.find(&path(*d)).is_none());
    due.filter_map(|d| one(d).err().map(|x| format!("{d}: {x}"))).collect()
}
