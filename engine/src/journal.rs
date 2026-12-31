//! The logbook of a run: every event it received and everything it did about them, in order, in one file that only grows.
//!
//! **One rule.** What a run is about to add must equal the next record on file, as long as there is one; after the last it is appended. Strategies, accounts
//! and the simulated market are deterministic, so their state is the events played again, and no strategy has to save its own. The same rule serves
//! - a restart in the middle of a day: the events on file are played again ([`Resume`]), what was done is checked and not written twice, and the run goes on;
//! - the nightly run of a book from its first day: a price, a rule or a program that has changed the past is found at the first record that differs.
//!
//! **What is safe.** An event is on file before anybody acts on it, an order before it leaves. The program may be killed at any moment. When the machine itself
//! loses power, the lines since the last [`Journal::finish`] can be missing, but only from the end.
//!
//! **The file.** A record is a line of words and numbers with tabs between them, after a checksum of the whole file up to there. A last line without its end was cut
//! off while it was written and is dropped; any other damage is an error. Stocks stand there by `Name::symbol`, because their numbers change from run to run;
//! so that has to be a name that lasts, a company's id for a book over many days. Numbers read back as exactly the same number.
//!
//! **Not here yet.** With a real broker its reports are inputs as well: they have to come from the file at a restart, and then the broker says what is really open.
use crate::account::{Alert, Booked, Paid, Refusal, Stop};
use crate::broker::Report;
use crate::engine::Fault;
use crate::feed::Feed;
use crate::house::AccountId;
use crate::types::*;
use std::convert::Infallible;
use std::fmt::{self, Write as _};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// Something a run did, for its logbook.
#[derive(Clone, Copy, Debug)]
pub enum Did {
    Order(OrderId, NewOrder),
    /// The order whose fills it closes, itself.
    Exit(OrderId, OrderId, NewOrder),
    Refused(OrderId, NewOrder, Refusal),
    Cancel(OrderId),
    /// We heard from the broker.
    Heard(Report),
    /// The account changed by a trade in this name.
    Booked(AccountId, SymId, Booked),
    Paid(AccountId, SymId, Paid),
    Misfit(Fault),
    /// An account stopped its purchases, or a reason for it is over.
    Alert(AccountId, Alert),
}

/// Where a run writes. The engine is compiled apart for each kind, so a run without a logbook pays nothing for it.
pub trait Log {
    /// Why the run cannot go on.
    type Stop;
    fn event(&mut self, e: &Event, names: &[Name]) -> Result<(), Self::Stop>;
    /// All events of a moment were given; after this the run may act on them.
    fn received(&mut self) -> Result<(), Self::Stop>;
    /// Before it takes effect. `now` is the strategies' clock.
    fn did(&mut self, now: Ts, d: &Did, names: &[Name]) -> Result<(), Self::Stop>;
}

/// No logbook.
pub struct NoLog;

impl Log for NoLog {
    type Stop = Infallible;
    fn event(&mut self, _: &Event, _: &[Name]) -> Result<(), Infallible> {
        Ok(())
    }
    fn received(&mut self) -> Result<(), Infallible> {
        Ok(())
    }
    fn did(&mut self, _: Ts, _: &Did, _: &[Name]) -> Result<(), Infallible> {
        Ok(())
    }
}

/// Lines count from 1, the setup's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Broken {
    /// The file could not be read or written.
    File { path: PathBuf, why: String },
    /// Another run is writing it.
    InUse(PathBuf),
    /// The line does not fit its checksum, or is no record.
    Damaged { line: u64 },
    /// The run does not do again what it did.
    Differs { line: u64, on_file: String, now: String },
    /// The run has ended and the file goes on.
    MoreOnFile { line: u64, on_file: String },
    /// A stock on file that this run does not know.
    UnknownName { line: u64, symbol: String },
}

impl fmt::Display for Broken {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Broken::File { path, why } => write!(f, "logbook {}: {why}", path.display()),
            Broken::InUse(path) => write!(f, "logbook {}: another run is writing it", path.display()),
            Broken::Damaged { line } => write!(f, "logbook: line {line} is damaged"),
            Broken::Differs { line, on_file, now } => write!(f, "logbook: line {line} differs, on file [{on_file}], now [{now}]"),
            Broken::MoreOnFile { line, on_file } => write!(f, "logbook: the run has ended, but line {line} goes on with [{on_file}]"),
            Broken::UnknownName { line, symbol } => write!(f, "logbook: line {line} is about {symbol}, which this run does not know"),
        }
    }
}

