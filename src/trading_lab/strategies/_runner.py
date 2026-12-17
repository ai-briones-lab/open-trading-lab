"""Run intraday strategy variants on the four ETFs, log trials, write report pieces.

Development runs (default) compute and log the 2016-2022 span only. The holdout
(2023 ->) is computed only when ``holdout=True``, which is meant to be done once
per strategy with the rules frozen.
"""

from __future__ import annotations

import datetime as dt
import os
from pathlib import Path
from typing import Callable

import numpy as np
import pandas as pd

from ..backtest import intraday as ib

SYMBOLS = ("SPY", "QQQ", "IWM", "DIA")
COSTS = (0.0, 1.0, 2.0)
BLUE, ORANGE, GRAY = "#257de0", "#f47230", "#666666"

Rule = Callable[[ib.Session], tuple]  # -> (target, stop, take)


def results_dir(strategy: str) -> Path:
    root = Path(os.environ.get("TRADING_LAB_RESULTS", "results")) / "intraday" / strategy
    root.mkdir(parents=True, exist_ok=True)
    return root


_SESSIONS: dict[str, ib.Session] = {}


def session(symbol: str) -> ib.Session:
    if symbol not in _SESSIONS:
        _SESSIONS[symbol] = ib.load_session(symbol, os.environ.get("TRADING_LAB_DATA", "data"))
    return _SESSIONS[symbol]


def run_variant(rule: Rule, symbols=SYMBOLS, holdout: bool = False):
    """Trades and metrics per symbol. Returns ({symbol: trades}, metrics table)."""
    trades, tables = {}, []
    for sym in symbols:
        s = session(sym)
        target, stop, take = rule(s)
        tr = ib.simulate(s, target, stop, take)
        trades[sym] = tr
        t = ib.evaluate(tr, s.dates, COSTS, holdout=holdout)
        t.insert(0, "symbol", sym)
        tables.append(t)
    return trades, pd.concat(tables, ignore_index=True)


def to_md(t: pd.DataFrame, index: bool = False) -> str:
    """Markdown table without the optional ``tabulate`` dependency."""
    if index:
        t = t.reset_index()
    head = "| " + " | ".join(map(str, t.columns)) + " |"
    sep = "|" + "---|" * len(t.columns)
    body = ["| " + " | ".join(map(str, row)) + " |" for row in t.itertuples(index=False)]
    return "\n".join([head, sep, *body])


def fmt_table(t: pd.DataFrame) -> str:
    cols = ["symbol", "cost_bp", "span", "sharpe", "t_stat", "CAGR", "vol", "max_dd",
            "trades_per_year", "avg_trade_bp", "hit_rate", "days_traded"]
    t = t[[c for c in cols if c in t]].copy()
    pct = ["CAGR", "vol", "max_dd", "hit_rate", "days_traded"]
    for c in t:
        if c in pct:
            t[c] = (100 * t[c]).map(lambda x: f"{x:.1f}%")
        elif c in ("sharpe", "t_stat", "avg_trade_bp"):
            t[c] = t[c].map(lambda x: f"{x:.2f}")
        elif c == "trades_per_year":
            t[c] = t[c].map(lambda x: f"{x:.0f}")
        elif c == "cost_bp":
            t[c] = t[c].map(lambda x: f"{x:g}")
    return to_md(t)


