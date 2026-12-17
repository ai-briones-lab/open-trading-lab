"""Shared machinery of the monthly ETF allocation strategies (sixty_forty, gtaa, dual_momentum,
sector_momentum, risk_parity_lite, trend_multi_asset) on the `etf` panel.

Conventions (fixed before any result was seen):
- Decisions at each month's last session (`bt.month_ends`), traded at the next session's open
  (engine default `next_open`). Every month gets a COMPLETE target row (full rebalance).
- Monthly series are the adjusted (total-return) closes at month ends. "12-month return" is
  close(ME_t) / close(ME_{t-12}) - 1; "10-month average" is the mean of the last 10 month-end
  closes, the current one included (Faber); "63-day volatility" is the standard deviation of the
  last 63 daily close-to-close returns, x sqrt(252).
- Common start: every strategy and benchmark has its first row at START (2017-01-31, the first
  month end with 12 months of history), so all are compared on the same days.
- "Cash" is held as BIL (an investable T-bill ETF, so it pays its own fee and trading cost).
- Costs: base 2 bp one way, every run also at 0x and 2x. Borrowing (vol-target leverage) is
  negative cash at the risk-free rate (engine).
- Development span: START .. 2022-12-31. Holdout: 2023-01-01 on, run once per strategy with
  `--final` after the rules are frozen.

Results go to results/etf/<strategy>/ (override the root with TRADING_LAB_RESULTS).
"""

from __future__ import annotations

import datetime as dt
import os
from pathlib import Path

import numpy as np
import pandas as pd

from trading_lab import backtest as bt
from trading_lab.backtest.engine import Result, data_dir

START = pd.Timestamp("2017-01-31")
DEV_END = pd.Timestamp("2022-12-31")
HOLDOUT_START = pd.Timestamp("2023-01-01")
BASE_COST = 2.0
MULTS = (0.0, 1.0, 2.0)
CASH = "BIL"


def results_root() -> Path:
    return Path(os.environ.get("TRADING_LAB_RESULTS", "results")) / "etf"


def panel_file() -> Path:
    return data_dir() / "derived" / "daily" / "etf.parquet"


def panel_mtime() -> str:
    return dt.datetime.fromtimestamp(panel_file().stat().st_mtime, dt.timezone.utc).strftime("%Y-%m-%d %H:%M:%S UTC")


# ---------------------------------------------------------------- signals (all backward-looking)

def closes(panel: pd.DataFrame) -> pd.DataFrame:
    return bt.wide(panel, "adj_close")


def decision_dates(panel: pd.DataFrame, start: pd.Timestamp = START) -> pd.DatetimeIndex:
    """Month ends from `start`, without the last session (nothing to execute on after it)."""
    me = bt.month_ends(panel)
    last = closes(panel).index.max()
    return me[(me >= start) & (me < last)]


def monthly(panel: pd.DataFrame) -> pd.DataFrame:
    """Adjusted closes at every month end of the panel (date x sid)."""
    return closes(panel).loc[bt.month_ends(panel)]


def momentum(panel: pd.DataFrame, months: int) -> pd.DataFrame:
    """Total return over the last `months` month ends (NaN without full history)."""
    m = monthly(panel)
    return m / m.shift(months) - 1


def above_sma(panel: pd.DataFrame, months: int = 10) -> pd.DataFrame:
    """1.0 where the month-end close is above the mean of the last `months` month-end closes, 0.0 below, NaN unknown."""
    m = monthly(panel)
    avg = m.rolling(months, min_periods=months).mean()
    return (m > avg).astype(float).where(avg.notna() & m.notna())


def vol(panel: pd.DataFrame, days: int = 63) -> pd.DataFrame:
    """Annualised volatility of daily close-to-close returns over the last `days` sessions, every session."""
    r = closes(panel).pct_change(fill_method=None)
    return r.rolling(days, min_periods=days).std() * np.sqrt(252)


def static(sids_weights: dict[str, float], panel: pd.DataFrame, start: pd.Timestamp = START,
           rebalance: bool = True) -> pd.DataFrame:
    """Fixed weights: rebalanced at every decision date, or (rebalance=False) one row at start then drift."""
    dates = decision_dates(panel, start) if rebalance else pd.DatetimeIndex([start])
    return pd.DataFrame([sids_weights] * len(dates), index=dates).astype(float)


