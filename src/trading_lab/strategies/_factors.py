"""Shared machinery of the cross-sectional factor strategies on the S&P 500 panel
(sp500_equal_weight, momentum_12_1, reversal, low_volatility, factor_combo).

Every strategy is a long-only selection or a long-short portfolio of index members on the decision
date, judged against `sp500_equal_weight` (all members, equal weight, monthly), the benchmark of
every long-only selection. Every factor strategy has its first decision at START (2017-01-31, the
first month end with 12 months of history), so all of them and the benchmark cover the same days.

Results go to `results/factors/<strategy>/`:
  trials.md     every variant run, in order: development span only (base cost) unless marked HOLDOUT;
  metrics.csv   (final run) every metric x span x cost level x variant, plus the reference rows;
  <variant>/report.md   `bt.report` of the variant at base cost (final run);
  report.md     rules, tables, verdict (from verdict.md, written by hand after the final run).

Run a strategy in development mode (dev span only, logged):  python -m trading_lab.strategies.<name>
and once, rules frozen, the final run (holdout too, reports):  python -m trading_lab.strategies.<name> --final
`python -m trading_lab.strategies._factors` writes SUMMARY.md from the strategies' metrics.csv files.
"""

from __future__ import annotations

import datetime as dt
import os
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable

import numpy as np
import pandas as pd
import statsmodels.api as sm

from trading_lab import backtest as bt
from trading_lab.backtest.engine import Result, data_dir
from trading_lab.backtest.metrics import DEV_END, HOLDOUT_START

START = pd.Timestamp("2017-01-31")
BASE_COST = 5.0
MULTS = (0.0, 1.0, 2.0)
RESULTS = Path(os.environ.get("TRADING_LAB_RESULTS", "results")) / "factors"
REFERENCE_ETFS = ("SPY", "MTUM", "USMV", "SPLV", "QUAL", "VLUE")
SPANS = {"dev": (None, DEV_END), "holdout": (HOLDOUT_START, None), "all": (None, None)}


# ---------------------------------------------------------------- data

def panel_path() -> Path:
    return data_dir() / "derived" / "daily" / "sp500.parquet"


def panel_mtime() -> str:
    return dt.datetime.fromtimestamp(panel_path().stat().st_mtime, dt.timezone.utc).strftime("%Y-%m-%d %H:%M:%S UTC")


def members(panel: pd.DataFrame) -> pd.DataFrame:
    """date x sid bool: index member on that date AND has a close that day."""
    return bt.universe_mask(panel) & bt.wide(panel, "adj_close").notna()


def daily_returns(panel: pd.DataFrame) -> pd.DataFrame:
    return bt.wide(panel, "adj_close").pct_change(fill_method=None)


def market_returns(index: pd.DatetimeIndex, symbol: str = "SPY") -> pd.Series:
    """Close-to-close total returns of an ETF from the etf panel, on `index`."""
    etf = bt.load_panel("etf")
    px = bt.wide(etf[etf["sid"] == symbol], "adj_close")[symbol]
    return px.pct_change(fill_method=None).reindex(index)


def month_ends_from(panel: pd.DataFrame, start=START) -> pd.DatetimeIndex:
    me = bt.month_ends(panel)
    return me[me >= pd.Timestamp(start)] if start is not None else me


def week_ends_from(panel: pd.DataFrame, start=START) -> pd.DatetimeIndex:
    we = bt.week_ends(panel)
    return we[we >= pd.Timestamp(start)] if start is not None else we


# ---------------------------------------------------------------- scores -> weights

def quantile_long(scores: pd.DataFrame, q: float, mask: pd.DataFrame | None = None, highest: bool = True) -> pd.DataFrame:
    """Equal weight in the top (or bottom) fraction q of each row's eligible scores (k = floor(count*q), at least 1)."""
    s = scores.astype(float)
    if mask is not None:
        s = s.where(mask.reindex(index=s.index, columns=s.columns).fillna(False).astype(bool))
    count = s.notna().sum(axis=1)
    k = np.maximum(np.floor(count * q), 1).where(count > 0, 0)
    rank = s.rank(axis=1, ascending=not highest, method="first")
    chosen = rank.le(k, axis=0) & s.notna()
    return chosen.astype(float).div(k.replace(0, np.nan), axis=0).fillna(0.0)


