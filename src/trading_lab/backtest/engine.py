"""The simulation: target weights in, daily equity out. See the package docstring for the rules."""

from __future__ import annotations

import os
from dataclasses import dataclass, field
from pathlib import Path

import numpy as np
import pandas as pd

EXECUTIONS = ("next_open", "next_close", "close")
TRADING_DAYS = 252


def data_dir() -> Path:
    return Path(os.environ.get("TRADING_LAB_DATA", "data"))


def load_panel(name: str = "sp500") -> pd.DataFrame:
    """Read `<TRADING_LAB_DATA>/derived/daily/<name>.parquet` (sp500, etf, fixture28)."""
    path = data_dir() / "derived" / "daily" / f"{name}.parquet"
    if not path.exists():
        raise FileNotFoundError(f"no panel at {path}")
    return pd.read_parquet(path)


def load_factors() -> pd.DataFrame:
    """Fama-French daily factors (decimals): Mkt-RF SMB HML RMW CMA RF Mom."""
    f = pd.read_parquet(data_dir() / "external" / "fama_french" / "factors_daily.parquet")
    f.index = pd.DatetimeIndex(f.index).as_unit("ns")
    return f


def _check_panel(panel: pd.DataFrame) -> None:
    need = {"date", "sid", "adj_open", "adj_close", "delist_ret"}
    missing = need - set(panel.columns)
    if missing:
        raise ValueError(f"panel lacks columns {sorted(missing)}")


def _grid(panel: pd.DataFrame):
    """Row positions of the panel in the date x sid grid (dates and sids sorted)."""
    d_codes, dates = pd.factorize(panel["date"], sort=True)
    s_codes, sids = pd.factorize(panel["sid"], sort=True)
    dates = pd.DatetimeIndex(dates, name="date").as_unit("ns")
    return d_codes, s_codes, dates, pd.Index(sids, name="sid")


def wide(panel: pd.DataFrame, column: str, _grid_cache=None) -> pd.DataFrame:
    """date x sid matrix of one panel column, over every session date of the panel (NaN where no bar).

    Numeric and bool columns come back as float (bool: 1.0/0.0, NaN where no row).
    """
    d_codes, s_codes, dates, sids = _grid_cache or _grid(panel)
    col = panel[column]
    numeric = pd.api.types.is_numeric_dtype(col) or pd.api.types.is_bool_dtype(col)
    out = np.full((len(dates), len(sids)), np.nan, dtype=float if numeric else object)
    out[d_codes, s_codes] = col.to_numpy(dtype=float if numeric else object)
    return pd.DataFrame(out, index=dates, columns=sids)


def _benchmark_returns(benchmark, panel: pd.DataFrame) -> pd.Series | None:
    """Close-to-close total returns of the benchmark, by date."""
    if benchmark is None:
        return None
    if isinstance(benchmark, pd.Series):
        return benchmark.astype(float)
    sources = [panel]
    for name in ("etf", "fixture28"):
        try:
            sources.append(load_panel(name))
        except FileNotFoundError:
            pass
    for src in sources:
        rows = src[src["sid"] == benchmark]
        if len(rows):
            px = rows.set_index("date")["adj_close"].sort_index()
            px.index = pd.DatetimeIndex(px.index).as_unit("ns")
            return px.pct_change().rename(benchmark)
    return None


@dataclass
class Result:
    """What `run` returns. All daily series are indexed by session date, at that day's close."""

    equity: pd.Series            # portfolio value, 1.0 at the first decision date's close
    returns: pd.Series           # daily return of equity (0 on the first day)
    positions: pd.DataFrame      # date x sid weights at the close (value / equity), drifted
    turnover: pd.Series          # sum |traded dollars| / equity before the trade, per day (buy all from cash = 1)
    costs: pd.DataFrame          # per day, in money (start equity = 1.0): trading, borrow paid; interest earned (+)
    skipped: pd.DataFrame        # targets not executed: decision_date, exec_date, sid, target, reason
    settings: dict
    optimistic: bool             # True when execution="close": trades at the close the signal saw
    benchmark: pd.Series | None = None   # benchmark daily total returns (SPY), same index
    rf: pd.Series | None = None          # daily risk-free return (for Sharpe; credited to cash only if interest)
    factors: pd.DataFrame | None = field(default=None, repr=False)

    def metrics(self, start=None, end=None) -> pd.Series:
        from .metrics import metrics
        return metrics(self, start, end)