# ---------------------------------------------------------------- running and logging

def run(w: pd.DataFrame, panel: pd.DataFrame, mult: float = 1.0) -> Result:
    return bt.run(w, panel, cost_bps=BASE_COST * mult, borrow_bps=50.0 * mult)


def worst_year(res: Result, span: str) -> tuple[float, int]:
    y = bt.yearly(res)["strategy"]
    y = y[y.index <= 2022] if span == "dev" else y[y.index >= 2023]
    y = y[y.index >= 2017]
    return float(y.min()), int(y.idxmin())


def dev_line(res: Result) -> dict:
    m = res.metrics(None, DEV_END)
    wy, wyear = worst_year(res, "dev")
    return {"sharpe": m["sharpe"], "cagr": m["cagr"], "max_drawdown": m["max_drawdown"], "vol": m["vol"],
            "turnover": m["turnover_per_year"], "worst_year": wy, "worst_year_at": wyear}


def log_trial(strategy: str, label: str, settings: str, panel: pd.DataFrame, w: pd.DataFrame, note: str = "") -> dict:
    """Run at 0x/1x/2x and append the DEVELOPMENT-span numbers to trials.md. Returns the 1x line."""
    out = results_root() / strategy
    out.mkdir(parents=True, exist_ok=True)
    path = out / "trials.md"
    if not path.exists():
        path.write_text(
            f"# Trials: {strategy}\n\nEvery variant run, in order. Development span {START.date()} to "
            f"{DEV_END.date()} only (holdout runs are marked HOLDOUT). Base cost {BASE_COST:g} bp one way; "
            "Sharpe also at 0x and 2x.\n\n"
            "| # | time | panel mtime | variant | settings | Sharpe 0x | Sharpe 1x | Sharpe 2x | CAGR 1x | max DD 1x "
            "| worst year 1x | turnover/yr | note |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|\n")
    n = sum(1 for line in path.read_text().splitlines() if line.startswith("| ") and line[2:3].isdigit()) + 1
    lines = {m: dev_line(run(w, panel, m)) for m in MULTS}
    d = lines[1.0]
    row = (f"| {n} | {dt.datetime.now():%Y-%m-%d %H:%M} | {panel_mtime()} | {label} | {settings} | "
           f"{lines[0.0]['sharpe']:.2f} | {d['sharpe']:.2f} | {lines[2.0]['sharpe']:.2f} | {d['cagr'] * 100:.1f}% | "
           f"{d['max_drawdown'] * 100:.1f}% | {d['worst_year'] * 100:.1f}% ({d['worst_year_at']}) | "
           f"{d['turnover']:.2f} | {note} |")
    with path.open("a") as f:
        f.write(row + "\n")
    print(row)
    return d


def log_holdout(strategy: str, label: str, table: pd.DataFrame) -> None:
    path = results_root() / strategy / "trials.md"
    h = table.xs("holdout", level="span", axis=1)
    row = (f"| HOLDOUT | {dt.datetime.now():%Y-%m-%d %H:%M} | {panel_mtime()} | {label} | rules frozen | "
           f"{h.loc['sharpe', '0x']:.2f} | {h.loc['sharpe', '1x']:.2f} | {h.loc['sharpe', '2x']:.2f} | "
           f"{h.loc['cagr', '1x'] * 100:.1f}% | {h.loc['max_drawdown', '1x'] * 100:.1f}% | | "
           f"{h.loc['turnover_per_year', '1x']:.2f} | |")
    with path.open("a") as f:
        f.write(row + "\n")


# ---------------------------------------------------------------- yardsticks for every report

def yardsticks(panel: pd.DataFrame) -> dict[str, pd.DataFrame]:
    return {
        "60/40 SPY/AGG": static({"SPY": 0.6, "AGG": 0.4}, panel),
        "SPY buy-and-hold": static({"SPY": 1.0}, panel, rebalance=False),
    }


# ---------------------------------------------------------------- final report

SHOW = ["sharpe", "cagr", "vol", "max_drawdown", "worst_year", "turnover_per_year", "cost_drag_per_year"]
PCT = {"cagr", "vol", "max_drawdown", "worst_year", "cost_drag_per_year", "total_return"}


