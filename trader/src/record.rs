//! The record: a file of facts that only grows, one a line, and the state that follows from it.
//!
//! A fact is on the disk before anybody acts on it, so an order that has left is always on file, also after a power loss. A line that was cut off while it was
//! written is dropped at the next start; any other damage stops the program, since what is held would no longer be known.
use crate::fact::{Entry, Fact};
use crate::state::State;
use crate::Res;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use tl_engine::types::Ts;

pub struct Record {
    path: PathBuf,
    file: File,
    state: State,
}

/// The state of a record that another program may be writing.
pub fn read(path: &Path) -> Res<State> {
    Ok(whole(path)?.0)
}

/// The state, and how many bytes the whole lines take.
fn whole(path: &Path) -> Res<(State, u64)> {
    let mut state = State::default();
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let end = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    for (line, text) in bytes[..end].split(|&b| b == b'\n').enumerate().filter(|(_, t)| !t.is_empty()) {
        let wrong = |e: String| format!("{}, line {}: {e}", path.display(), line + 1);
        let entry: Entry = serde_json::from_slice(text).map_err(|e| wrong(e.to_string()))?;
        state.apply(&entry).map_err(wrong)?;
    }
    Ok((state, end as u64))
}

impl Record {
    /// Opens it or begins it, and keeps every other trader out for as long as this one lives.
    pub fn open(path: &Path) -> Res<Record> {
        let e = |x: std::io::Error| format!("{}: {x}", path.display());
        let file = OpenOptions::new().read(true).append(true).create(true).open(path).map_err(e)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(format!("{}: another trader is running on it", path.display())),
            Err(TryLockError::Error(x)) => return Err(e(x)),
        }
        let (state, end) = whole(path)?;
        file.set_len(end).map_err(e)?;
        Ok(Record { path: path.into(), file, state })
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// An error here means that nothing more may be done: the file and the state no longer agree with what happens.
    pub fn add(&mut self, at: Ts, fact: Fact) -> Res<()> {
        let entry = Entry { at, fact };
        self.state.apply(&entry)?;
        let mut line = serde_json::to_string(&entry).map_err(|e| e.to_string())?;
        line.push('\n');
        self.file.write_all(line.as_bytes()).and_then(|()| self.file.sync_data()).map_err(|e| format!("{}: {e}", self.path.display()))
    }

    pub fn alert(&mut self, at: Ts, book: Option<&crate::names::BookId>, text: impl Into<String>) -> Res<()> {
        self.add(at, Fact::Alert { book: book.cloned(), text: text.into() })
    }
}