def log_trial(strategy: str, variant: str, settings: str, table: pd.DataFrame, note: str = "") -> None:
    """Append a development-span result to trials.md (numbers at 0/1/2 bp)."""
    path = results_dir(strategy) / "trials.md"
    if not path.exists():
        path.write_text(f"# Trials: {strategy}\n\nEvery variant run, in order. Development span 2016-01-01 to 2022-12-31 only, "
                        "unless marked HOLDOUT.\n\n")
    n = path.read_text().count("\n## ") + 1
    dev = table[table["span"] == "dev"]
    piv = dev.pivot_table(index="symbol", columns="cost_bp", values=["sharpe", "CAGR"], sort=False)
    lines = [f"\n## {n}. {variant}  ({dt.datetime.now():%Y-%m-%d %H:%M})\n", f"Settings: {settings}\n"]
    if note:
        lines.append(f"Note: {note}\n")
    lines.append("| symbol | Sharpe 0bp | Sharpe 1bp | Sharpe 2bp | CAGR 1bp | trades/yr | avg trade 1bp (bp) |")
    lines.append("|---|---|---|---|---|---|---|")
    for sym in dev["symbol"].unique():
        r1 = dev[(dev.symbol == sym) & (dev.cost_bp == 1.0)].iloc[0]
        lines.append(f"| {sym} | {piv.loc[sym, ('sharpe', 0.0)]:.2f} | {piv.loc[sym, ('sharpe', 1.0)]:.2f} | "
                     f"{piv.loc[sym, ('sharpe', 2.0)]:.2f} | {100 * r1.CAGR:.1f}% | {r1.trades_per_year:.0f} | {r1.avg_trade_bp:.2f} |")
    with path.open("a") as f:
        f.write("\n".join(lines) + "\n")


def log_holdout(strategy: str, variant: str, table: pd.DataFrame) -> None:
    path = results_dir(strategy) / "trials.md"
    ho = table[table["span"] == "holdout"]
    lines = [f"\n## HOLDOUT {variant}  ({dt.datetime.now():%Y-%m-%d %H:%M}), rules frozen\n",
             "| symbol | Sharpe 0bp | Sharpe 1bp | Sharpe 2bp | CAGR 1bp |", "|---|---|---|---|---|"]
    for sym in ho["symbol"].unique():
        x = ho[ho.symbol == sym].set_index("cost_bp")
        lines.append(f"| {sym} | {x.loc[0.0, 'sharpe']:.2f} | {x.loc[1.0, 'sharpe']:.2f} | {x.loc[2.0, 'sharpe']:.2f} | "
                     f"{100 * x.loc[1.0, 'CAGR']:.1f}% |")
    with path.open("a") as f:
        f.write("\n".join(lines) + "\n")


def benchmark_table(symbols=SYMBOLS) -> pd.DataFrame:
    rows = []
    for sym in symbols:
        t = ib.buy_and_hold_metrics(session(sym), holdout=True)
        t.insert(0, "symbol", sym)
        rows.append(t)
    return pd.concat(rows, ignore_index=True)


def per_year_table(trades: dict, cost_bp: float = 1.0) -> pd.DataFrame:
    cols = {}
    for sym, tr in trades.items():
        s = session(sym)
        cols[sym] = ib.per_year(ib.daily_returns(tr, s.dates, cost_bp))
        cols[f"{sym} B&H"] = ib.per_year(s.close_to_close())
    return pd.DataFrame(cols)