def md(df: pd.DataFrame, index: bool = True) -> str:
    if index:
        df = df.reset_index()
    head = "| " + " | ".join(map(str, df.columns)) + " |"
    sep = "|" + "---|" * len(df.columns)
    body = ["| " + " | ".join(map(str, r)) + " |" for r in df.itertuples(index=False)]
    return "\n".join([head, sep, *body])


def _fmt(metric: str, v: float) -> str:
    if v is None or (isinstance(v, float) and np.isnan(v)):
        return ""
    return f"{v * 100:.1f}%" if metric in PCT else f"{v:.2f}"


def full_table(w: pd.DataFrame, panel: pd.DataFrame) -> tuple[pd.DataFrame, dict[float, Result]]:
    """metric x (costs, span) for dev and holdout, with worst calendar year; and the results per multiplier."""
    cols, results = {}, {}
    for m in MULTS:
        res = run(w, panel, m)
        results[m] = res
        for span, (a, b) in {"dev": (None, DEV_END), "holdout": (HOLDOUT_START, None)}.items():
            s = res.metrics(a, b)
            s["worst_year"] = worst_year(res, span)[0]
            cols[(f"{m:g}x", span)] = s
    t = pd.DataFrame(cols)
    t.columns.names = ["costs", "span"]
    return t, results


def long_rows(strategy: str, label: str, table: pd.DataFrame) -> pd.DataFrame:
    x = table.loc[SHOW].stack(["costs", "span"], future_stack=True).rename("value").reset_index()
    x = x.rename(columns={"level_0": "metric", "index": "metric"})
    x.insert(0, "variant", label)
    x.insert(0, "strategy", strategy)
    return x


def variant_cost_span(long: pd.DataFrame) -> str:
    t = long[long.metric.isin(["sharpe", "cagr", "vol", "max_drawdown", "worst_year", "turnover_per_year"])].copy()
    t["cell"] = [_fmt(m, v) for m, v in zip(t.metric, t.value)]
    p = t.pivot_table(index=["variant", "costs", "span"], columns="metric", values="cell", aggfunc="first", sort=False)
    p = p[["sharpe", "cagr", "vol", "max_drawdown", "worst_year", "turnover_per_year"]]
    p.columns = ["Sharpe", "CAGR", "vol", "max DD", "worst year", "turnover/yr"]
    return md(p)


def per_year(results: dict[str, Result]) -> pd.DataFrame:
    cols = {k: bt.yearly(r)["strategy"] for k, r in results.items()}
    t = pd.DataFrame(cols)
    t.index = [f"{y}" + (" (to " + str(next(iter(results.values())).equity.index.max().date()) + ")"
                         if y == t.index.max() else "") for y in t.index]
    t.index.name = "year"
    return t


def equity_chart(results: dict[str, Result], path: Path, title: str) -> None:
    import matplotlib
    matplotlib.use("Agg")
    import matplotlib.pyplot as plt
    from matplotlib.ticker import FuncFormatter, LogLocator

    ink, ink2 = "#191919", "#666666"
    series_colors = ["#257de0", "#00b894", "#f2a600", "#ee7fac", "#008a17"]
    fixed = {"60/40 SPY/AGG": "#666666", "SPY buy-and-hold": "#f47230"}
    fig, (a1, a2) = plt.subplots(2, 1, figsize=(11, 7), sharex=True, height_ratios=[3, 1.3])
    k = 0
    for name, res in results.items():
        color = fixed.get(name)
        if color is None:
            color = series_colors[k % len(series_colors)]
            k += 1
        eq = res.equity / res.equity.iloc[0]
        ls = "--" if name in fixed else "-"
        a1.plot(eq.index, eq.to_numpy(), color=color, lw=1.6, ls=ls, label=name)
        a1.annotate(f"{eq.iloc[-1]:.2f}", (eq.index[-1], eq.iloc[-1]), xytext=(4, 0), textcoords="offset points",
                    color=ink, fontsize=8, va="center")
        dd = eq / eq.cummax() - 1
        a2.plot(dd.index, dd.to_numpy() * 100, color=color, lw=1.2, ls=ls)
    a1.set_yscale("log")
    a1.yaxis.set_major_locator(LogLocator(base=10, subs=(1.0, 1.25, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0)))
    a1.yaxis.set_major_formatter(FuncFormatter(lambda v, _: f"{v:g}"))
    a1.yaxis.set_minor_formatter(FuncFormatter(lambda v, _: ""))
    a1.set_ylabel("Growth of 1 (log), net of base cost", color=ink2)
    a1.set_title(title, color=ink, loc="left")
    a1.legend(frameon=False, loc="upper left", fontsize=8)
    a2.set_ylabel("Drawdown %", color=ink2)
    for a in (a1, a2):
        a.axvline(HOLDOUT_START, color="#999999", lw=1, ls=":")
        a.grid(True, color="#e6e6e6", lw=0.6)
        for s in ("top", "right"):
            a.spines[s].set_visible(False)
        for s in ("left", "bottom"):
            a.spines[s].set_color("#bbbbbb")
        a.tick_params(colors=ink2, labelsize=8)
    a1.text(HOLDOUT_START, a1.get_ylim()[1], " holdout", color=ink2, va="top", fontsize=8)
    fig.tight_layout()
    fig.savefig(path, dpi=110)
    plt.close(fig)