def select(scores: pd.DataFrame, kind: str, mask: pd.DataFrame) -> pd.DataFrame:
    """kind: long_q (top quintile), long_d (top decile), ls_q (top minus bottom quintile, 1 long 1 short)."""
    if kind == "long_q":
        return quantile_long(scores, 0.2, mask)
    if kind == "long_d":
        return quantile_long(scores, 0.1, mask)
    if kind == "ls_q":
        return bt.long_short(scores, 0.2, mask, leg=1.0)
    raise ValueError(f"unknown kind {kind!r}")


def rolling_at(ret: pd.DataFrame, dates: pd.DatetimeIndex, n: int = 252, min_periods: int = 200,
               market: pd.Series | None = None) -> pd.DataFrame:
    """At each date in `dates`: the volatility (or, with `market`, the beta to it) of each column over the
    last n sessions up to and including that date. NaN with fewer than min_periods valid days."""
    vals = ret.to_numpy(float)
    m = None if market is None else market.reindex(ret.index).to_numpy(float)
    pos = ret.index.get_indexer(dates)
    if (pos < 0).any():
        raise ValueError("dates must be sessions of ret")
    out = np.full((len(dates), ret.shape[1]), np.nan)
    for i, p in enumerate(pos):
        lo = max(0, p - n + 1)
        R = vals[lo:p + 1]
        if m is None:
            valid = ~np.isnan(R)
            cnt = valid.sum(0)
            x = np.where(valid, R, 0.0)
            mean = x.sum(0) / np.maximum(cnt, 1)
            var = ((np.where(valid, R - mean, 0.0)) ** 2).sum(0) / np.maximum(cnt - 1, 1)
            out[i] = np.where(cnt >= min_periods, np.sqrt(var) * np.sqrt(252), np.nan)
        else:
            M = m[lo:p + 1][:, None]
            valid = ~np.isnan(R) & ~np.isnan(M)
            cnt = valid.sum(0)
            y = np.where(valid, R, 0.0)
            x = np.where(valid, M, 0.0)
            c = np.maximum(cnt, 1)
            mx, my = x.sum(0) / c, y.sum(0) / c
            cov = (x * y).sum(0) / c - mx * my
            var = (x * x).sum(0) / c - mx * mx
            with np.errstate(invalid="ignore", divide="ignore"):
                out[i] = np.where((cnt >= min_periods) & (var > 0), cov / var, np.nan)
    return pd.DataFrame(out, index=dates, columns=ret.columns)


def momentum_scores(panel: pd.DataFrame, start=START, lookback: int = 12, skip: int = 1) -> pd.DataFrame:
    """At each month end t: close(month end t-skip) / close(month end t-lookback) - 1 (adjusted closes)."""
    close = bt.wide(panel, "adj_close")
    pm = close.loc[bt.month_ends(panel)]
    s = pm.shift(skip) / pm.shift(lookback) - 1
    return s.loc[s.index >= pd.Timestamp(start)] if start is not None else s


def volatility_scores(panel: pd.DataFrame, dates: pd.DatetimeIndex, n: int = 252) -> pd.DataFrame:
    return rolling_at(daily_returns(panel), dates, n=n)


# ---------------------------------------------------------------- evaluation

@dataclass
class Variant:
    label: str
    settings: str
    weights: Callable[[pd.DataFrame], pd.DataFrame]   # panel -> weights
    kind: str = "long"            # "long" (judged vs equal weight) or "ls"
    execution: str = "next_open"
    mults: tuple = MULTS
    run_kwargs: dict = field(default_factory=dict)


