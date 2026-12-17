"""Shared machinery of the single-index timing strategies (rsi2, turn_of_month, overnight_intraday,
vol_managed, sma200): one ETF at a time, judged against buy-and-hold of the same ETF.

Every variant of every strategy is run per symbol at 0x, 1x and 2x the base cost (1 bp), from a
common start date: the 200th session of the symbol (so the 200-day average exists for every rule
and every strategy and its buy-and-hold cover the same days). Results go to
`results/timing/<strategy>/`:
  trials.md      every variant run, in order, with its development-span Sharpe and CAGR only;
  metrics.csv    every metric x span x cost x symbol x variant (also buy-and-hold);
  <variant>/<SYM>/report.md  `bt.report` of the variant at base cost;
  report.md      rules, the symbol x cost x span table, the verdict (from verdict.md, written by hand).
"""

from __future__ import annotations

import datetime as dt
import os
from pathlib import Path
from typing import Callable

import numpy as np
import pandas as pd

from trading_lab import backtest as bt
from trading_lab.backtest.engine import Result
from trading_lab.backtest.report import md_table

SYMBOLS = ("SPY", "QQQ", "IWM", "DIA")
BASE_COST = 1.0
MULTS = (0.0, 1.0, 2.0)
WARMUP = 200
DEV_END = pd.Timestamp("2022-12-31")
RESULTS = Path(os.environ.get("TRADING_LAB_RESULTS", "results")) / "timing"
SHOW = ["cagr", "vol", "sharpe", "sharpe_t", "max_drawdown", "net_exposure", "turnover_per_year",
        "cost_drag_per_year"]


def default_panel() -> str:
    """'etf' when its file exists, else 'fixture28'."""
    p = bt.engine.data_dir() / "derived" / "daily" / "etf.parquet"
    return "etf" if p.exists() else "fixture28"


def closes(panel: pd.DataFrame, symbol: str, column: str = "adj_close") -> pd.Series:
    return bt.wide(panel, column)[symbol].dropna()


def start_date(panel: pd.DataFrame, symbol: str) -> pd.Timestamp:
    """The common first decision date: the symbol's 200th session."""
    return closes(panel, symbol).index[WARMUP - 1]


def changes(target: pd.Series, start: pd.Timestamp, symbol: str) -> pd.DataFrame:
    """Weights frame from a daily target series: the row at `start` and every later row where the target changes.

    Rows where the target is unchanged are dropped, so a held position drifts instead of being
    rebalanced to the same number every day (no needless trades).
    """
    t = target[target.index >= start].fillna(0.0)
    keep = t.ne(t.shift())
    keep.iloc[0] = True
    return t[keep].to_frame(symbol)


def buy_and_hold(panel: pd.DataFrame, symbol: str) -> pd.DataFrame:
    return pd.DataFrame({symbol: [1.0]}, index=[start_date(panel, symbol)])


# A variant: label, a function (panel, symbol, cost_bps) -> Result, and the settings to log.
Runner = Callable[[pd.DataFrame, str, float], Result]


def weights_runner(weights_fn, params: dict | None = None, **run_kwargs) -> Runner:
    params = params or {}

    def go(panel, symbol, cost_bps):
        w = weights_fn(panel, symbol=symbol, **params)
        return bt.run(w, panel, cost_bps=cost_bps, benchmark=symbol, **run_kwargs)
    return go


BH_RUNNER: Runner = lambda panel, symbol, cost_bps: bt.run(  # noqa: E731
    buy_and_hold(panel, symbol), panel, cost_bps=cost_bps, benchmark=symbol)


def evaluate(name: str, variants: list[dict], panel_name: str | None = None, symbols=SYMBOLS,
             final: bool = False) -> pd.DataFrame:
    """Run every variant (and buy-and-hold) per symbol and cost level; log trials; return long metrics.

    variants: [{"label": str, "runner": Runner, "settings": str}]. With final=False only the
    development span is printed and logged; with final=True the per-variant reports are written too.
    """
    panel_name = panel_name or default_panel()
    panel = bt.load_panel(panel_name)
    out = RESULTS / name
    out.mkdir(parents=True, exist_ok=True)
    rows = []
    for v in [{"label": "buy_and_hold", "runner": BH_RUNNER, "settings": "weight 1 from the common start"}] + variants:
        dev_line = []
        for sym in symbols:
            for m in MULTS:
                res = v["runner"](panel, sym, BASE_COST * m)
                table = bt.summary(res)["metrics"]
                for span in table.columns:
                    for metric, val in table[span].items():
                        rows.append(dict(variant=v["label"], symbol=sym, costs=f"{m:g}x", span=span,
                                         metric=metric, value=val))
                if m == 1.0:
                    d = table["dev"]
                    dev_line.append(f"{sym} {d['sharpe']:.2f} / {d['cagr'] * 100:.1f}%")
                    if final and v["label"] != "buy_and_hold":
                        notes = f"Panel `{panel_name}`. Variant `{v['label']}`: {v['settings']}. Benchmark: {sym} itself."
                        bt.report(res, out / v["label"] / sym, f"{name} {v['label']} {sym} ({panel_name})", notes)
        line = (f"| {dt.datetime.now():%Y-%m-%d %H:%M} | {panel_name} | {v['label']} | {v['settings']} | "
                f"{BASE_COST:g} bp | " + "; ".join(dev_line) + " |")
        log = out / "trials.md"
        if not log.exists():
            log.write_text(f"# Trials: {name}\n\nEvery variant run, in order. Development span (to 2022-12-31) only, "
                           "at base cost. Cell: Sharpe / CAGR per symbol.\n\n"
                           "| time | panel | variant | settings | cost | dev Sharpe / CAGR |\n|---|---|---|---|---|---|\n")
        with log.open("a") as f:
            f.write(line + "\n")
        print(line)
    long = pd.DataFrame(rows)
    long.insert(0, "panel", panel_name)
    if final:
        long.to_csv(out / "metrics.csv", index=False)
    return long


