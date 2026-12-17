"""Run fast intraday rules on the four index ETFs: trials log, splits, reports.

Development runs (default) compute and log 2016-01-01 to 2022-12-31 only. The
holdout (2023 ->) is computed only by :func:`holdout`, meant to be called once per
strategy with all its variants frozen. Results go to
``$TRADING_LAB_RESULTS/fast_etf/<strategy>/`` (default ``results``).
"""

from __future__ import annotations

import datetime as dt
import os
from functools import lru_cache
from pathlib import Path
from typing import Callable

import numpy as np
import pandas as pd

from ..backtest import fast as F
from ..backtest import intraday as ib
from . import _runner as R

SYMBOLS = ("SPY", "QQQ", "IWM", "DIA")
COSTS = (0.0, 0.5, 1.0, 2.0)
SPANS = {"dev": (pd.Timestamp(ib.DEV[0]), pd.Timestamp(ib.DEV[1])),
         "holdout": (pd.Timestamp(ib.HOLDOUT_START), pd.Timestamp("2100-01-01"))}

Rule = Callable[[ib.Session], F.Decide]


def results_dir(strategy: str) -> Path:
    root = Path(os.environ.get("TRADING_LAB_RESULTS", "results")) / "fast_etf" / strategy
    root.mkdir(parents=True, exist_ok=True)
    return root


session = R.session  # cached sessions shared with the other intraday runner


@lru_cache(maxsize=1)
def vix_prev() -> pd.Series:
    """Previous trading day's VIX close, by date."""
    data = Path(os.environ.get("TRADING_LAB_DATA", "data"))
    v = pd.read_parquet(data / "external" / "cboe" / "VIX.parquet")["close"]
    v.index = pd.DatetimeIndex(v.index).normalize()
    return v


def vix_for(dates: pd.DatetimeIndex) -> pd.Series:
    v = vix_prev()
    # last close strictly before each date
    pos = v.index.searchsorted(dates, side="left") - 1
    out = np.where(pos >= 0, v.to_numpy()[np.clip(pos, 0, None)], np.nan)
    return pd.Series(out, index=dates)


@lru_cache(maxsize=1)
def vix_cuts() -> tuple[float, float]:
    """Tercile cuts of the previous-day VIX over the development span's trading days."""
    d = session("SPY").dates
    d = d[(d >= SPANS["dev"][0]) & (d <= SPANS["dev"][1])]
    q = vix_for(d).quantile([1 / 3, 2 / 3])
    return float(q.iloc[0]), float(q.iloc[1])


def vix_bucket(trades: pd.DataFrame) -> pd.Series:
    lo, hi = vix_cuts()
    v = vix_for(pd.DatetimeIndex(trades["date"])).to_numpy()
    lab = np.where(v <= lo, f"1 VIX<={lo:.1f}", np.where(v <= hi, "2 VIX mid", f"3 VIX>{hi:.1f}"))
    return pd.Series(lab, index=trades.index)


def span_rows(sym: str, tr: pd.DataFrame, span: str) -> dict:
    s = session(sym)
    a, b = SPANS[span]
    row = {"symbol": sym, "span": span, **F.trade_stats(tr, s, a, b), "halftick_bp": F.half_tick_bp(s, a, b)}
    for c in COSTS:
        d = ib.daily_returns(tr, s.dates, c)[a:b]
        m = ib.metrics(d)
        row[f"sharpe_{c:g}"] = m["sharpe"]
        row[f"cagr_{c:g}"] = m["CAGR"]
        row[f"maxdd_{c:g}"] = m["max_dd"]
    return row


def run_variant(rule: Rule, symbols=SYMBOLS, spans_=("dev",)):
    trades, rows = {}, []
    for sym in symbols:
        s = session(sym)
        tr = F.run(s, rule(s))
        trades[sym] = tr
        for sp in spans_:
            rows.append(span_rows(sym, tr, sp))
    return trades, pd.DataFrame(rows)


def fmt(t: pd.DataFrame) -> str:
    t = t.copy()
    for c in t:
        if c.startswith(("cagr", "maxdd")) or c in ("time_in_mkt", "hit_gross", "share"):
            t[c] = (100 * t[c]).map(lambda x: f"{x:.1f}%")
        elif c in ("trades_per_day", "hold_min", "gross_bp", "gross_t", "gross_t_day", "breakeven_bp", "t",
                                         "halftick_bp", "gross_bp_delay1", "t_delay1") \
                or c.startswith("sharpe"):
            t[c] = t[c].map(lambda x: f"{x:.2f}")
    return R.to_md(t)


MAIN_COLS = ["symbol", "span", "trades_per_day", "hold_min", "time_in_mkt", "gross_bp", "gross_t", "gross_t_day",
             "breakeven_bp", "halftick_bp", "sharpe_0", "sharpe_0.5", "sharpe_1", "sharpe_2"]
RISK_COLS = ["symbol", "span"] + [f"{k}_{c:g}" for c in COSTS for k in ("cagr", "maxdd")]