def final(strategy: str, title: str, rules: str, variants: dict[str, pd.DataFrame], panel: pd.DataFrame,
          extra: str = "", log: bool = True) -> Path:
    """The single holdout run: all variants + yardsticks at 0x/1x/2x, report.md, metrics.csv, chart, bt.report per variant."""
    out = results_root() / strategy
    out.mkdir(parents=True, exist_ok=True)
    allw = {**variants, **{k: v for k, v in yardsticks(panel).items() if k not in variants}}
    longs, base = [], {}
    for label, w in allw.items():
        table, results = full_table(w, panel)
        base[label] = results[1.0]
        longs.append(long_rows(strategy, label, table))
        if label in variants and log:
            log_holdout(strategy, label, table)
            slug = "".join(ch if ch.isalnum() else "_" for ch in label).strip("_")
            bt.report(results[1.0], out / "variants" / slug, f"{strategy}: {label} (base cost {BASE_COST:g} bp)",
                      notes=f"Panel `etf` (file time {panel_mtime()}). Common start {START.date()}.")
    long = pd.concat(longs, ignore_index=True)
    long["panel_mtime"] = panel_mtime()
    long.to_csv(out / "metrics.csv", index=False)
    equity_chart(base, out / "equity.png", title)
    years = (per_year(base) * 100).round(1)
    years.to_csv(out / "years.csv")
    verdict_file = out / "verdict.md"
    verdict = verdict_file.read_text().strip() if verdict_file.exists() else "(verdict not written yet)"
    text = f"""# {title}

Panel `etf`, file time {panel_mtime()}. Report written {dt.datetime.now():%Y-%m-%d %H:%M} UTC.
Run: `python -m trading_lab.strategies.{strategy} --final`.

## Verdict

{verdict}

## Rules as implemented

{rules.strip()}

Common to all ETF allocation strategies: decided at the last session of each month on adjusted (total-return)
closes, traded at the next session's open, every month a full rebalance to target. First decision {START.date()}
(the first month end with 12 months of history); the yardsticks start on the same day. Cash is held as BIL.
Costs {BASE_COST:g} bp one way at 1x (also 0x, 2x). Development span to {DEV_END.date()}, holdout from
{HOLDOUT_START.date()} (run once, rules frozen; every run is in `trials.md`).
{extra}
![equity](equity.png)

## Variant x cost level x span

Sharpe on excess returns over the risk-free rate; worst year = worst calendar year inside the span
(holdout: 2023 to date, the last year partial).

{variant_cost_span(long)}

## Returns per calendar year (base cost, %)

2017 starts at the close of {START.date()}.

{md(years)}

Single-variant engine reports (metrics incl. factor regressions, equity chart): `variants/*/report.md`.
"""
    path = out / "report.md"
    path.write_text(text)
    print(variant_cost_span(long[long.costs == "1x"]))
    print(md(years))
    return path


