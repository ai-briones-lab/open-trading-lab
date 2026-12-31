//! `record run --data DIR --out DIR --keys FILE --rules FILE --delay MIN --per-minute N [--tell PROGRAM]`: records day after day into a folder of its own, scans it, and never ends.
//!   With `--day D` that day only: it waits for it, and ends an hour after its last minute at the latest. When Alpaca says "too many requests" it ends at once (code 3),
//!   since the programs that trade share the limit.
//!   `--tell`: a program that gets `error` or `info` and a sentence when a source has not answered for some time, and when it does again.
//!   `--halts nyse,nasdaq`: which lists of halts; without it New York's alone. Nasdaq's site refuses programs, and what only it has are halts of preferred shares and units.
//! `record check --keys FILE`: asks for each list once and stores nothing.
//!
//! `--data`: a folder with a history (`market start --daily yes`, `history build --out DATA/derived/daily`), kept up to date by `market nightly`.
//! `--rules`: what the scanner looks for (`tl_engine::scan`, `examples/scanner.json`). `--delay`: 16 on Alpaca's free plan, 0 on the paid one.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tl_engine::calendar::{read_sessions, Day, Session, EARLY, LATE};
use tl_engine::types::MINUTE;
use tl_prices::alpaca::{Alpaca, GetError, Host, Source};
use tl_prices::download::{Utc, SECOND};
use tl_prices::files::Store;
use tl_engine::scan::Rule;
use tl_prices::record::before::{compare_closes, highest, read, rules, Reference};
use tl_prices::record::day::{Alert, Outside, Recording};
use tl_prices::record::halts::List;
use tl_prices::record::offers::{assets, loans};
use tl_prices::record::{ftp, news};
use tl_prices::Res;

const USE: &str = "record run --data DIR --out DIR --keys FILE --rules FILE --delay MIN --per-minute N [--halts nyse,nasdaq] [--day D] [--tell PROGRAM]\nrecord check --keys FILE [--halts nyse,nasdaq]";
const HISTORY: &str = "stocks";

fn say(what: &str) {
    println!("{} {what}", Utc::now().text());
}

struct World {
    alpaca: Alpaca,
    web: ureq::Agent,
}

impl Source for World {
    fn get(&self, host: Host, path: &str, query: &[(&str, &str)]) -> Result<String, GetError> {
        self.alpaca.get(host, path, query)
    }
}

impl Outside for World {
    fn halts(&self, list: List) -> Res<String> {
        let e = |x: ureq::Error| x.to_string();
        self.web.get(list.url()).call().map_err(e)?.body_mut().read_to_string().map_err(e)
    }
    fn loans(&self) -> Res<String> {
        let bytes = ftp::fetch("ftp2.interactivebrokers.com", 21, "shortstock", "usa.txt")?;
        // names of companies are in Latin-1, a sign a byte
        Ok(bytes.into_iter().map(char::from).collect())
    }
}

fn open(data: &Path, store: &Store, sessions: &[Session], session: Session, set: &Setting) -> Res<Recording> {
    let day = session.day;
    let mut stocks = read(data, &Reference::read(data, HISTORY)?, &[day], highest(&set.rules))?.remove(0);
    compare_closes(data, sessions, day, &mut stocks)?;
    Recording::open(store, session, &set.rules, &stocks, set.delay, &set.lists)
}

fn sleep_until(t: Utc) {
    std::thread::sleep(Duration::from_nanos((t.0 - Utc::now().0).max(0) as u64));
}

fn world(keys: &Path, per_minute: u32) -> Res<World> {
    let web = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).user_agent("market-recorder/1.0").build().into();
    Ok(World { alpaca: Alpaca::new(Some(keys), per_minute)?.that_yields(), web })
}

const PATIENCE: i64 = 60;

struct Setting {
    rules: Vec<Rule>,
    delay: i64,
    /// This day only.
    only: Option<Day>,
    lists: Vec<List>,
    tell: Option<PathBuf>,
}

/// A program that fails, or hangs, holds up nothing: it is waited for beside the recording.
fn tell(program: Option<&Path>, a: &Alert) {
    say(&a.text);
    let Some(p) = program else { return };
    let mut c = std::process::Command::new(p);
    c.args([if a.silent { "error" } else { "info" }, &a.text]);
    std::thread::spawn(move || match c.status() {
        Ok(s) if s.success() => {}
        Ok(s) => say(&format!("failed: nobody was told: {s}")),
        Err(x) => say(&format!("failed: nobody was told: {x}")),
    });
}