/// FNV-1a over 64 bits, going on from `sum`. Every changed byte changes it.
fn checksum(sum: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(sum, |h, &b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}
const SUM_BEGINS: u64 = 0xcbf2_9ce4_8422_2325;
/// Hexadecimal digits of a checksum, and the tab.
const SUM_WIDTH: usize = 17;

/// The records on file, one at a time, each checked.
struct Records {
    path: PathBuf,
    from: BufReader<File>,
    sum: u64,
    line: u64,
    buf: Vec<u8>,
}

impl Records {
    fn open(path: &Path) -> Result<Records, Broken> {
        let file = File::open(path).map_err(|e| failed(path, e))?;
        Ok(Records { path: path.into(), from: BufReader::new(file), sum: SUM_BEGINS, line: 0, buf: Vec::new() })
    }

    /// `None` after the last whole line.
    fn next(&mut self) -> Result<Option<&str>, Broken> {
        self.buf.clear();
        self.from.read_until(b'\n', &mut self.buf).map_err(|e| failed(&self.path, e))?;
        if self.buf.pop() != Some(b'\n') {
            return Ok(None);
        }
        self.line += 1;
        let damaged = Broken::Damaged { line: self.line };
        let Some((sum, text)) = self.buf.split_at_checked(SUM_WIDTH) else { return Err(damaged) };
        self.sum = checksum(self.sum, text);
        if sum != format!("{:016x}\t", self.sum).as_bytes() {
            return Err(damaged);
        }
        std::str::from_utf8(text).map(Some).map_err(|_| damaged)
    }
}

fn failed(path: &Path, why: std::io::Error) -> Broken {
    Broken::File { path: path.into(), why: why.to_string() }
}

pub struct Journal {
    path: PathBuf,
    file: BufWriter<File>,
    /// What is on file and not yet done again.
    past: Option<Records>,
    sum: u64,
    line: u64,
    /// The record being made.
    text: String,
}

impl Journal {
    /// Opens the file or begins it. `setup` is what the run follows from beside its events (its config): a file that was begun with another one is refused.
    pub fn open(path: &Path, setup: &str) -> Result<Journal, Broken> {
        let e = |x| failed(path, x);
        let mut file = OpenOptions::new().read(true).append(true).create(true).open(path).map_err(e)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Err(Broken::InUse(path.into())),
            Err(std::fs::TryLockError::Error(x)) => return Err(e(x)),
        }
        let whole = whole_lines(&mut file).map_err(e)?;
        file.set_len(whole).map_err(e)?;
        let past = Some(Records::open(path)?);
        let mut j = Journal { path: path.into(), file: BufWriter::new(file), past, sum: SUM_BEGINS, line: 0, text: String::new() };
        j.text = format!("journal\t1\t{}", setup.escape_debug());
        j.put()?;
        Ok(j)
    }

    /// The run is over and has done everything on file again. What was added is on the disk.
    pub fn finish(&mut self) -> Result<(), Broken> {
        if let Some(past) = &mut self.past {
            if let Some(on_file) = past.next()?.map(String::from) {
                return Err(Broken::MoreOnFile { line: past.line, on_file });
            }
        }
        self.flush()?;
        self.file.get_ref().sync_data().map_err(|e| failed(&self.path, e))
    }

    fn flush(&mut self) -> Result<(), Broken> {
        self.file.flush().map_err(|e| failed(&self.path, e))
    }

    /// The one rule, for the record in `text`.
    fn put(&mut self) -> Result<(), Broken> {
        self.line += 1;
        self.sum = checksum(self.sum, self.text.as_bytes());
        if let Some(past) = &mut self.past {
            match past.next()? {
                Some(on_file) if on_file == self.text => return Ok(()),
                Some(on_file) => return Err(Broken::Differs { line: self.line, on_file: on_file.into(), now: self.text.clone() }),
                None => self.past = None,
            }
        }
        writeln!(self.file, "{:016x}\t{}", self.sum, self.text).map_err(|e| failed(&self.path, e))
    }
}

/// How many bytes the lines that have an end take.
fn whole_lines(file: &mut File) -> std::io::Result<u64> {
    const PIECE: u64 = 4096;
    let mut to = file.seek(SeekFrom::End(0))?;
    let mut buf = Vec::new();
    while to > 0 {
        let from = to.saturating_sub(PIECE);
        buf.clear();
        file.seek(SeekFrom::Start(from))?;
        Read::take(&mut *file, to - from).read_to_end(&mut buf)?;
        if let Some(i) = buf.iter().rposition(|&b| b == b'\n') {
            return Ok(from + i as u64 + 1);
        }
        to = from;
    }
    Ok(0)
}