def side_by_side(long: pd.DataFrame, costs: str = "1x", spans=("dev", "holdout"),
                 metrics=("sharpe", "cagr", "max_drawdown", "net_exposure", "sharpe_t")) -> pd.DataFrame:
    """Rows (symbol, variant), columns span:metric, at one cost level."""
    x = long[(long["costs"] == costs) & long["span"].isin(spans) & long["metric"].isin(metrics)]
    t = x.pivot_table(index=["symbol", "variant"], columns=["span", "metric"], values="value", sort=False)
    t = t.reindex(columns=pd.MultiIndex.from_product([list(spans), list(metrics)]))
    return t


def fmt_table(t: pd.DataFrame) -> str:
    pct = {"cagr", "max_drawdown", "vol", "cost_drag_per_year", "total_return"}
    cols = [f"{a} {b}" for a, b in t.columns]
    head = "| " + " | ".join(list(t.index.names) + cols) + " |\n|" + "---|" * (len(cols) + len(t.index.names)) + "\n"
    lines = []
    for idx, row in t.iterrows():
        cells = []
        for (span, metric), v in row.items():
            if pd.isna(v):
                cells.append("")
            elif metric in pct:
                cells.append(f"{v * 100:.1f}%")
            else:
                cells.append(f"{v:.2f}")
        idx = idx if isinstance(idx, tuple) else (idx,)
        lines.append("| " + " | ".join([str(i) for i in idx] + cells) + " |")
    return head + "\n".join(lines)


def cost_table(long: pd.DataFrame) -> pd.DataFrame:
    """Rows (symbol, variant, costs), columns span:metric for Sharpe, CAGR, max drawdown."""
    x = long[long["span"].isin(["dev", "holdout"]) & long["metric"].isin(["sharpe", "cagr", "max_drawdown"])]
    t = x.pivot_table(index=["symbol", "variant", "costs"], columns=["span", "metric"], values="value", sort=False)
    return t.reindex(columns=pd.MultiIndex.from_product([["dev", "holdout"], ["sharpe", "cagr", "max_drawdown"]]))


def write_report(name: str, title: str, rules: str, long: pd.DataFrame) -> Path:
    out = RESULTS / name
    verdict = (out / "verdict.md").read_text() if (out / "verdict.md").exists() else "_(verdict not written yet)_"
    panel = long["panel"].iloc[0]
    variants = [v for v in long["variant"].unique() if v != "buy_and_hold"]
    links = "\n".join(f"- `{v}`: " + ", ".join(f"[{s}]({v}/{s}/report.md)" for s in long["symbol"].unique())
                      for v in variants)
    body = f"""# {title}

Panel: `{panel}`. Common start: each symbol's 200th session (2016-10); dev = to 2022-12-31,
holdout = from 2023-01-01. Base cost {BASE_COST:g} bp per traded dollar; cash earns the risk-free rate.
Buy-and-hold of the same ETF over the same days is the yardstick (bought at the next open after the start).

## Rules as implemented

{rules}

## Verdict

{verdict}

## Base cost ({BASE_COST:g} bp): strategy beside buy-and-hold

Sharpe is on excess returns over the risk-free rate; sharpe_t = Sharpe x sqrt(years), the t-statistic of
the mean excess return. net_exposure = average fraction of equity invested.

{fmt_table(side_by_side(long))}

## Symbol x cost level x span (0x, 1x = {BASE_COST:g} bp, 2x)

{fmt_table(cost_table(long))}

## Per-variant reports (base cost, equity curves)

{links}

Every metric, span and cost level: `metrics.csv`. Every run in order: `trials.md`.
"""
    path = out / "report.md"
    path.write_text(body)
    return path


