"""Performance statistics of a Result, over a date span."""

from __future__ import annotations

import numpy as np
import pandas as pd
import statsmodels.api as sm

from .engine import TRADING_DAYS, Result, run

DEV_END = pd.Timestamp("2022-12-31")
HOLDOUT_START = pd.Timestamp("2023-01-01")
FF_COLS = ["Mkt-RF", "SMB", "HML", "RMW", "CMA", "Mom"]


def _nw_lags(n: int) -> int:
    return max(1, int(4 * (n / 100) ** (2 / 9)))


def metrics(res: Result, start=None, end=None) -> pd.Series:
    """Statistics of daily returns from `start` to `end` (inclusive dates). Annualised with 252 days.

    The first day of the result (the decision date itself, return 0) is excluded.
    """
    r = res.returns.iloc[1:]
    if start is not None:
        r = r[r.index >= pd.Timestamp(start)]
    if end is not None:
        r = r[r.index <= pd.Timestamp(end)]
    out: dict[str, float] = {}
    n = len(r)
    out["days"] = n
    if n < 2:
        return pd.Series(out, dtype=float)
    idx = r.index
    years = n / TRADING_DAYS
    rf = res.rf.reindex(idx).fillna(0.0)
    ex = r - rf
    growth = float((1 + r).prod())
    out["total_return"] = growth - 1
    out["cagr"] = growth ** (1 / years) - 1 if growth > 0 else -1.0
    out["vol"] = r.std() * np.sqrt(TRADING_DAYS)
    sd = ex.std()
    out["sharpe"] = ex.mean() / sd * np.sqrt(TRADING_DAYS) if sd > 0 else np.nan
    out["sharpe_t"] = ex.mean() / sd * np.sqrt(n) if sd > 0 else np.nan
    eq = (1 + r).cumprod()
    dd = eq / np.maximum(eq.cummax(), 1.0) - 1
    out["max_drawdown"] = dd.min()
    out["calmar"] = out["cagr"] / -out["max_drawdown"] if out["max_drawdown"] < 0 else np.nan
    out["turnover_per_year"] = res.turnover.reindex(idx).sum() / years
    prev_eq = res.equity.shift(1).reindex(idx)
    c = res.costs.reindex(idx)
    out["cost_drag_per_year"] = ((c["trading"] + c["borrow"]) / prev_eq).sum() / years
    pos = res.positions.reindex(idx)
    out["gross_exposure"] = pos.abs().sum(axis=1).mean()
    out["net_exposure"] = pos.sum(axis=1).mean()
    monthly = (1 + r).groupby([idx.year, idx.month]).prod() - 1
    out["positive_months"] = (monthly > 0).mean()
    out["worst_month"] = monthly.min()

    if res.benchmark is not None:
        b = res.benchmark.reindex(idx)
        ok = b.notna()
        if ok.sum() > 20:
            y, x = ex[ok], (b - rf)[ok]
            fit = sm.OLS(y, sm.add_constant(x.rename("bench"))).fit()
            out["beta"] = fit.params["bench"]
            out["alpha_bench"] = fit.params["const"] * TRADING_DAYS
            active = (r - b)[ok]
            out["info_ratio"] = active.mean() / active.std() * np.sqrt(TRADING_DAYS) if active.std() > 0 else np.nan

    if res.factors is not None:
        f = res.factors.reindex(idx)[FF_COLS].dropna()
        if len(f) > 60:
            y = ex.reindex(f.index)
            fit = sm.OLS(y, sm.add_constant(f)).fit(cov_type="HAC", cov_kwds={"maxlags": _nw_lags(len(f))})
            out["ff_alpha"] = fit.params["const"] * TRADING_DAYS
            out["ff_alpha_t"] = fit.tvalues["const"]
            for k in FF_COLS:
                out[f"ff_{k}"] = fit.params[k]
            out["ff_r2"] = fit.rsquared
            out["ff_days"] = len(f)
    return pd.Series(out, dtype=float)


def spans(res: Result) -> dict[str, tuple]:
    return {"all": (None, None), "dev": (None, DEV_END), "holdout": (HOLDOUT_START, None)}


def yearly(res: Result) -> pd.DataFrame:
    """Calendar-year returns of the strategy and the benchmark (first day of the result excluded)."""
    r = res.returns.iloc[1:]
    out = {"strategy": (1 + r).groupby(r.index.year).prod() - 1}
    if res.benchmark is not None:
        b = res.benchmark.reindex(r.index).fillna(0.0)
        out["benchmark"] = (1 + b).groupby(b.index.year).prod() - 1
    df = pd.DataFrame(out)
    df.index.name = "year"
    return df


def summary(res: Result) -> dict[str, pd.DataFrame]:
    """{"metrics": metric x span (all, dev <= 2022-12-31, holdout >= 2023-01-01), "years": year x (strategy, benchmark)}."""
    table = pd.DataFrame({k: metrics(res, a, b) for k, (a, b) in spans(res).items()})
    return {"metrics": table, "years": yearly(res)}


def sweep_costs(weights: pd.DataFrame, panel: pd.DataFrame, multipliers=(0.0, 1.0, 2.0), **kwargs) -> pd.DataFrame:
    """Run at 0x, 1x, 2x the cost and borrow rates; returns metrics with columns (costs, span)."""
    cost = kwargs.pop("cost_bps", 5.0)
    borrow = kwargs.pop("borrow_bps", 50.0)
    cols = {}
    for m in multipliers:
        res = run(weights, panel, cost_bps=cost * m, borrow_bps=borrow * m, **kwargs)
        t = summary(res)["metrics"]
        for span in t.columns:
            cols[(f"{m:g}x", span)] = t[span]
    df = pd.DataFrame(cols)
    df.columns.names = ["costs", "span"]
    return df