fn lists(text: &str) -> Res<Vec<List>> {
    text.split(',').map(|n| List::ALL.into_iter().find(|l| l.name() == n).ok_or_else(|| format!("no list of halts is called {n}"))).collect()
}

fn run(data: &Path, out: &Path, world: &World, set: &Setting) -> Res<()> {
    let (store, archive) = (Store { data: out.into(), out: out.into() }, Store { data: data.into(), out: out.into() });
    let sessions = read_sessions(&data.join("reference/market_days.csv"))?;
    let end = |s: &Session| s.day.at(LATE) + set.delay * MINUTE;
    loop {
        let next = sessions.iter().find(|s| end(s) > Utc::now().0 && set.only.is_none_or(|d| d == s.day)).copied();
        let session = next.ok_or("no such day to come in the calendar of trading days")?;
        say(&format!("next day: {}", session.day));
        sleep_until(Utc(session.day.at(EARLY)));
        let mut r = open(data, &store, &sessions, session, set)?;
        say(&format!("{} begins", session.day));
        while !r.over() && Utc::now().0 < end(&session) + PATIENCE * MINUTE {
            let t = r.turn(world, &store, Utc::now());
            t.failed.iter().for_each(|x| say(&format!("failed: {x}")));
            t.finds.iter().for_each(|x| say(&format!("found: {}", x.trim())));
            t.alerts.iter().for_each(|a| tell(set.tell.as_deref(), a));
            if world.alpaca.gave_way() {
                return Err(LIMITED.into());
            }
            // a few seconds after the minute, when its bars are there
            sleep_until(Utc((Utc::now().0.div_euclid(MINUTE) + 1) * MINUTE + 5 * SECOND));
        }
        news::update(world, &archive, session.day).iter().for_each(|x| say(&format!("failed: news of {x}")));
        say(&format!("{} is over{}", session.day, if r.over() { "" } else { ", its last minutes never came" }));
        if set.only.is_some() {
            return Ok(());
        }
    }
}

const LIMITED: &str = "too many requests: it gives way to the programs that trade";

fn check(world: &World, lists: &[List]) -> Res<()> {
    let count = |what: &str, r: Res<usize>| say(&format!("{what}: {}", r.map_or_else(|x| x, |n| format!("{n} rows"))));
    let text = world.get(Host::Trading, "/v2/assets", &[("status", "active"), ("asset_class", "us_equity")]).map_err(|x| x.text());
    count("assets", text.and_then(|t| assets(&t)).map(|a| a.len()));
    count("loans", world.loans().and_then(|t| loans(&t)).map(|l| l.1.len()));
    for &list in lists {
        count(list.name(), world.halts(list).and_then(|t| list.parse(&t)).map(|h| h.len()));
    }
    Ok(())
}

fn main() -> std::process::ExitCode {
    let go = || -> Res<()> {
        let mut a = std::env::args().skip(1);
        let what = a.next().ok_or(USE)?;
        let mut set: BTreeMap<String, String> = BTreeMap::new();
        while let Some(k) = a.next() {
            let v = a.next().ok_or_else(|| format!("{k} needs a value"))?;
            set.insert(k, v);
        }
        let take = |k: &str| set.get(k).ok_or_else(|| format!("{k} is missing\n{USE}"));
        let number = |k: &str| take(k)?.parse::<u32>().map_err(|_| format!("{k} is not a number"));
        let halts = lists(set.get("--halts").map_or(List::NewYork.name(), String::as_str))?;
        if what == "check" {
            return check(&world(Path::new(take("--keys")?), 5)?, &halts);
        }
        let (data, out) = (PathBuf::from(take("--data")?), PathBuf::from(take("--out")?));
        match what.as_str() {
            "run" => {
                let only = set.get("--day").map(|d| Day::parse(d)).transpose()?;
                run(&data, &out, &world(Path::new(take("--keys")?), number("--per-minute")?)?, &Setting { rules: rules(Path::new(take("--rules")?))?, delay: number("--delay")?.into(), only, lists: halts, tell: set.get("--tell").map(PathBuf::from) })
            }
            _ => Err(USE.into()),
        }
    };
    match go() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(x) => {
            eprintln!("record: {x}");
            if x == LIMITED { std::process::ExitCode::from(3) } else { std::process::ExitCode::FAILURE }
        }
    }
}
