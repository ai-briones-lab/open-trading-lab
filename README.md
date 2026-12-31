# open-trading-lab

Test trading strategies on US stocks and funds, on your own computer: tick by tick on every trade and quote, on minute bars, or on daily prices. Download the bars, run a strategy through an engine that works like a market, and look at every trade on a chart. A trader runs the same strategies live, on a paper account or with real money. Written in Rust, with a small web dashboard.

![The trades of one backtest: sums, gains over time, gains by month and the list](docs/img/trades.png)

*All pictures here show made-up prices (`market demo`), not those of the real funds.*

**The strategies in here are examples.** They come from published papers and textbooks and show how the parts work together. The profitable strategies are kept by the author. If you want some tips, write to [andres@briones.ch](mailto:andres@briones.ch). Nothing here is investment advice.

**New: a trader** for an account at Alpaca (below). It is young: tested against a made-up broker, not yet with orders at the real one. Begin with `shadow` books, which send none.

## What is in it

| Folder | What it does |
|---|---|
| `prices/` | Downloads from [Alpaca](https://alpaca.markets) with your own free key, keeps the data up to date, and builds a daily history of all US stocks, delisted ones included, corrected for splits, dividends, spin-offs and changes of ticker. Also records the whole market during the day, and scans it |
| `engine/` | Runs strategies tick by tick (every trade and quote), on minute bars or on daily prices, with order delays, partial fills, costs, broker's fees and accounts. The same input always gives the same result |
| `trader/` | Runs the strategies live at Alpaca: every minute prices, decisions, orders, limits on losses, and a record of everything |
| `dash/` | Shows the trades of your backtests, with filters and charts, and the books of a running trader, on `127.0.0.1` |
| `examples/` | Four strategies with their settings and results |

## Try it without a key

You need a current [Rust](https://rustup.rs) (tested with 1.100) and Node 22.12 or later for the dashboard.

```sh
git clone https://github.com/ai-briones-lab/open-trading-lab && cd open-trading-lab
cargo build --release
(cd dash/web && npm ci && npm run build)

export TRADING_LAB_DATA=$HOME/trading-demo
target/release/market demo --data $TRADING_LAB_DATA       # ten years of made-up prices, about 120 MB
for s in qqq_range spy_trend iwm_dip; do
  target/release/ideas --config examples/$s.json --out $TRADING_LAB_DATA/derived/engine_runs/$s
done
target/release/history build --data $TRADING_LAB_DATA --out $TRADING_LAB_DATA/derived/daily
target/release/tl-dash --web dash/web/dist --runs examples/runs.json --reports examples
```

Then open <http://127.0.0.1:5188>. The made-up prices are random, so a strategy that earns something on them has only been lucky.

## With real prices

Open a free account at Alpaca (a paper account is enough) and put its keys in a file outside the repository:

```sh
APCA_API_KEY_ID=...
APCA_API_SECRET_KEY=...
```

```sh
export TRADING_LAB_DATA=$HOME/trading-data                # another folder than the made-up prices
target/release/market start --data $TRADING_LAB_DATA --env ~/alpaca.env --tickers SPY,QQQ,IWM --daily yes
target/release/history build --data $TRADING_LAB_DATA --out $TRADING_LAB_DATA/derived/daily
target/release/largest --config examples/top100.json --out $TRADING_LAB_DATA/derived/engine_runs/top100
```

- **Time and space.** The free plan allows 200 requests a minute. Expect ten minutes for a few tickers, and roughly an hour more for `--daily yes`, the daily bars since 2016 of every stock there was, delisted ones too (about 1 GB, the history 0.7 GB more). The minute bars of *all* stocks are another matter: more than 100 GB and days of downloading.
- **Interrupted?** Run the same command again. More tickers later: `market start` with the new ones.
- **Keep it up to date** with `market nightly --data $TRADING_LAB_DATA --env ~/alpaca.env`, after the close.
- **The history** takes about a minute to build and 3 GB of memory. It ends with a list of tests. From Alpaca's data alone two of them fail, with some 80 stocks each that need a look by hand; the program then ends with code 2, and the files are written all the same. Compared with a history that was corrected by hand with SEC filings, it had 96% of the days and the same daily return on 99.98% of these. Your own corrections go into CSV files (`--entries DIR`, described in `prices/src/hand.rs`), each line with its source.

### Why no prices are included

The prices are not ours to pass on, so everyone downloads them with a key of their own.

## The examples

2016 to 2025, real prices. Costs are for each purchase and each sale. These tests on bars sort ideas, they are no proof.

| Example | Trades | Average gain, no costs | at 0.01% | at 0.02% |
|---|---|---|---|---|
| [QQQ Range](examples/strategies/qqq-range.md): goes along when a day moves more than usual | 2,130 | +0.058% | +0.038% | +0.018% |
| [SPY Trend](examples/strategies/spy-trend.md): on the side of the day's average price | 43,275 | +0.002% | -0.018% | -0.038% |
| [IWM Dip](examples/strategies/iwm-dip.md): bets that a quick move turns back | 3,072 | +0.021% | +0.001% | -0.019% |

QQQ Range earned less than QQQ itself, and a few big days make its result.

| [The 100 largest](examples/strategies/top-100.md), equal parts, chosen anew every month | A year | Deepest fall |
|---|---|---|
| The strategy | 13.8% | -32.2% |
| SPY, dividends reinvested | 15.3% | -33.8% |

![A trade on the chart, with its purchase and sale](docs/img/chart.png)

## Your own strategy

1. Copy `engine/src/vwap_trend.rs`, the shortest example: a strategy gets each bar or tick as it becomes known and answers with orders. It cannot see what comes later.
2. Name it in `engine/src/lib.rs` and in `engine/src/bin/ideas.rs`.
3. Write a config like `examples/spy_trend.json`: tickers, days, costs, and as many variants as you like in one run.
4. Add the run to `examples/runs.json`, and it is in the dashboard.

**2026 is locked.** The engine refuses days from 1 January 2026 on, and the dashboard leaves them out. Develop on the years before, and test a finished strategy once on days you have never looked at. When you are ready, change `HOLDOUT_FROM` in `engine/src/replay.rs` and `KEPT_BACK` in `dash/src/trades.rs`.

## Backtests tick by tick

Minute bars hide what happens inside the minute. The engine can also replay every trade and every quote of a day in the order they happened, as if they arrived live:

- **Delays.** Your strategy sees a trade or quote a little later than it happened, and its order needs time to reach the market. You set each delay.
- **Real bid and ask.** A market order buys at the ask and sells at the bid, up to the size on offer. The rest waits for the next quotes or is cancelled, as you choose.
- **Limit orders** rest until real trades fill them. Nobody can know the place in the queue, so there are several fill rules, from strict to generous, to compare.
- **Trading halts** stop the fills.
- **Not modelled:** the market's reaction to your order, and offers beyond the best price.

`tl-engine run --data DIR --out DIR` replays the days you hold and writes orders, fills and a summary. As it comes, it runs a small built-in strategy that only shows the mechanics; put your own in its place in `pulse_lanes` (`engine/src/batch.rs`). It answers to `on_trade` and `on_quote`.

**You bring the ticks.** `market` downloads bars only, and the four examples run on minute bars or daily prices. The files the tick engine reads are described in `engine/src/replay.rs`, the exact rules of time and fills in `engine/src/engine.rs`.

## Trading live

`tl-trader` asks the same strategy objects that the engine tests what they want, every minute of the session, and brings each **book** (a strategy with its own tickers and money) there. The books and the account are in one file, see `examples/trader.json`.

```sh
target/release/tl-trader check --setup examples/trader.json --keys ~/alpaca.env          # account, hours, prices; sends nothing
target/release/tl-trader run --setup examples/trader.json --keys ~/alpaca.env --folder ~/trader
target/release/tl-trader status --folder ~/trader                                        # in another terminal
target/release/tl-trader pause --folder ~/trader --book qqqrange                         # also resume, sell
```

**In the dashboard:** start `tl-dash` with `--trader ~/trader` as well, and the page Live shows the books, what they hold, their round trips and alerts. With `--commands on` it also has buttons to pause, resume and sell. It then takes commands from its own page only, opened as `127.0.0.1` or `localhost`; there is no login, so everybody who uses that computer can press them.

- **Orders.** `"orders": "shadow"` fills every order in the record at the price quoted at that moment and sends nothing. `"broker"` sends it to the account of the setup.
- **Real money** needs `"account": {"real": {"number": "..."}}` with the number of your account, and `--real-money` at the start. You can lose it all, also through an error in this program.
- **Limits** of a book, changed under `"limits"`: `most_held` (1 = what the book is worth), `daily_loss_percent` (3: then it is sold out and paused), `orders_a_day` (200).
- **Record.** Everything is written to `record.jsonl` before it is acted on, and what is held follows from that file, so the program can be stopped and started at any moment. When the broker holds something else than the books, nothing new is opened in that stock.
- **Prices.** With Alpaca's free plan the last 16 minutes come from one exchange alone (`"prices": "free"`); with the paid plan from all (`"paid"`).
- **Only for the day.** Orders go to the market, and everything is given back two minutes before the close. While the program is not running, nothing protects what is held.

A strategy of your own needs `on_position` (what is really held) and a line in `Rule` (`trader/src/calls.rs`).

## Recording and scanning the whole market

`record` keeps what cannot be downloaded later, or not as it was known then: the minute bars of all stocks as they arrive, trading halts (New York's list), the stocks that Alpaca trades and lends, the shares to borrow at Interactive Brokers with their fee (a public list), and Alpaca's news. `scan` looks for stocks that move, minute by minute, with rules of your own; the recorder does it while it records.

```sh
target/release/record check --keys ~/alpaca.env                    # asks each list once, stores nothing
target/release/record run --data $TRADING_LAB_DATA --out ~/recorded --keys ~/alpaca.env --rules examples/scanner.json --delay 16 --per-minute 60
target/release/scan day --data $TRADING_LAB_DATA --recorded ~/recorded --rules examples/scanner.json --day 2026-12-30 --out finds.csv
target/release/scan years --data $TRADING_LAB_DATA --rules examples/scanner.json --from 2025-01-02 --to 2025-12-31 --out finds.csv
```

- They need the daily bars and the history (`market start --daily yes`, `history build`), kept up to date every night. `scan years` also needs the minute bars of the stocks it is to look at.
- `--delay` is 16 minutes on Alpaca's free plan, 0 on the paid one. The scanner sees a minute when it is over and nothing of what comes later, live as on past days.
- **The rules** in `examples/scanner.json` are made up, to show the form: a range of prices, how far above yesterday's close, how many shares. Whether what they find is worth trading is for you to test.

## Tests

```sh
cargo test --release
(cd dash/web && npm test)
```

## License

GPL-3.0. See [LICENSE](LICENSE).