impl Log for Journal {
    type Stop = Broken;
    fn event(&mut self, e: &Event, names: &[Name]) -> Result<(), Broken> {
        self.text.clear();
        write_event(&mut self.text, e, names).expect("text in memory takes everything");
        self.put()
    }
    fn received(&mut self) -> Result<(), Broken> {
        self.flush()
    }
    fn did(&mut self, now: Ts, d: &Did, names: &[Name]) -> Result<(), Broken> {
        self.text.clear();
        write_did(&mut self.text, now, d, names).expect("text in memory takes everything");
        self.put()?;
        self.flush()
    }
}

fn write_event(t: &mut String, e: &Event, names: &[Name]) -> fmt::Result {
    let (ts, name) = (e.ts(), &names[e.sym() as usize].symbol);
    match e {
        Event::Bar(b) => write!(t, "bar\t{ts}\t{name}\t{}\t{}\t{}\t{}\t{}\t{}", b.open, b.low, b.high, b.close, b.vwap, b.volume),
        Event::Phase { phase, .. } => write!(t, "phase\t{ts}\t{phase:?}"),
        Event::Split { ratio, .. } => write!(t, "split\t{ts}\t{name}\t{ratio}"),
        Event::Dividend { a_share, .. } => write!(t, "dividend\t{ts}\t{name}\t{a_share}"),
        Event::Gone { a_share, .. } => write!(t, "gone\t{ts}\t{name}\t{a_share}"),
        Event::Halt { .. } => write!(t, "halt\t{ts}\t{name}"),
        Event::Resume { .. } => write!(t, "resume\t{ts}\t{name}"),
        Event::Stop { who, why, on, .. } => {
            write!(t, "stop\t{ts}\t{why:?}\t{on}")?;
            who.map_or(Ok(()), |a| write!(t, "\t{}", a.0))
        }
        Event::Quote(q) => write!(t, "quote\t{ts}\t{name}\t{}\t{}\t{}\t{}", q.bid, q.ask, q.bid_size, q.ask_size),
        Event::Trade(x) => write!(t, "trade\t{ts}\t{name}\t{}\t{}\t{}\t{:?}", x.price, x.size, x.off_exchange, x.class),
    }
}

fn write_did(t: &mut String, now: Ts, d: &Did, names: &[Name]) -> fmt::Result {
    let name = |sym: SymId| names.get(sym as usize).map_or("?", |n| &n.symbol);
    let order = |t: &mut String, o: &NewOrder| {
        write!(t, "\t{}\t{:?}\t{}\t", name(o.sym), o.side, o.qty)?;
        match o.kind {
            OrderKind::Market => write!(t, "market"),
            OrderKind::AtClose => write!(t, "at close"),
            OrderKind::Limit { price, ttl } => write!(t, "limit\t{price}\t{ttl}"),
            OrderKind::Till { price, until, hours } => write!(t, "till\t{price}\t{until}\t{hours:?}"),
            OrderKind::Stop { price, until, hours } => write!(t, "stop\t{price}\t{until}\t{hours:?}"),
        }
    };
    match d {
        Did::Order(id, o) => {
            write!(t, "order\t{now}\t{id}")?;
            order(t, o)
        }
        Did::Exit(id, parent, o) => {
            write!(t, "exit\t{now}\t{id}\t{parent}")?;
            order(t, o)
        }
        Did::Refused(id, o, why) => {
            write!(t, "refused\t{now}\t{id}\t{why:?}")?;
            order(t, o)
        }
        Did::Cancel(id) => write!(t, "cancel\t{now}\t{id}"),
        Did::Heard(Report::Fill(f)) => write!(t, "fill\t{now}\t{}\t{}\t{}\t{:?}\t{}\t{}\t{:?}", f.order, f.ts, name(f.sym), f.side, f.qty, f.price, f.role),
        Did::Heard(Report::Done { order, filled, why }) => write!(t, "done\t{now}\t{order}\t{filled}\t{why:?}"),
        Did::Booked(a, sym, b) => write!(
            t, "booked\t{now}\t{}\t{}\t{}\t{:?}\t{}\t{}\t{}", a.0, b.strategy.0, name(*sym), b.side, b.shares.count(), b.price.dollars(), b.fee.dollars()
        ),
        Did::Paid(a, sym, p) => write!(t, "paid\t{now}\t{}\t{}\t{}\t{:?}\t{}\t{}", a.0, p.strategy.0, name(*sym), p.why, p.shares, p.usd.dollars()),
        Did::Alert(a, x) => write!(t, "alert\t{now}\t{}\t{:?}\t{}", a.0, x.why, x.on),
        Did::Misfit(f) => write!(t, "misfit\t{now}\t{}\t{}\t{:?}", f.account.0, f.order, f.why),
    }
}

/// The events on file, then those of a source that begins after them. A source that can give the past again needs none of this: the run compares it with the file.
pub struct Resume<F> {
    past: std::vec::IntoIter<Event>,
    now: F,
}