def equity_chart(trades: dict, path: Path, title: str, cost_bp: float = 1.0) -> None:
    import matplotlib

    matplotlib.use("Agg")
    import matplotlib.pyplot as plt

    fig, axes = plt.subplots(2, 2, figsize=(12, 8), sharex=True)
    for ax, (sym, tr) in zip(axes.flat, trades.items()):
        s = session(sym)
        strat = (1 + ib.daily_returns(tr, s.dates, cost_bp)).cumprod()
        bh = (1 + s.close_to_close()).cumprod()
        ax.plot(strat.index, strat.values, color=BLUE, lw=1.6, label=f"strategy ({cost_bp:g} bp/side)")
        ax.plot(bh.index, bh.values, color=ORANGE, lw=1.6, label="buy and hold")
        ax.set_yscale("log")
        fmt = matplotlib.ticker.FuncFormatter(lambda y, _: f"{y:g}")
        ax.yaxis.set_major_formatter(fmt)
        ax.yaxis.set_minor_formatter(matplotlib.ticker.NullFormatter())
        ax.yaxis.set_major_locator(matplotlib.ticker.LogLocator(base=10, subs=(0.2, 0.3, 0.5, 0.7, 1.0, 1.5, 2.0, 3.0, 5.0)))
        ax.axvline(pd.Timestamp(ib.HOLDOUT_START), color=GRAY, lw=1, ls="--")
        ax.text(pd.Timestamp(ib.HOLDOUT_START), ax.get_ylim()[1], " holdout", color=GRAY, va="top", fontsize=8)
        ax.set_title(sym, loc="left", fontsize=11)
        ax.grid(True, color="#e6e6e6", lw=0.6)
        for side in ("top", "right"):
            ax.spines[side].set_visible(False)
        ax.annotate(f"{strat.iloc[-1]:.2f}", (strat.index[-1], strat.iloc[-1]), color="#191919", fontsize=8,
                    xytext=(3, 0), textcoords="offset points", va="center")
        ax.annotate(f"{bh.iloc[-1]:.2f}", (bh.index[-1], bh.iloc[-1]), color="#191919", fontsize=8,
                    xytext=(3, 0), textcoords="offset points", va="center")
    axes.flat[0].legend(frameon=False, fontsize=9, loc="upper left")
    fig.suptitle(f"{title}: growth of 1 (log scale), net of costs, vs buy and hold", x=0.01, ha="left")
    fig.tight_layout()
    fig.savefig(path, dpi=110)
    plt.close(fig)


def final_report_pieces(strategy: str, variant: str, rule: Rule, settings: str, chart_name: str):
    """The single holdout run of a frozen variant: log it, return (trades, table)."""
    trades, table = run_variant(rule, holdout=True)
    log_holdout(strategy, f"{variant} [{settings}]", table)
    out = results_dir(strategy)
    table.to_csv(out / f"metrics_{chart_name}.csv", index=False)
    equity_chart(trades, out / f"equity_{chart_name}.png", f"{strategy} / {variant}")
    return trades, table


def regime_check(trades: dict, cost_bp: float = 1.0, years=None) -> pd.DataFrame:
    """Development-span Sharpe by year, per symbol, for robustness reading."""
    rows = {}
    for sym, tr in trades.items():
        d = ib.daily_returns(tr, session(sym).dates, cost_bp)[ib.DEV[0]:ib.DEV[1]]
        rows[sym] = d.groupby(d.index.year).apply(lambda x: x.mean() / x.std() * np.sqrt(252) if x.std() > 0 else np.nan)
    return pd.DataFrame(rows)


def write_report(strategy: str, doc: str, results: list[tuple[str, str, dict, pd.DataFrame]],
                 extra: str = "") -> Path:
    """report.md from the holdout run: rules, tables per variant, per-year returns, charts.

    ``results`` holds (variant, settings, trades, table). The verdict section is
    left as a marker to be written by hand after reading the numbers.
    """
    out = results_dir(strategy)
    parts = [f"# {strategy}: report\n", "## Rules as implemented\n", doc.strip(), "\n",
             "Simulator: `trading_lab.backtest.intraday` (decision on a bar's close fills at the next existing bar's "
             "open; exits at the close of the last regular bar; costs per side in bp of notional; returns are on "
             "equity, cash earns nothing). Development span 2016-01-01 to 2022-12-31, holdout 2023-01-01 to "
             f"{session(SYMBOLS[0]).dates[-1].date()}.\n",
             "## Verdict\n", "VERDICT\n"]
    if extra:
        parts.append(extra)
    bench = benchmark_table()
    parts += ["## Buy and hold (close to close, dividends included)\n", fmt_table(bench), "\n"]
    for variant, settings, trades, table in results:
        parts += [f"## Variant `{variant}`: {settings}\n",
                  "Per symbol x cost level (bp per side) x span:\n", fmt_table(table), "\n",
                  f"Per-year returns at 1 bp per side, against buy and hold:\n",
                  to_md((per_year_table(trades) * 100).round(1).rename_axis("year"), index=True), "\n",
                  f"![equity {variant}](equity_{variant}.png)\n"]
    path = out / "report.md"
    path.write_text("\n".join(parts))
    return path
