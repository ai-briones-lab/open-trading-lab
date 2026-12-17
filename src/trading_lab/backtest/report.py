"""report(result, out_dir, title): report.md and equity.png."""

from __future__ import annotations

from pathlib import Path

import numpy as np
import pandas as pd

from .engine import Result
from .metrics import summary

PCT = {"total_return", "cagr", "vol", "max_drawdown", "cost_drag_per_year", "positive_months", "worst_month",
       "alpha_bench", "ff_alpha", "strategy", "benchmark"}


def _fmt(name: str, v) -> str:
    if v is None or (isinstance(v, float) and np.isnan(v)):
        return ""
    if name in PCT:
        return f"{v * 100:.2f}%"
    if name in ("days", "ff_days"):
        return f"{int(v)}"
    return f"{v:.2f}"


def md_table(df: pd.DataFrame, by_row: bool = True) -> str:
    """Markdown table; values formatted by row name (by_row) or by column name."""
    cols = [str(c) for c in df.columns]
    lines = ["| " + " | ".join([str(df.index.name or "")] + cols) + " |",
             "|" + "---|" * (len(cols) + 1)]
    for idx, row in df.iterrows():
        cells = [_fmt(str(idx) if by_row else str(c), v) for c, v in row.items()]
        lines.append("| " + " | ".join([str(idx)] + cells) + " |")
    return "\n".join(lines)


def _plot(res: Result, path: Path, title: str) -> None:
    import matplotlib
    matplotlib.use("Agg")
    import matplotlib.pyplot as plt

    ink, ink2, blue, orange = "#191919", "#666666", "#257de0", "#f47230"
    eq = res.equity / res.equity.iloc[0]
    fig, (a1, a2) = plt.subplots(2, 1, figsize=(10, 6.5), sharex=True, height_ratios=[3, 1])
    a1.plot(eq.index, eq.to_numpy(), color=blue, lw=1.6, label="Strategy")
    if res.benchmark is not None:
        b = (1 + res.benchmark.fillna(0.0).iloc[1:]).cumprod()
        b = pd.concat([pd.Series([1.0], index=eq.index[:1]), b])
        a1.plot(b.index, b.to_numpy(), color=orange, lw=1.6, label=f"{res.settings.get('benchmark')} buy-and-hold")
        a1.annotate(f"{b.iloc[-1]:.2f}", (b.index[-1], b.iloc[-1]), xytext=(4, 0), textcoords="offset points",
                    color=ink, fontsize=8, va="center")
    a1.annotate(f"{eq.iloc[-1]:.2f}", (eq.index[-1], eq.iloc[-1]), xytext=(4, 0), textcoords="offset points",
                color=ink, fontsize=8, va="center")
    a1.set_yscale("log")
    from matplotlib.ticker import FuncFormatter, LogLocator
    a1.yaxis.set_major_locator(LogLocator(base=10, subs=(1.0, 2.0, 5.0)))
    a1.yaxis.set_major_formatter(FuncFormatter(lambda v, _: f"{v:g}"))
    a1.yaxis.set_minor_formatter(FuncFormatter(lambda v, _: ""))
    a1.set_ylabel("Growth of 1 (log)", color=ink2)
    a1.set_title(title + ("  [OPTIMISTIC: trades at the signal's close]" if res.optimistic else ""), color=ink,
                 loc="left")
    a1.legend(frameon=False, loc="upper left")
    dd = eq / eq.cummax() - 1
    a2.fill_between(dd.index, dd.to_numpy() * 100, 0, color=blue, alpha=0.35, lw=0)
    a2.plot(dd.index, dd.to_numpy() * 100, color=blue, lw=1)
    a2.set_ylabel("Drawdown %", color=ink2)
    for a in (a1, a2):
        a.grid(True, color="#e6e6e6", lw=0.6)
        for s in ("top", "right"):
            a.spines[s].set_visible(False)
        for s in ("left", "bottom"):
            a.spines[s].set_color("#bbbbbb")
        a.tick_params(colors=ink2, labelsize=8)
    fig.tight_layout()
    fig.savefig(path, dpi=120)
    plt.close(fig)


def report(res: Result, out_dir, title: str, notes: str = "") -> Path:
    """Write out_dir/report.md and out_dir/equity.png; returns the path of report.md."""
    out = Path(out_dir)
    out.mkdir(parents=True, exist_ok=True)
    s = summary(res)
    m = s["metrics"]
    m.index.name = "metric"
    yrs = s["years"].copy()
    yrs.index = yrs.index.astype(str)
    settings = "\n".join(f"- {k}: {v}" for k, v in res.settings.items())
    warn = ("\n**OPTIMISTIC: execution='close' trades at the same close the signal was computed from.**\n"
            if res.optimistic else "")
    skipped = ""
    if len(res.skipped):
        skipped = (f"\n## Skipped trades\n\n{len(res.skipped)} targets were not executed "
                   f"(first: {res.skipped.iloc[0].to_dict()}).\n")
    body = f"""# {title}
{warn}
{notes}

![equity](equity.png)

## Metrics

Spans: all; dev = through 2022-12-31; holdout = from 2023-01-01. Annualised with 252 days.
Sharpe is on returns in excess of the risk-free rate; ff_* is a Fama-French 5 factors + momentum
regression of excess returns (alpha annual, t-stat with Newey-West errors).

{md_table(m)}

## Returns per calendar year

{md_table(yrs, by_row=False)}
{skipped}
## Settings

{settings}
"""
    path = out / "report.md"
    path.write_text(body)
    _plot(res, out / "equity.png", title)
    return path