def cli(strategy: str, title: str, rules: str, dev_variants, panel_name: str = "etf", argv=None) -> None:
    """`--final`: holdout run and report. `--report`: rewrite the report (e.g. after the verdict or a
    panel rebuild) without logging a new holdout line; only after `--final` was run once.
    Default: log every variant's development span to trials.md.

    dev_variants: callable panel -> list of (label, settings, weights, note).
    """
    import sys
    argv = sys.argv[1:] if argv is None else argv
    panel = bt.load_panel(panel_name)
    vs = dev_variants(panel)
    if "--final" in argv or "--report" in argv:
        log = "--final" in argv
        trials = results_root() / strategy / "trials.md"
        if not log and not (trials.exists() and "| HOLDOUT |" in trials.read_text()):
            raise SystemExit("--report needs a frozen holdout run first: use --final")
        final(strategy, title, rules, {label: w for label, _, w, _ in vs}, panel, log=log)
    else:
        for label, settings, w, note in vs:
            log_trial(strategy, label, settings, panel, w, note)


# ---------------------------------------------------------------- data checks

USED = sorted({"SPY", "AGG", "IEF", "BIL", "EFA", "EEM", "VNQ", "DBC", "TLT", "GLD",
               "XLK", "XLF", "XLE", "XLV", "XLI", "XLY", "XLP", "XLU", "XLB", "XLRE", "XLC"})
KNOWN = {("SPY", 2019): 31.2, ("SPY", 2022): -18.2, ("SPY", 2020): 18.4, ("SPY", 2021): 28.7,
         ("TLT", 2022): -31.2, ("GLD", 2020): 24.8, ("AGG", 2022): -13.0, ("EFA", 2022): -14.4,
         ("EFA", 2019): 22.0, ("SPY", 2018): -4.6}


def year_check(panel: pd.DataFrame) -> pd.DataFrame:
    c = closes(panel)
    y = c.resample("YE").last().pct_change() * 100
    rows = [{"sid": s, "year": yr, "panel %": round(float(y.loc[str(yr), s].iloc[0]), 2), "known %": k,
             "gap (pt)": round(float(y.loc[str(yr), s].iloc[0]) - k, 2)} for (s, yr), k in KNOWN.items()]
    return pd.DataFrame(rows)


def month_end_spikes(panel: pd.DataFrame, sids=USED, threshold: float = 0.01) -> pd.DataFrame:
    """Decision dates where a sid's close looks like a one-day outlier: the move into the close and
    the gap to the next open both exceed `threshold` and point in opposite directions (the close
    reverts at the next open). Also any month-end close more than 4 robust sigmas from the next open."""
    c, o = closes(panel), bt.wide(panel, "adj_open")
    into = c / c.shift(1) - 1
    gap = o.shift(-1) / c - 1          # data check only: looks forward on purpose, never used in a rule
    dates = decision_dates(panel)
    rows = []
    for s in sids:
        g = gap[s].dropna()
        mad = (g - g.median()).abs().median() * 1.4826
        for d in dates:
            a, b = into.at[d, s], gap.at[d, s]
            if np.isnan(a) or np.isnan(b):
                continue
            rev = abs(a) > threshold and abs(b) > threshold and np.sign(a) != np.sign(b)
            z = (b - g.median()) / mad
            if rev or abs(z) > 4:
                rows.append({"date": d.date(), "sid": s, "close-to-close %": round(a * 100, 2),
                             "close to next open %": round(b * 100, 2), "gap z": round(z, 1)})
    return pd.DataFrame(rows)


def spy_vs_minute_bars(panel: pd.DataFrame) -> pd.DataFrame:
    """SPY adjusted close of the `etf` panel against `fixture28` (closes from 1-minute bars), after removing the
    slowly varying adjustment level (21-day rolling median of the ratio): deviation in % on each decision date."""
    try:
        f = bt.load_panel("fixture28")
    except Exception:  # noqa: BLE001
        return pd.DataFrame()
    ce = closes(panel)["SPY"]
    cf = bt.wide(f, "adj_close")["SPY"].reindex(ce.index)
    ratio = ce / cf
    dev = (ratio / ratio.rolling(21, center=True, min_periods=5).median() - 1) * 100
    x = dev.reindex(decision_dates(panel)).dropna()
    return pd.DataFrame({"decision dates compared": [len(x)], "max |deviation| %": [round(x.abs().max(), 3)],
                         "on": [x.abs().idxmax().date()], "dates > 0.25%": [int((x.abs() > 0.25).sum())],
                         "all days > 0.25%": [int((dev.abs() > 0.25).sum())]})