def active_stats(r: pd.Series, bench: pd.Series) -> dict:
    """Annualised mean of the daily difference r - bench, its Newey-West t-stat, tracking error, IR."""
    d = (r - bench.reindex(r.index)).dropna()
    if len(d) < 20:
        return {}
    fit = sm.OLS(d.to_numpy(), np.ones(len(d))).fit(cov_type="HAC", cov_kwds={"maxlags": 5})
    te = d.std() * np.sqrt(252)
    return {"active_ann": d.mean() * 252, "active_t": float(fit.tvalues[0]), "tracking_error": te,
            "active_ir": d.mean() * 252 / te if te > 0 else np.nan}


def stats(res: Result, ew: pd.Series | None) -> pd.DataFrame:
    """metric x span: engine metrics + active vs equal weight + correlation with SPY."""
    cols = {}
    r_all = res.returns.iloc[1:]
    for span, (a, b) in SPANS.items():
        m = bt.metrics(res, a, b)
        r = r_all
        if a is not None:
            r = r[r.index >= a]
        if b is not None:
            r = r[r.index <= b]
        extra = active_stats(r, ew) if ew is not None else {}
        if res.benchmark is not None:
            extra["corr_spy"] = r.corr(res.benchmark.reindex(r.index))
        cols[span] = pd.concat([m, pd.Series(extra, dtype=float)])
    return pd.DataFrame(cols)


def ew_weights(panel: pd.DataFrame, start=START) -> pd.DataFrame:
    """All index members (with a close) on each month end, equal weight."""
    dates = month_ends_from(panel, start)
    a = members(panel).loc[dates].astype(float)
    return a.div(a.sum(axis=1).where(lambda n: n > 0), axis=0).fillna(0.0)


def ew_result(panel: pd.DataFrame, start=START, cost_bps: float = BASE_COST) -> Result:
    return bt.run(ew_weights(panel, start), panel, cost_bps=cost_bps)


def reference_results(start=START) -> dict[str, Result]:
    """Buy-and-hold of SPY and the factor ETFs from the same first decision date."""
    etf = bt.load_panel("etf")
    out = {}
    for sym in REFERENCE_ETFS:
        out[sym] = bt.run(pd.DataFrame({sym: [1.0]}, index=[pd.Timestamp(start)]), etf, cost_bps=BASE_COST)
    return out


def delist_hits(res: Result, panel: pd.DataFrame) -> pd.DataFrame:
    """Positions still held on a sid's last bar when it has a delist_ret."""
    last = panel[panel["delist_ret"].notna()][["sid", "date", "delist_ret"]]
    rows = []
    for sid, d, dr in last.itertuples(index=False):
        if sid in res.positions.columns and d in res.positions.index:
            w = res.positions.at[d, sid]
            if w != 0:
                rows.append(dict(sid=sid, last_date=d.date(), delist_ret=dr, weight=w))
    return pd.DataFrame(rows, columns=["sid", "last_date", "delist_ret", "weight"])


def _long(table: pd.DataFrame, variant: str, costs: str) -> list[dict]:
    return [dict(variant=variant, costs=costs, span=span, metric=metric, value=val)
            for span in table.columns for metric, val in table[span].items()]


def _trials_header(path: Path) -> None:
    if not path.exists():
        path.write_text(
            f"# Trials: {path.parent.name}\n\nEvery variant run, in order. Development span (to 2022-12-31) at base "
            f"cost ({BASE_COST:g} bp one way, 50 bp/yr borrow) unless marked HOLDOUT. Active = annualised mean daily "
            "return minus `sp500_equal_weight` (same days), Newey-West t in brackets.\n\n"
            "| time | panel mtime | variant | settings | exec | span | Sharpe | CAGR | active vs EW (t) | turnover/yr |\n"
            "|---|---|---|---|---|---|---|---|---|---|\n")