def make_result(returns: pd.Series, exposure: pd.Series, turnover: pd.Series, trading_cost: pd.Series,
                rf: pd.Series, interest: pd.Series, benchmark: pd.Series, settings: dict) -> Result:
    """A Result built from daily returns computed outside the engine, so `bt.summary`/`bt.report` apply."""
    idx = returns.index
    equity = (1 + returns).cumprod()
    prev = equity.shift(1).fillna(1.0)
    try:
        factors = bt.load_factors()
    except FileNotFoundError:
        factors = None
    return Result(
        equity=equity.rename("equity"), returns=returns.rename("returns"),
        positions=exposure.to_frame(settings.get("symbol", "x")),
        turnover=turnover.rename("turnover"),
        costs=pd.DataFrame({"trading": trading_cost * prev, "borrow": 0.0, "interest": interest * prev}, index=idx),
        skipped=pd.DataFrame(columns=["decision_date", "exec_date", "sid", "target", "reason"]),
        settings=settings, optimistic=False, benchmark=benchmark.reindex(idx), rf=rf.reindex(idx), factors=factors,
    )


def rf_daily(index: pd.DatetimeIndex) -> pd.Series:
    f = bt.load_factors()["RF"]
    return f.reindex(f.index.union(index)).ffill().reindex(index).fillna(0.0)


def sma(x: pd.Series, n: int) -> pd.Series:
    return x.rolling(n, min_periods=n).mean()


def wilder_rsi(close: pd.Series, n: int) -> pd.Series:
    """Wilder's RSI: smoothed average gain / loss with alpha = 1/n (uses closes up to each date)."""
    d = close.diff()
    up = d.clip(lower=0).ewm(alpha=1 / n, adjust=False, min_periods=n).mean()
    dn = (-d.clip(upper=0)).ewm(alpha=1 / n, adjust=False, min_periods=n).mean()
    rs = up / dn
    rsi = 100 - 100 / (1 + rs)
    return rsi.where(dn > 0, 100.0).where(up.notna())


STRATEGIES = ("rsi2", "turn_of_month", "overnight_intraday", "vol_managed", "sma200")


def summary_table(costs: str = "1x") -> pd.DataFrame:
    """One row per (symbol, strategy variant) plus buy-and-hold, from each strategy's metrics.csv."""
    frames = []
    for name in STRATEGIES:
        f = RESULTS / name / "metrics.csv"
        if f.exists():
            d = pd.read_csv(f)
            d["strategy"] = np.where(d["variant"] == "buy_and_hold", "buy_and_hold", name + ":" + d["variant"])
            frames.append(d)
    d = pd.concat(frames)
    d = d.drop_duplicates(["strategy", "symbol", "costs", "span", "metric"])
    d = d[(d["costs"] == costs) & d["span"].isin(["dev", "holdout"])
          & d["metric"].isin(["sharpe", "cagr", "max_drawdown", "net_exposure", "sharpe_t"])]
    t = d.pivot_table(index=["symbol", "strategy"], columns=["span", "metric"], values="value", sort=False)
    t = t.reindex(columns=pd.MultiIndex.from_product([["dev", "holdout"],
                                                      ["sharpe", "sharpe_t", "cagr", "max_drawdown", "net_exposure"]]))
    order = {s: i for i, s in enumerate(SYMBOLS)}
    t = t.sort_index(key=lambda ix: ix.map(lambda v: order.get(v, -1) if v in order else (0 if v == "buy_and_hold" else 1)))
    return t, sorted(d["panel"].unique())


def write_summary() -> Path:
    t, panels = summary_table()
    intro = (RESULTS / "summary_notes.md").read_text() if (RESULTS / "summary_notes.md").exists() else ""
    body = f"""# Timing strategies on index ETFs: summary

Panel(s): {", ".join(f"`{p}`" for p in panels)}. Base cost {BASE_COST:g} bp; dev = common start (2016-10) to
2022-12-31, holdout = 2023-01-01 on. Buy-and-hold of the same ETF over the same days is the first row of
each symbol. sharpe_t = t-statistic of the mean excess return. Per-strategy details, cost levels 0x/1x/2x
and equity curves: `<strategy>/report.md`.

{intro}

{fmt_table(t)}
"""
    path = RESULTS / "SUMMARY.md"
    path.write_text(body)
    return path


def cli(name: str, title: str, rules: str, variants: list[dict], argv) -> None:
    """`[--final] [--report-only] [panel]`: dev-only trial run, final run with reports, or report from metrics.csv."""
    panel = next((a for a in argv if not a.startswith("--")), None)
    if "--report-only" in argv:
        long = pd.read_csv(RESULTS / name / "metrics.csv")
    else:
        long = evaluate(name, variants, panel, final="--final" in argv)
        if "--final" not in argv:
            return
    print(write_report(name, title, rules, long))
