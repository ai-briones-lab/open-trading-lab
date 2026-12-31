//! Commands to a running trader: small files in a folder, so that a person, the dashboard or a script can give one without touching the record.
use crate::names::BookId;
use crate::Res;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// `None`: all books.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    /// Opens nothing new; what is held stays until just before the close.
    Pause(Option<BookId>),
    Resume(Option<BookId>),
    /// Pauses and sells everything at the market. Without the pause a strategy would buy again a minute later.
    Sell(Option<BookId>),
}

/// Whole or not there: written beside it and moved.
pub fn give(folder: &Path, c: &Command) -> Res<()> {
    let e = |x: std::io::Error| format!("{}: {x}", folder.display());
    std::fs::create_dir_all(folder).map_err(e)?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|x| x.to_string())?.as_nanos();
    let name = format!("{now}-{}", std::process::id());
    let part = folder.join(format!("{name}.part"));
    std::fs::write(&part, serde_json::to_string(c).map_err(|x| x.to_string())?).map_err(e)?;
    std::fs::rename(&part, folder.join(format!("{name}.json"))).map_err(e)
}

/// The oldest first, each with the name of its file.
pub fn waiting(folder: &Path) -> Res<Vec<(String, Res<Command>)>> {
    let Ok(files) = std::fs::read_dir(folder) else { return Ok(Vec::new()) }; // no command was ever given
    let mut names = Vec::new();
    for f in files {
        let name = f.map_err(|e| format!("{}: {e}", folder.display()))?.file_name().to_string_lossy().into_owned();
        if name.ends_with(".json") {
            names.push(name);
        }
    }
    names.sort();
    let read = |n: &String| std::fs::read_to_string(folder.join(n)).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()));
    Ok(names.iter().map(|n| (n.clone(), read(n))).collect())
}

/// After it is on record that it was dealt with.
pub fn done(folder: &Path, file: &str) -> Res<()> {
    std::fs::remove_file(folder.join(file)).map_err(|e| format!("{file}: {e}"))
}