def _trial_line(v: Variant, span: str, s: pd.Series, mtime: str) -> str:
    act = f"{s.get('active_ann', np.nan) * 100:+.1f}% ({s.get('active_t', np.nan):.2f})"
    return (f"| {dt.datetime.now():%Y-%m-%d %H:%M} | {mtime} | {v.label} | {v.settings} | {v.execution} | {span} | "
            f"{s['sharpe']:.2f} | {s['cagr'] * 100:.1f}% | {act} | {s['turnover_per_year']:.1f} |")


def evaluate(name: str, variants: list[Variant], final: bool = False, panel: pd.DataFrame | None = None) -> pd.DataFrame:
    """Development mode: base cost, dev span printed and logged. Final: every cost level and span, reports."""
    out = RESULTS / name
    out.mkdir(parents=True, exist_ok=True)
    mtime = panel_mtime()
    panel = bt.load_panel("sp500") if panel is None else panel
    ew = ew_result(panel)
    ew_ret = ew.returns.iloc[1:]
    log = out / "trials.md"
    _trials_header(log)
    rows, notes = [], []
    for v in variants:
        w = v.weights(panel)
        mults = v.mults if final else (1.0,)
        for m in mults:
            res = bt.run(w, panel, execution=v.execution, cost_bps=BASE_COST * m, borrow_bps=50.0 * m, **v.run_kwargs)
            t = stats(res, ew_ret if v.kind == "long" else ew_ret)
            rows += _long(t, v.label, f"{m:g}x")
            if m == 1.0:
                line = _trial_line(v, "dev", t["dev"], mtime)
                if final:
                    line += "\n" + _trial_line(v, "HOLDOUT", t["holdout"], mtime)
                with log.open("a") as f:
                    f.write(line + "\n")
                print(line, flush=True)
                if final:
                    hits = delist_hits(res, panel)
                    sk = res.skipped
                    sk_real = sk[sk["reason"] != "no session after decision"]
                    notes.append(f"- `{v.label}`: {len(sk_real)} targets skipped for lack of a price "
                                 f"(+{len(sk) - len(sk_real)} decided on the last session); delistings held: "
                                 + (", ".join(f"{h.sid} {h.last_date} ret {h.delist_ret:g} w {h.weight:+.4f}"
                                              for h in hits.itertuples()) or "none"))
                    bt.report(res, out / v.label, f"{name} / {v.label}",
                              notes=f"Panel `sp500`, file time {mtime}. {v.settings}. Execution {v.execution}. "
                                    f"Benchmark line: SPY (the yardstick for selections is sp500_equal_weight, see ../report.md).")
    if final:
        rows += _long(stats(ew, ew_ret), "sp500_equal_weight", "1x")
        for sym, r in reference_results().items():
            rows += _long(stats(r, ew_ret), f"{sym} (buy and hold)", "1x")
    long = pd.DataFrame(rows)
    long.insert(0, "panel_mtime", mtime)
    if final:
        long.to_csv(out / "metrics.csv", index=False)
        (out / "run_notes.md").write_text("\n".join(notes) + "\n")
    return long


# ---------------------------------------------------------------- report tables

PCT = {"cagr", "max_drawdown", "vol", "cost_drag_per_year", "total_return", "active_ann", "tracking_error",
       "ff_alpha", "worst_month"}
LONG_COLS = ["cagr", "sharpe", "max_drawdown", "turnover_per_year", "cost_drag_per_year", "active_ann", "active_t",
             "ff_alpha", "ff_alpha_t", "ff_Mkt-RF", "ff_SMB", "ff_HML", "ff_RMW", "ff_CMA", "ff_Mom"]
LS_COLS = ["cagr", "sharpe", "sharpe_t", "max_drawdown", "turnover_per_year", "cost_drag_per_year", "corr_spy",
           "ff_alpha", "ff_alpha_t", "ff_Mkt-RF", "ff_SMB", "ff_HML", "ff_RMW", "ff_CMA", "ff_Mom"]