def run(
    weights: pd.DataFrame,
    panel: pd.DataFrame,
    *,
    execution: str = "next_open",
    cost_bps: float = 5.0,
    borrow_bps: float = 50.0,
    interest: bool = True,
    benchmark: str | pd.Series | None = "SPY",
    end=None,
) -> Result:
    """Simulate holding `weights`; see the package docstring for every convention."""
    if execution not in EXECUTIONS:
        raise ValueError(f"execution must be one of {EXECUTIONS}, got {execution!r}")
    _check_panel(panel)
    if not isinstance(weights, pd.DataFrame) or weights.empty:
        raise ValueError("weights must be a non-empty DataFrame (index = decision dates, columns = sid)")
    w = weights.copy()
    w.index = pd.DatetimeIndex(w.index).as_unit("ns")
    if w.index.has_duplicates:
        raise ValueError("weights has duplicate decision dates")
    w = w.sort_index()
    vals = w.to_numpy(dtype=float)
    if np.isinf(vals).any():
        raise ValueError("weights contain inf")

    grid = _grid(panel)
    if np.bincount(grid[0].astype(np.int64) * len(grid[3]) + grid[1]).max(initial=0) > 1:
        raise ValueError("panel has duplicate (sid, date) rows")
    adj_open, adj_close = wide(panel, "adj_open", grid), wide(panel, "adj_close", grid)
    dates, sids = adj_close.index, adj_close.columns
    bad_dates = w.index.difference(dates)
    if len(bad_dates):
        raise ValueError(f"{len(bad_dates)} decision dates are not panel sessions, e.g. {list(bad_dates[:3])}")
    bad_sids = pd.Index(w.columns).difference(sids)
    if len(bad_sids):
        raise ValueError(f"{len(bad_sids)} weight columns are not panel sids, e.g. {list(bad_sids[:5])}")
    if end is not None:
        dates = dates[dates <= pd.Timestamp(end)]
        w = w[w.index <= dates[-1]]
    first = dates.get_loc(w.index[0])
    dates = dates[first:]
    T, N = len(dates), len(sids)

    O = adj_open.reindex(index=dates).to_numpy(float)
    C = adj_close.reindex(index=dates).to_numpy(float)
    has_bar = ~np.isnan(C)
    O = np.where(has_bar, O, np.nan)
    DR = wide(panel, "delist_ret", grid).reindex(index=dates).to_numpy(float)
    last_c = pd.DataFrame(C).ffill().to_numpy()  # last known close (NaN before a sid's first bar)

    # Targets, placed on the day they execute.
    W = np.nan_to_num(w.reindex(columns=sids).to_numpy(float))
    pos = dates.get_indexer(w.index)
    lag = 0 if execution == "close" else 1
    at_close = execution != "next_open"
    exec_row = pos + lag
    keep = exec_row < T
    target_at = dict(zip(exec_row[keep], W[keep]))
    decided = dict(zip(exec_row[keep], w.index[keep]))
    skipped = [dict(decision_date=d, exec_date=pd.NaT, sid=None, target=np.nan, reason="no session after decision")
               for d in w.index[~keep]]

    try:
        factors = load_factors()
        rf_all = factors["RF"].reindex(factors.index.union(dates)).ffill().reindex(dates).fillna(0.0).to_numpy()
    except FileNotFoundError:
        if interest:
            raise
        factors, rf_all = None, np.zeros(T)
    rf = rf_all if interest else np.zeros(T)
    gap_days = np.diff(dates.values).astype("timedelta64[D]").astype(float)
    borrow_rate = np.r_[0.0, gap_days] * borrow_bps / 1e4 / 365.0
    c_rate = cost_bps / 1e4

    shares = np.zeros(N)
    cash = 1.0
    eq = np.empty(T); turn = np.zeros(T); tc = np.zeros(T); bc = np.zeros(T); ic = np.zeros(T)
    posw = np.zeros((T, N))

    def trade(t, px_today, valuation):
        nonlocal shares, cash
        target = target_at[t]
        val = cash + np.nansum(shares * valuation)
        tradable = ~np.isnan(px_today)
        miss = (~tradable) & ((target != 0) | (shares != 0))
        want = np.where(tradable, target * val / np.where(tradable, px_today, 1.0), shares)
        for j in np.flatnonzero(miss):
            skipped.append(dict(decision_date=decided[t], exec_date=dates[t], sid=sids[j],
                                target=target[j], reason="no price on execution day"))
        dsh = np.where(tradable, want - shares, 0.0)
        traded = np.abs(dsh * np.nan_to_num(px_today)).sum()
        cash -= (dsh * np.nan_to_num(px_today)).sum() + c_rate * traded
        shares = shares + dsh
        turn[t] = traded / val if val else 0.0
        tc[t] = c_rate * traded

    for t in range(T):
        if t:
            # Delisting: a position still held after a sid's last bar becomes cash at close*(1+delist_ret).
            gone = ~np.isnan(DR[t - 1]) & (shares != 0) & ~has_bar[t]
            if gone.any():
                cash += (shares[gone] * last_c[t - 1, gone] * (1 + DR[t - 1, gone])).sum()
                shares[gone] = 0.0
            ic[t] = cash * rf[t]
            cash += ic[t]
            short = -np.nansum(np.minimum(shares, 0) * last_c[t - 1])
            bc[t] = short * borrow_rate[t]
            cash -= bc[t]
        if t in target_at and not at_close:
            valuation = np.where(np.isnan(O[t]), last_c[t - 1] if t else np.nan, O[t])
            trade(t, O[t], valuation)
        if t in target_at and at_close:
            trade(t, np.where(has_bar[t], C[t], np.nan), last_c[t])
        value = np.nan_to_num(shares * last_c[t])
        eq[t] = cash + value.sum()
        posw[t] = value / eq[t] if eq[t] else 0.0

    equity = pd.Series(eq, index=dates, name="equity")
    rets = equity.pct_change().fillna(0.0).rename("returns")
    bench = _benchmark_returns(benchmark, panel)
    if bench is not None:
        bench = bench.reindex(dates)
    return Result(
        equity=equity,
        returns=rets,
        positions=pd.DataFrame(posw, index=dates, columns=sids),
        turnover=pd.Series(turn, index=dates, name="turnover"),
        costs=pd.DataFrame({"trading": tc, "borrow": bc, "interest": ic}, index=dates),
        skipped=pd.DataFrame(skipped, columns=["decision_date", "exec_date", "sid", "target", "reason"]),
        settings=dict(execution=execution, cost_bps=cost_bps, borrow_bps=borrow_bps, interest=interest,
                      benchmark=benchmark if isinstance(benchmark, str) or benchmark is None else "custom",
                      start=str(dates[0].date()), end=str(dates[-1].date()), sids=N,
                      rebalances=int(keep.sum())),
        optimistic=execution == "close",
        benchmark=bench,
        rf=pd.Series(rf_all, index=dates, name="rf"),
        factors=factors,
    )
