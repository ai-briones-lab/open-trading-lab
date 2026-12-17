# trading-lab

Research and paper trading of systematic US equity strategies on the [Alpaca](https://alpaca.markets) API:
a market data store, two backtesters, example strategies, and a live platform that runs
several strategies as separate books in one paper account, with a dashboard.

![Overview: account, books, positions, orders and trades](docs/img/overview.png)

*The screenshots show demo data: `trading_lab.live.demo` simulates the three example books on real
1-minute bars over a chosen three-week window. They are not a track record.*

**Status.** Paper trading only. Nothing here is investment advice, and the strategies in
`strategies/` are examples of published rules, kept to show how the parts fit together, not because they
earn money.

## What is in it

| Part | Where | What it does |
|---|---|---|
| Data | `trading_lab.bars`, `market`, `reference`, `events`, `external`, `fundamentals` | Alpaca bars to Parquet (1-minute and daily, whole market), corporate actions, a securities table, index membership history, SEC company facts, factor and VIX series |
| Panels | `trading_lab.panel`, `intraday_panel` | Adjusted daily panel with delisting returns and index membership; 5-minute intraday panel |
| Backtests | `trading_lab.backtest` | Daily portfolio engine (target weights in, equity and statistics out) and an intraday simulator for strategies that are flat overnight; costs, borrow, reports |
| Tick engine | `engine/` (Rust) | Replays a day of trades and quotes event by event as if it arrived live, with settable feed and order delays and simulated fills up to the size shown; same input, same bytes |
| Strategies | `trading_lab.strategies` | Examples from published rules: buy and hold, 60/40, GTAA, 12-1 momentum, 200-day average, noise-area momentum, VWAP trend, RSI scalp |
| Live | `trading_lab.live` | Books, ledger, order router, risk limits, minute-bar trader, reconciliation against the broker |
| Dashboard | `trading_lab.live.api`, `web/` | FastAPI and a React app: books, charts with fills, execution quality, SQL console, data health, controls |

## Setup

```sh
python3 -m venv .venv && .venv/bin/pip install -e '.[dev,live]'
export TRADING_LAB_DATA=/path/to/data        # market data, outside the repository
export TRADING_LAB_RESULTS=/path/to/results  # backtest reports, outside the repository
export ALPACA_ENV_FILE=/path/to/.env         # holds APCA_API_KEY_ID and APCA_API_SECRET_KEY
.venv/bin/trading-lab account                # checks the keys
.venv/bin/pytest
```

Settings come from the environment, never from the repository. Keys of a paper account on the free
data plan are enough for everything here.

## Market data

```sh
trading-lab bars download --universe universes/starter.txt --timeframe 1Min --start 2016-01
trading-lab bars check    --universe universes/starter.txt --timeframe 1Min --start 2016-01
trading-lab market daily                     # daily bars of every listed symbol
trading-lab market corp-actions              # splits, dividends, mergers, delistings
trading-lab market extend                    # add delisted and OTC symbols found in the corporate actions
trading-lab reference securities             # one row per security, with its history
trading-lab fetch constituents factors vix   # free data from outside Alpaca
```

- Source: Alpaca `/v2/stocks/bars`, SIP feed (the free plan serves SIP history older than 15 minutes).
- Layout: `$TRADING_LAB_DATA/bars/<timeframe>/<adjustment>/<SYMBOL>/<YYYY-MM>.parquet`, one file per
  New York calendar month, UTC timestamps, extended hours included.
- Resumable: finished months are marked complete in the file's metadata and skipped. Rerun the same
  command after an interruption. Requests are spaced to stay under the plan's 200 per minute.
- `check` reports duplicates, impossible OHLC values, trading days without bars and the share of
  regular-session minutes that have a bar.
- `trading_lab.bars.load(data_dir, "SPY", "1Min")` returns a DataFrame indexed by timestamp.
- `trading-lab fetch sec-facts` reads sec.gov, which asks automated clients for a contact: set
  `TRADING_LAB_USER_AGENT` to one. It is sent to that host only.

Caveats: adjusted history changes when a symbol splits or pays a dividend after the download (refetch,
or use `--adjustment raw`); a universe of today's large caps has survivorship bias, which is why the
panels carry delisted symbols and index membership by date.

![Charts: any symbol and timeframe from the Parquet store, with corporate actions](docs/img/charts.png)

## Backtests

```python
from trading_lab import backtest as bt
panel = bt.load_panel("sp500")                     # or "etf"
close = bt.wide(panel, "adj_close")
scores = close.pct_change(252, fill_method=None).loc[bt.month_ends(panel)]
w = bt.top_n(scores, 50, mask=bt.universe_mask(panel))
res = bt.run(w, panel)                             # next-open execution, 5 bp costs, 50 bp borrow
print(bt.summary(res)["metrics"])
```

- A weights row dated *t* may use anything known at the close of *t*; it trades at the next open by
  default. The docstring of `trading_lab.backtest` has the full contract.
- Intraday strategies use `trading_lab.backtest.intraday`: decisions on a bar's close, fills at the
  next bar's open, flat at the close.
- Each strategy is one module with its rules in the docstring:
  `python -m trading_lab.strategies.vwap_trend [--holdout]` writes its report under `$TRADING_LAB_RESULTS`.

Rules used for the research: develop on 2016 to 2022, hold out 2023 onward and run it once per frozen
rule; log every variant tried; report every result at zero, expected and doubled costs.

## Live platform

One broker account, several **books**. A book is a virtual account: a strategy with frozen parameters,
its own capital, positions, orders and limits. The ledger in the database is the record; the broker
only executes, and the two are reconciled every minute.

```sh
export TRADING_LAB_DB_URL='mssql+pymssql://user:password@host:1433/trading_lab'   # or sqlite:///...
trading-lab live init                  # tables, strategies and books from a TOML file
trading-lab live run --dry-run         # print decisions; no orders, no database writes
trading-lab live run                   # the trading loop; sleeps outside the session
trading-lab live status
trading-lab live flatten --book vwapspy
```

- Books are defined in a TOML file (`src/trading_lab/live/books.example.toml`): strategy, symbols,
  mode (`shadow` or `paper`), capital and limits. The example holds three books: noise-area momentum
  on QQQ, VWAP trend on SPY, RSI(14) scalp on IWM.
- The trader builds minute bars, asks each strategy for a target exposure, and the router turns the
  difference into orders. The live strategies call the same functions as the backtests, and
  `tests/test_live_parity.py` checks that both give the same decisions on the same bars.
- Risk, per book: maximum leverage, maximum orders per day, and a daily loss limit that pauses the
  book and closes its position. Every book is flat two minutes before the close.
- Every decision is stored with the inputs behind it, so it can be explained afterwards.
- The base URL defaults to Alpaca's paper endpoint.

![A book: the day's price with the strategy's levels, each check and each fill, and the position below](docs/img/book.png)

![Execution: slippage of each fill against the decision's reference price](docs/img/execution.png)

## Dashboard

```sh
(cd web && npm ci && npm run build)
export TRADING_LAB_DB_URL_API='...'    # may write only the tables `control` and `saved_query`
export TRADING_LAB_DB_URL_RO='...'     # read-only login, used by the SQL console
export TRADING_LAB_API_TOKEN='...'     # optional: required in header X-Token for writes
trading-lab live serve --host 127.0.0.1 --port 5188
```

The dashboard never needs the broker keys. Give it database logins of its own: read-only for the SQL
console, and one that can write the two tables above. Controls (pause, resume, flatten) are queued in
the database and executed by the trader within a minute.

The SQL console runs DuckDB over the Parquet store with the live tables attached, or the live database
directly, read-only. It comes with graded examples.

![SQL console over the Parquet data and the live tables](docs/img/sql.png)

## Layout

```
src/trading_lab/            package (CLI: trading-lab)
engine/                      tick engine in Rust: `cargo test --release`; rules of time and fills in src/engine.rs
src/trading_lab/backtest/   engines, metrics, reports
src/trading_lab/strategies/ one module per strategy
src/trading_lab/live/       books, ledger, router, risk, trader, dashboard API
web/                        dashboard (React, Vite, TypeScript)
universes/                  symbol lists
tests/                      pytest
```

## License

GPL-3.0. See [LICENSE](LICENSE).