impl<F: Feed> Resume<F> {
    /// Reads all events of the file into memory (a day of the stocks followed). `now` makes the source from the last of them, `None` for a file that has none.
    pub fn new(path: &Path, names: &[Name], now: impl FnOnce(Option<&Event>) -> F) -> Result<Resume<F>, Broken> {
        let past = if path.exists() { events_on_file(path, names)? } else { Vec::new() };
        let now = now(past.last());
        Ok(Resume { past: past.into_iter(), now })
    }
}

impl<F: Feed> Feed for Resume<F> {
    fn next(&mut self) -> Option<Event> {
        self.past.next().or_else(|| self.now.next())
    }
}

fn events_on_file(path: &Path, names: &[Name]) -> Result<Vec<Event>, Broken> {
    let ids = names.iter().zip(0..).map(|(n, i)| (n.symbol.as_str(), i)).collect();
    let (mut from, mut out) = (Records::open(path)?, Vec::new());
    loop {
        let line = from.line + 1;
        let Some(text) = from.next()? else { return Ok(out) };
        match read_event(text, &ids) {
            Ok(e) => out.extend(e),
            Err(NoEvent::Unreadable) => return Err(Broken::Damaged { line }),
            Err(NoEvent::Unknown(symbol)) => return Err(Broken::UnknownName { line, symbol }),
        }
    }
}

enum NoEvent {
    Unreadable,
    Unknown(String),
}

/// `None`: a record of something done.
fn read_event(text: &str, ids: &std::collections::HashMap<&str, SymId>) -> Result<Option<Event>, NoEvent> {
    let mut words = text.split('\t');
    let kind = words.next().ok_or(NoEvent::Unreadable)?;
    if ["journal", "order", "exit", "refused", "cancel", "fill", "done", "booked", "paid", "misfit", "alert"].contains(&kind) {
        return Ok(None);
    }
    let ts = number(&mut words)?;
    if kind == "phase" {
        let phase = match words.next() {
            Some("Day") => Phase::Day,
            Some("Open") => Phase::Open,
            Some("Close") => Phase::Close,
            Some(_) | None => return Err(NoEvent::Unreadable),
        };
        return Ok(Some(Event::Phase { ts, phase }));
    }
    if kind == "stop" {
        let why = match words.next() {
            Some("ByHand") => Stop::ByHand,
            Some("NoPrices") => Stop::NoPrices,
            Some("BrokerDiffers") => Stop::BrokerDiffers,
            Some("LossLimit") => Stop::LossLimit,
            Some("NoMargin") => Stop::NoMargin,
            Some(_) | None => return Err(NoEvent::Unreadable),
        };
        let on = number(&mut words)?;
        let who = words.next().map(|w| w.parse().map(AccountId).map_err(|_| NoEvent::Unreadable)).transpose()?;
        return Ok(Some(Event::Stop { ts, who, why, on }));
    }
    let symbol = words.next().ok_or(NoEvent::Unreadable)?;
    let sym = *ids.get(symbol).ok_or_else(|| NoEvent::Unknown(symbol.into()))?;
    let w = &mut words;
    let e = match kind {
        "bar" => Event::Bar(Bar { ts, sym, open: number(w)?, low: number(w)?, high: number(w)?, close: number(w)?, vwap: number(w)?, volume: number(w)? }),
        "split" => Event::Split { ts, sym, ratio: number(w)? },
        "dividend" => Event::Dividend { ts, sym, a_share: number(w)? },
        "gone" => Event::Gone { ts, sym, a_share: number(w)? },
        "halt" => Event::Halt { ts, sym },
        "resume" => Event::Resume { ts, sym },
        "quote" => Event::Quote(Quote { ts, sym, bid: number(w)?, ask: number(w)?, bid_size: number(w)?, ask_size: number(w)? }),
        "trade" => {
            let (price, size, off_exchange) = (number(w)?, number(w)?, number(w)?);
            let class = match w.next() {
                Some("Regular") => TradeClass::Regular,
                Some("OddLot") => TradeClass::OddLot,
                Some("Closing") => TradeClass::Closing,
                Some("Late") => TradeClass::Late,
                Some("Special") => TradeClass::Special,
                Some(_) | None => return Err(NoEvent::Unreadable),
            };
            Event::Trade(Trade { ts, sym, price, size, off_exchange, class })
        }
        _ => return Err(NoEvent::Unreadable), // the word comes from a file
    };
    Ok(Some(e))
}

fn number<'a, T: FromStr>(words: &mut impl Iterator<Item = &'a str>) -> Result<T, NoEvent> {
    words.next().and_then(|w| w.parse().ok()).ok_or(NoEvent::Unreadable)
}