def write_summary() -> Path:
    """SUMMARY.md: one row per strategy variant (base cost), from every strategy's metrics.csv and years.csv."""
    root = results_root()
    order = ["sixty_forty", "gtaa", "dual_momentum", "sector_momentum", "risk_parity_lite", "trend_multi_asset"]
    rows, seen, times = [], set(), set()
    for strat in order:
        f = root / strat / "metrics.csv"
        if not f.exists():
            rows.append({"strategy": strat, "variant": "NOT RUN"})
            continue
        m = pd.read_csv(f)
        times |= set(m["panel_mtime"].unique())
        y = pd.read_csv(root / strat / "years.csv", index_col=0)
        y.index = y.index.astype(str).str[:4]
        m = m[m.costs == "1x"]
        for v in m.variant.unique():
            key = v if v in ("60/40 SPY/AGG", "SPY buy-and-hold") else (strat, v)
            if key in seen:
                continue
            seen.add(key)
            x = m[m.variant == v].set_index(["metric", "span"])["value"]
            rows.append({"strategy": strat if not isinstance(key, str) else "yardstick", "variant": v,
                         **{f"{sp} {lab}": _fmt(k, x.get((k, sp), np.nan))
                            for sp in ("dev", "holdout")
                            for k, lab in (("sharpe", "Sharpe"), ("cagr", "CAGR"), ("max_drawdown", "max DD"),
                                           ("worst_year", "worst yr"))},
                         "2020": f"{y.loc['2020', v]:.1f}%", "2022": f"{y.loc['2022', v]:.1f}%",
                         "turnover/yr dev": _fmt("turnover_per_year", x.get(("turnover_per_year", "dev"), np.nan))})
    t = pd.DataFrame(rows)
    yard = t[t.strategy == "yardstick"]
    t = pd.concat([yard, t[t.strategy != "yardstick"]], ignore_index=True)
    notes_file = root / "summary_notes.md"
    notes = notes_file.read_text().strip() if notes_file.exists() else ""
    text = (f"# ETF allocation strategies: summary\n\nPanel `etf`, file time(s) {', '.join(sorted(times))}. "
            f"Base cost {BASE_COST:g} bp one way. Common start {START.date()} (first decision), development span to "
            f"{DEV_END.date()} (about 6 years), holdout {HOLDOUT_START.date()} to the panel end (about 3.9 years, "
            "run once per strategy with rules frozen). Sharpe on excess returns over the risk-free rate; worst yr = "
            "worst calendar year in the span (the holdout's last year is partial). 2020 and 2022: calendar-year "
            "returns. Rebuild: `python -m trading_lab.strategies.<name> --report`, then "
            "`python -m trading_lab.strategies.etf_alloc --summary`.\n\n" + md(t, index=False) + "\n\n" + notes + "\n")
    path = root / "SUMMARY.md"
    path.write_text(text)
    print(text)
    return path


def main() -> None:
    import sys
    if "--summary" in sys.argv[1:]:
        write_summary()
        return
    panel = bt.load_panel("etf")
    out = results_root()
    out.mkdir(parents=True, exist_ok=True)
    yc = year_check(panel)
    sp = month_end_spikes(panel)
    spy = spy_vs_minute_bars(panel)
    text = (f"# Data check of the `etf` panel (file time {panel_mtime()})\n\n"
            "Run: `python -m trading_lab.strategies.etf_alloc`.\n\n"
            "## Calendar-year total returns against published figures\n\n" + md(yc, index=False) +
            "\n\n## Suspicious closes on decision dates (month ends from 2017-01-31)\n\n"
            "A close is flagged when the move into it and the gap to the next open both exceed 1% in opposite "
            "directions, or when the gap to the next open is more than 4 robust sigmas from that ETF's usual "
            "overnight gap.\n\n" + (md(sp, index=False) if len(sp) else "None.") + "\n"
            "\n## SPY against closes from 1-minute bars (`fixture28`)\n\n" +
            (md(spy, index=False) if len(spy) else "fixture28 not available.") + "\n")
    (out / "data_check.md").write_text(text)
    print(text)


if __name__ == "__main__":
    main()