NAMES = {"cagr": "CAGR", "sharpe": "Sharpe", "sharpe_t": "t(Sharpe)", "max_drawdown": "max DD",
         "turnover_per_year": "turnover/yr", "cost_drag_per_year": "cost drag/yr", "active_ann": "active vs EW",
         "active_t": "t(active)", "ff_alpha": "FF alpha", "ff_alpha_t": "t(FF alpha)", "corr_spy": "corr SPY",
         "ff_Mkt-RF": "Mkt", "ff_SMB": "SMB", "ff_HML": "HML", "ff_RMW": "RMW", "ff_CMA": "CMA", "ff_Mom": "Mom"}


def _cell(metric: str, v) -> str:
    if v is None or pd.isna(v):
        return ""
    return f"{v * 100:.1f}%" if metric in PCT else f"{v:.2f}"


def table(long: pd.DataFrame, variants, cols, costs="1x", spans=("dev", "holdout")) -> str:
    x = long[long["costs"] == costs]
    head = "| variant | span | " + " | ".join(NAMES.get(c, c) for c in cols) + " |\n|" + "---|" * (len(cols) + 2)
    lines = [head]
    for v in variants:
        for span in spans:
            s = x[(x["variant"] == v) & (x["span"] == span)].set_index("metric")["value"]
            if s.empty:
                continue
            lines.append(f"| {v} | {span} | " + " | ".join(_cell(c, s.get(c)) for c in cols) + " |")
    return "\n".join(lines)


def cost_table(long: pd.DataFrame, variants) -> str:
    cols = ["sharpe", "cagr", "active_ann", "active_t", "turnover_per_year", "cost_drag_per_year"]
    head = "| variant | costs | span | " + " | ".join(NAMES.get(c, c) for c in cols) + " |\n|" + "---|" * (len(cols) + 3)
    lines = [head]
    for v in variants:
        for c in ("0x", "1x", "2x"):
            for span in ("dev", "holdout"):
                s = long[(long["variant"] == v) & (long["costs"] == c) & (long["span"] == span)].set_index("metric")["value"]
                if s.empty:
                    continue
                lines.append(f"| {v} | {c} | {span} | " + " | ".join(_cell(k, s.get(k)) for k in cols) + " |")
    return "\n".join(lines)


def write_report(name: str, title: str, rules: str, variants: list[Variant], extra: str = "") -> Path:
    out = RESULTS / name
    long = pd.read_csv(out / "metrics.csv")
    mtime = long["panel_mtime"].iloc[0]
    verdict = (out / "verdict.md").read_text() if (out / "verdict.md").exists() else "_(verdict not written yet)_"
    run_notes = (out / "run_notes.md").read_text() if (out / "run_notes.md").exists() else ""
    longs = [v.label for v in variants if v.kind == "long"]
    lss = [v.label for v in variants if v.kind == "ls"]
    refs = ["sp500_equal_weight"] + [f"{s} (buy and hold)" for s in REFERENCE_ETFS]
    parts = [f"# {title}\n",
             f"Panel `sp500` (S&P 500 members at any time since 2016, membership by date), file time **{mtime}**. "
             f"First decision {START.date()} (month end; weekly variants: first week end after it); dev = to "
             f"{DEV_END.date()}, holdout = from {HOLDOUT_START.date()} (rules frozen before it was run). "
             f"Base cost {BASE_COST:g} bp one way per traded dollar, borrow 50 bp/yr on shorts; next-open execution "
             "unless stated. Fama-French factors end 2026-09-30, so FF loadings of the holdout stop there.\n",
             "## Rules as implemented\n", rules.strip(), "\n", "## Verdict\n", verdict.strip(), "\n"]
    if extra:
        parts += [extra.strip(), "\n"]
    if longs:
        parts += ["## Long-only variants at base cost, beside the benchmarks\n",
                  "Active vs EW = annualised mean of the daily return difference to `sp500_equal_weight` over the same "
                  "days, t with Newey-West errors (5 lags). FF = OLS on FF5 + momentum (engine), alpha annual.\n",
                  table(long, longs + refs, LONG_COLS), "\n"]
    if lss:
        parts += ["## Long-short variants at base cost\n",
                  "Dollar neutral, +1 long / -1 short; short proceeds earn the risk-free rate; Sharpe on excess returns. "
                  "Real borrow costs and availability are not in our data (flat 50 bp/yr assumed).\n",
                  table(long, lss, LS_COLS), "\n"]
    parts += ["## Variant x cost level x span (0x, 1x = 5 bp + 50 bp borrow, 2x)\n",
              cost_table(long, longs + lss), "\n",
              "## Engine notes (base cost runs)\n", run_notes, "\n",
              "## Per-variant reports (equity curves, yearly returns, all metrics)\n",
              "\n".join(f"- [{v}]({v}/report.md)" for v in longs + lss), "\n",
              "All numbers: `metrics.csv`. Every run in order: `trials.md`.\n"]
    path = out / "report.md"
    path.write_text("\n".join(parts))
    return path


