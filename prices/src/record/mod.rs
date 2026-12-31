//! What is watched during the day.
//!
//! `bars`: the minutes of every stock, handed on to the scanner and the engine as they are stored; `halts`: trading halts from two lists; `offers`: which stocks the
//! broker trades and lends, and how many shares there are to borrow, kept as changes (`changes`); `news`: the archive. `minutes` reads recorded or downloaded
//! minutes back, `before` is what the scanner knows of a day before it begins, `finds` runs it. `day` is all of it together.
pub mod bars;
pub mod before;
pub mod changes;
pub mod day;
pub mod finds;
pub mod ftp;
pub mod halts;
pub mod minutes;
pub mod news;
pub mod offers;
