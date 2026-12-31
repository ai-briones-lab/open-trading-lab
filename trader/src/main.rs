//! `tl-trader run --setup FILE --folder DIR [--keys FILE] [--real-money]`: trades until it is stopped. All that happens is written to `DIR/record.jsonl`.
//!   Real money needs both the account's number in the setup and `--real-money`.
//! `tl-trader check --setup FILE [--keys FILE] [--real-money]`: asks for the account, the hours, prices and quotes once. Writes nothing and sends no order.
//! `tl-trader status --folder DIR`: what the books hold, have earned and were alerted about.
//! `tl-trader pause|resume|sell --folder DIR [--book NAME]`: a command to the running program, for one book or all. `sell` pauses too.
//!
//! The keys come from `APCA_API_KEY_ID` and `APCA_API_SECRET_KEY`, in the environment or a file of such lines.
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use tl_engine::types::{Ts, MINUTE};
use tl_trader::alpaca::{Alpaca, Https};
use tl_trader::bars::Prices;
use tl_trader::commands::{give, Command};
use tl_trader::gateway::Gateway;
use tl_trader::names::BookId;
use tl_trader::record::{read, Record};
use tl_trader::setup::{Setup, Which};
use tl_trader::status::status;
use tl_trader::times::text;
use tl_trader::trader::Trader;
use tl_trader::Res;

const USE: &str = "tl-trader run --setup FILE --folder DIR [--keys FILE] [--real-money]
tl-trader check --setup FILE [--keys FILE] [--real-money]
tl-trader status --folder DIR
tl-trader pause|resume|sell --folder DIR [--book NAME]";

fn now() -> Ts {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as Ts)
}

struct Args {
    named: BTreeMap<String, String>,
    real_money: bool,
}

impl Args {
    fn read(words: &[String], known: &[&str]) -> Res<Args> {
        let (mut named, mut real_money) = (BTreeMap::new(), false);
        let mut words = words.iter();
        while let Some(w) = words.next() {
            if w == "--real-money" && known.contains(&"--setup") {
                real_money = true;
            } else if known.contains(&w.as_str()) {
                named.insert(w.clone(), words.next().ok_or(USE)?.clone());
            } else {
                return Err(format!("{w}: not known here\n{USE}"));
            }
        }
        Ok(Args { named, real_money })
    }
    fn path(&self, name: &str) -> Res<PathBuf> {
        self.named.get(name).map(PathBuf::from).ok_or_else(|| format!("{name} is missing\n{USE}"))
    }
    fn setup(&self) -> Res<(Setup, Alpaca<Https>)> {
        let setup = Setup::read(&self.path("--setup")?)?;
        let real = matches!(setup.account, Which::Real { .. });
        if real != self.real_money {
            return Err(if real { "the setup is for real money: say --real-money too" } else { "--real-money, but the setup is for a paper account" }.into());
        }
        let keys = self.named.get("--keys").map(PathBuf::from);
        Ok((setup, Alpaca::new(Https::new(keys.as_deref())?, real)))
    }
}

fn run(a: &Args) -> Res<()> {
    let (setup, alpaca) = a.setup()?;
    let folder = a.path("--folder")?;
    std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let record = Record::open(&folder.join("record.jsonl"))?;
    let mut t = Trader::start(setup, record, &alpaca, &alpaca, folder.join("commands"), now())?;
    println!("{} started on {}", text(now()), t.record().state().on.as_deref().unwrap_or(""));
    loop {
        let wait = t.pass(now())?;
        std::thread::sleep(wait);
    }
}

fn check(a: &Args) -> Res<()> {
    let (setup, alpaca) = a.setup()?;
    let (account, hours) = (alpaca.account()?, alpaca.hours()?);
    println!("account {}: worth ${:.2}, {}", account.number, account.said.worth.dollars(), if account.may_trade { "may trade" } else { "may NOT trade" });
    println!("holds {:?}", alpaca.positions()?);
    println!("market {}, next opening {}, next close {}", if hours.open { "open" } else { "closed" }, text(hours.opens), text(hours.closes));
    let mut prices = Prices::new(setup.prices, setup.tickers());
    let minute = now() - now().rem_euclid(MINUTE);
    let errors = prices.update(&alpaca, minute);
    for t in setup.tickers() {
        println!("{t}: {} events, last {:?}, quote {:?}", prices.events(&t).len(), prices.last(&t), alpaca.offer(&t.as_str().into()));
    }
    if errors.is_empty() { Ok(()) } else { Err(format!("prices: {errors:?}")) }
}

fn main() -> Res<()> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let (what, rest) = words.split_first().ok_or(USE)?;
    let command = |c: fn(Option<BookId>) -> Command| {
        let a = Args::read(rest, &["--folder", "--book"])?;
        give(&a.path("--folder")?.join("commands"), &c(a.named.get("--book").map(|b| BookId(b.clone()))))?;
        println!("given; the running program carries it out within seconds (`status` shows it)");
        Ok(())
    };
    match what.as_str() {
        "run" => run(&Args::read(rest, &["--setup", "--folder", "--keys"])?),
        "check" => check(&Args::read(rest, &["--setup", "--keys"])?),
        "status" => {
            print!("{}", status(&read(&Args::read(rest, &["--folder"])?.path("--folder")?.join("record.jsonl"))?, now()));
            Ok(())
        }
        "pause" => command(Command::Pause),
        "resume" => command(Command::Resume),
        "sell" => command(Command::Sell),
        _ => Err(USE.into()),
    }
}