def cli(name: str, title: str, rules: str, variants: list[Variant], argv: list[str]) -> None:
    final = "--final" in argv
    report_only = "--report-only" in argv
    if not report_only:
        evaluate(name, variants, final=final)
    if final or report_only:
        print(write_report(name, title, rules, variants))


# ---------------------------------------------------------------- SUMMARY.md

STRATEGY_ORDER = ("momentum_12_1", "reversal", "low_volatility", "factor_combo")


def write_summary() -> Path:
    rows = []
    frames = {}
    for s in STRATEGY_ORDER:
        p = RESULTS / s / "metrics.csv"
        if p.exists():
            frames[s] = pd.read_csv(p)
    if not frames:
        raise SystemExit("no metrics.csv yet")
    ref = next(iter(frames.values()))
    cols = ["sharpe", "cagr", "active_ann", "active_t", "max_drawdown", "turnover_per_year"]
    head = ("| strategy | variant | " + " | ".join(f"dev {NAMES[c]}" for c in cols) + " | "
            + " | ".join(f"holdout {NAMES[c]}" for c in cols) + " |\n|" + "---|" * (2 + 2 * len(cols)))
    lines = [head]

    def row(strategy, variant, df):
        x = df[df["costs"] == "1x"]
        cells = []
        for span in ("dev", "holdout"):
            s = x[(x["variant"] == variant) & (x["span"] == span)].set_index("metric")["value"]
            cells += [_cell(c, s.get(c)) for c in cols]
        return f"| {strategy} | {variant} | " + " | ".join(cells) + " |"

    lines.append(row("benchmark", "sp500_equal_weight", ref))
    lines.append(row("reference", "SPY (buy and hold)", ref))
    for s, df in frames.items():
        for v in df["variant"].unique():
            if v == "sp500_equal_weight" or v.endswith("(buy and hold)"):
                continue
            lines.append(row(s, v, df))
    for sym in REFERENCE_ETFS[1:]:
        lines.append(row("reference", f"{sym} (buy and hold)", ref))
    times = {s: df["panel_mtime"].iloc[0] for s, df in frames.items()}
    body = ["# Factor strategies on the S&P 500 panel: summary\n",
            "Base cost (5 bp one way, 50 bp/yr borrow), next-open execution unless the variant says `close` "
            "(optimistic). First decision 2017-01-31; dev = 2017-02 to 2022-12, holdout = 2023-01 to 2026-12. "
            "Active = annualised mean daily return minus `sp500_equal_weight`, Newey-West t. For long-short rows the "
            "active column compares a dollar-neutral portfolio with a long-only one and means little: read Sharpe.\n",
            "Panel file time per strategy: " + ", ".join(f"{s} {t}" for s, t in times.items()) + "\n",
            "\n".join(lines), "\n",
            "Equal-weight benchmark check against RSP: `sp500_equal_weight/report.md`. Verdicts: each strategy's report.md.\n"]
    path = RESULTS / "SUMMARY.md"
    extra = RESULTS / "summary_notes.md"
    if extra.exists():
        body.append(extra.read_text())
    path.write_text("\n".join(body))
    return path


if __name__ == "__main__":
    print(write_summary())
    sys.exit(0)