def splits(trades: dict, span: str) -> str:
    a, b = SPANS[span]
    parts = []
    for name, lab in (("time of day (entry)", lambda t, s: F.time_of_day(t, s)),
                      ("previous-day VIX tercile (cuts from the development span)", lambda t, s: vix_bucket(t))):
        rows = []
        for sym, tr in trades.items():
            t = tr[(tr["date"] >= a) & (tr["date"] <= b)]
            if not len(t):
                continue
            bs = F.bucket_stats(t, lab(t, session(sym)))
            bs.insert(0, "symbol", sym)
            rows.append(bs.rename_axis("bucket").reset_index())
        if rows:
            parts.append(f"Gross bp per round trip by {name}, {span}:\n\n" + fmt(pd.concat(rows, ignore_index=True)))
    return "\n\n".join(parts)


def delay_check(rule: Rule, span: str = "dev", symbols=SYMBOLS) -> pd.DataFrame:
    """Gross bp per round trip when every decision is executed one minute later."""
    a, b = SPANS[span]
    rows = []
    for sym in symbols:
        s = session(sym)
        tr = F.run(s, F.delayed(rule(s), 1))
        st = F.trade_stats(tr, s, a, b)
        rows.append({"symbol": sym, "span": span, "trades_per_day": st["trades_per_day"],
                     "gross_bp_delay1": st["gross_bp"], "t_delay1": st["gross_t_day"]})
    return pd.DataFrame(rows)


def log_trial(strategy: str, variant: str, settings: str, table: pd.DataFrame, trades: dict, note: str = "",
              delay: pd.DataFrame | None = None) -> None:
    path = results_dir(strategy) / "trials.md"
    if not path.exists():
        path.write_text(f"# Trials: {strategy}\n\nEvery variant run, in order. Development span 2016-01-01 to "
                        "2022-12-31 only, unless marked HOLDOUT. gross_bp: average gross round trip in bp of "
                        "notional; gross_t per trade, gross_t_day with trades summed per day; break-even = cost per "
                        "side that makes the average round trip zero.\n\n")
    n = path.read_text().count("\n## ") + 1
    lines = [f"\n## {n}. {variant}  ({dt.datetime.now():%Y-%m-%d %H:%M})\n", f"Settings: {settings}\n"]
    if note:
        lines.append(f"Note: {note}\n")
    lines.append(fmt(table[MAIN_COLS]))
    lines.append("")
    lines.append(splits(trades, "dev"))
    if delay is not None:
        lines += ["", "Execution one minute later (check for bounce / next-print effects), dev:", "", fmt(delay)]
    with path.open("a") as f:
        f.write("\n".join(lines) + "\n")


def develop(strategy: str, variants: dict, names=None, note: str = "") -> dict:
    out = {}
    for v in names or variants:
        text, rule = variants[v]
        trades, table = run_variant(rule)
        delay = delay_check(rule)
        log_trial(strategy, v, text, table, trades, note, delay)
        print(f"## {strategy} {v}\n{fmt(table[MAIN_COLS])}\n\n{fmt(delay)}\n")
        out[v] = (trades, table)
    return out


def holdout(strategy: str, doc: str, variants: dict) -> Path:
    """The single holdout run of all frozen variants of one strategy; writes report.md pieces."""
    out = results_dir(strategy)
    parts = [f"# {strategy}: report\n", "## Rules as implemented\n", doc.strip(), "\n",
             "Engine: `trading_lab.backtest.fast` (same execution model as `trading_lab.backtest.intraday`: a decision "
             "on a bar's close fills at the open of the next existing bar; stops and targets on 1-minute high/low, "
             "stop first if both are touched in one bar; flat at the close of the last regular bar; costs per side "
             "in bp of notional; 1x equity, cash earns nothing). Development 2016-01-01 to 2022-12-31, holdout "
             f"2023-01-01 to {session('SPY').dates[-1].date()}.\n",
             "Columns: trades/day; hold_min = average minutes in a trade; time_in_mkt = share of session minutes "
             "with a position; gross_bp = average gross round trip in bp; gross_t = its t-statistic over trades, "
             "gross_t_day = over days (trades of a day summed); breakeven_bp = cost per side at which the average "
             "round trip is zero; sharpe_c = annualised Sharpe at c bp per side.\n",
             "## Verdict\n", "VERDICT\n"]
    log = out / "trials.md"
    summary = []
    for v, (text, rule) in variants.items():
        trades, table = run_variant(rule, spans_=("dev", "holdout"))
        with log.open("a") as f:
            f.write(f"\n## HOLDOUT {v}  ({dt.datetime.now():%Y-%m-%d %H:%M}), rules frozen\n\n"
                    + fmt(table[table.span == "holdout"][MAIN_COLS]) + "\n")
        table.to_csv(out / f"metrics_{v}.csv", index=False)
        delay = pd.concat([delay_check(rule, sp) for sp in ("dev", "holdout")], ignore_index=True)
        R.equity_chart(trades, out / f"equity_{v}.png", f"{strategy} / {v}", cost_bp=1.0)
        parts += [f"## Variant `{v}`: {text}\n", fmt(table[MAIN_COLS]), "\n",
                  "CAGR and max drawdown at each cost (bp per side):\n", fmt(table[RISK_COLS]), "\n",
                  "Execution one minute later (gross; a check for bounce and next-print effects):\n", fmt(delay), "\n",
                  splits(trades, "dev"), "\n", splits(trades, "holdout"), "\n",
                  f"![equity {v}](equity_{v}.png)\n"]
        t2 = table.copy()
        t2.insert(0, "variant", v)
        summary.append(t2)
    pd.concat(summary).to_csv(out / "summary_rows.csv", index=False)
    path = out / "report.md"
    path.write_text("\n".join(parts))
    print(path.read_text())
    return path
