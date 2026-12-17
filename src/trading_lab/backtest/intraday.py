"""Simulator for single-instrument intraday strategies that are flat overnight.

Session model
-------------
Each trading day is a row of a minute grid. Bar ``i`` is the 1-minute bar that
starts at 09:30 + i minutes New York time (Alpaca stamps bars with their start),
so it covers [09:30+i, 09:30+i+1) and its close is known at 09:30+i+1. A normal
day has 390 bars (09:30 ... 15:59), an early-close day 210 (09:30 ... 12:59).
Early closes are found in the data (see :func:`early_close_days`); daylight
saving is handled by converting the UTC stamps to New York time.

A minute without trades has no bar. It is not a zero return: ``price`` carries
the last close forward, and nothing can fill on it (``exists`` is False there,
``open/high/low/close`` are NaN).

The open of the day is the open of the 09:30 bar (of the first bar that exists
if the 09:30 bar is missing); the close of the day is the close of the last
regular bar that exists (15:59 bar, 12:59 on early closes).

Execution model
---------------
A strategy hands the simulator a ``target`` array (days x 390): the exposure it
wants, as a fraction of equity (+ long, - short), decided on the close of bar i,
NaN where it makes no decision. That decision fills at the open of the next bar
that exists in the same session, never earlier. A decision with no bar after it
is dropped. Every open position is closed at the close of the day.

Optional per-day ``stop`` and ``take`` price levels apply to any open position
from its fill on, bar by bar on high/low: a stop hit fills at the stop price, or
at the bar open if the open is already through it (gap); a take-profit fills at
its level, or at the open if the open is already beyond it. When a bar touches
both levels, the stop is assumed to come first (conservative).

Costs are charged per side in basis points of the traded notional, so a round
trip of size w costs 2 * cost * w. Costs are applied after the gross
simulation, so one simulation serves every cost level.
"""

from __future__ import annotations

import glob
from dataclasses import dataclass, field
from functools import lru_cache
from pathlib import Path

import numpy as np
import pandas as pd

from ..bars import load

NBARS = 390
EARLY_NBARS = 210
DEV = ("2016-01-01", "2022-12-31")
HOLDOUT_START = "2023-01-01"
TRADING_DAYS = 252


def bar_end(hhmm: str) -> int:
    """Index of the bar whose close is known at ``hhmm`` (e.g. '10:00' -> 29)."""
    h, m = map(int, hhmm.split(":"))
    return h * 60 + m - 570 - 1


def bar_start(hhmm: str) -> int:
    """Index of the bar that starts at ``hhmm`` (e.g. '09:30' -> 0)."""
    h, m = map(int, hhmm.split(":"))
    return h * 60 + m - 570


def bar_label(i: int) -> str:
    m = 570 + int(i)
    return f"{m // 60:02d}:{m % 60:02d}"


# --- data ---------------------------------------------------------------------

def _ny_frame(data_dir: Path, symbol: str, adjustment: str) -> pd.DataFrame:
    df = load(data_dir, symbol, adjustment=adjustment)
    df.index = df.index.tz_convert("America/New_York")
    df["date"] = df.index.tz_localize(None).normalize()
    df["minute"] = df.index.hour * 60 + df.index.minute - 570
    return df


@lru_cache(maxsize=4)
def early_close_days(data_dir: Path, reference: str = "SPY") -> frozenset:
    """Days the regular session ended at 13:00, found in the reference symbol.

    On an early close the market is in extended hours after 13:00, and the
    median number of trades per minute between 13:05 and 15:55 falls to a few
    percent of its 10:00-12:55 level (normal days: 0.4 or more). The cut at 0.2
    separates the two groups cleanly in SPY 2016-2026.
    """
    df = _ny_frame(Path(data_dir), reference, "raw")
    m = df["minute"]
    am = df[(m >= 30) & (m < 205)].groupby("date")["trade_count"].median()
    pm = df[(m >= 215) & (m < 385)].groupby("date")["trade_count"].median()
    ratio = (pm.reindex(am.index) / am).fillna(0.0)
    return frozenset(pd.Timestamp(d) for d in ratio.index[ratio < 0.2])


def corporate_actions(data_dir: Path, symbol: str) -> tuple[pd.Series, pd.Series]:
    """Cash dividends and split ratios (new/old shares) by ex-date for one symbol."""
    files = sorted(glob.glob(str(Path(data_dir) / "corporate_actions" / "*.parquet")))
    if not files:
        return pd.Series(dtype=float), pd.Series(dtype=float)
    ca = pd.concat([pd.read_parquet(f) for f in files], ignore_index=True)
    ca = ca[ca["symbol"] == symbol]
    ca = ca.assign(ex_date=pd.to_datetime(ca["ex_date"], errors="coerce")).dropna(subset=["ex_date"])
    div = ca[ca["type"] == "cash_dividends"].groupby("ex_date")["rate"].sum()
    spl = ca[ca["type"].isin(["forward_splits", "reverse_splits"])]
    split = (spl["new_rate"] / spl["old_rate"]).groupby(spl["ex_date"]).prod()
    return div.astype(float), split.astype(float)


@dataclass
class Session:
    """Regular-session minute grid of one instrument (see module docstring)."""

    symbol: str
    dates: pd.DatetimeIndex
    open: np.ndarray
    high: np.ndarray
    low: np.ndarray
    close: np.ndarray
    volume: np.ndarray
    vwap: np.ndarray             # bar VWAP (typical price if the data has none)
    exists: np.ndarray
    n_bars: np.ndarray
    price: np.ndarray            # close carried forward; NaN after the session end
    day_open: np.ndarray
    day_close: np.ndarray
    prev_close: np.ndarray       # previous session's close, in today's share terms
    dividend: np.ndarray         # cash dividend going ex today
    early_close: np.ndarray
    info: dict = field(default_factory=dict)

    def session_vwap(self) -> np.ndarray:
        """Cumulative VWAP of the regular session up to the close of each bar."""
        pv = np.nan_to_num(self.vwap * self.volume)
        v = np.nan_to_num(self.volume)
        with np.errstate(invalid="ignore", divide="ignore"):
            out = np.cumsum(pv, axis=1) / np.cumsum(v, axis=1)
        out = pd.DataFrame(out).ffill(axis=1).to_numpy()
        return np.where(np.isnan(self.price), np.nan, np.where(np.isnan(out), self.price, out))

    @property
    def overnight_return(self) -> np.ndarray:
        """Previous close to today's open, dividend going ex today included."""
        return (self.day_open + self.dividend) / self.prev_close - 1.0

    def close_to_close(self) -> pd.Series:
        """Buy-and-hold daily total return (dividends reinvested at the close)."""
        r = (self.day_close + self.dividend) / self.prev_close - 1.0
        r[0] = self.day_close[0] / self.day_open[0] - 1.0
        return pd.Series(r, index=self.dates, name=self.symbol)

    def subset(self, mask: np.ndarray) -> "Session":
        kw = {}
        for k, v in self.__dict__.items():
            if isinstance(v, np.ndarray):
                kw[k] = v[mask]
            elif isinstance(v, pd.DatetimeIndex):
                kw[k] = v[mask]
            else:
                kw[k] = v
        return Session(**kw)


def session_from_bars(df: pd.DataFrame, symbol: str = "X", early: set | frozenset = frozenset(),
                      dividends: pd.Series | None = None, splits: pd.Series | None = None) -> Session:
    """Build the grid from 1-minute bars with a New York DatetimeIndex (any hours)."""
    idx = df.index
    date = idx.tz_localize(None).normalize()
    minute = np.asarray(idx.hour * 60 + idx.minute - 570)
    dates = pd.DatetimeIndex(np.unique(date[(minute >= 0) & (minute < NBARS)].to_numpy()))
    early_mask = np.array([d in early for d in dates], dtype=bool)
    n_bars = np.where(early_mask, EARLY_NBARS, NBARS)
    pos = dates.get_indexer(date)
    keep = (pos >= 0) & (minute >= 0) & (minute < n_bars[np.clip(pos, 0, None)])
    D = len(dates)
    arrays = {}
    if "vwap" not in df:
        df = df.assign(vwap=(df["high"] + df["low"] + df["close"]) / 3)
    for col in ("open", "high", "low", "close", "volume", "vwap"):
        a = np.full((D, NBARS), np.nan)
        a[pos[keep], minute[keep]] = df[col].to_numpy(float)[keep]
        arrays[col] = a
    exists = ~np.isnan(arrays["close"])
    # carry the last close forward; before the first trade of the day use its open
    price = pd.DataFrame(arrays["close"]).ffill(axis=1).to_numpy()
    first = exists.argmax(axis=1)
    day_open = arrays["open"][np.arange(D), first]
    price = np.where(np.isnan(price), day_open[:, None], price)
    beyond = np.arange(NBARS)[None, :] >= n_bars[:, None]
    price[beyond] = np.nan
    last = n_bars - 1
    day_close = price[np.arange(D), last]
    div = np.zeros(D)
    if dividends is not None and len(dividends):
        div = dividends.reindex(dates).fillna(0.0).to_numpy()
    split = np.ones(D)
    if splits is not None and len(splits):
        split = splits.reindex(dates).fillna(1.0).to_numpy()
    prev_close = np.r_[np.nan, day_close[:-1]] / split
    return Session(
        symbol=symbol, dates=dates, exists=exists, n_bars=n_bars, price=price,
        day_open=day_open, day_close=day_close, prev_close=prev_close, dividend=div,
        early_close=early_mask, info={"missing_first_bar": int((first > 0).sum())}, **arrays,
    )


def load_session(symbol: str, data_dir: Path | str = "data", adjustment: str = "raw") -> Session:
    """Raw (unadjusted) regular-session grid with dividends and splits from corporate actions."""
    data_dir = Path(data_dir)
    df = _ny_frame(data_dir, symbol, adjustment)
    div, split = corporate_actions(data_dir, symbol)
    s = session_from_bars(df[["open", "high", "low", "close", "volume", "vwap"]], symbol,
                          early_close_days(data_dir), div, split)
    m = df["minute"]
    reg = df[(m >= 0) & (m < NBARS)]
    s.info.update({
        "bars_missing_share": float(1 - s.exists.sum() / s.n_bars.sum()),
        "days": len(s.dates),
        "early_close_days": int(s.early_close.sum()),
        "closing_bar_1600_present_share": float(df[m == 390].groupby("date").size().reindex(s.dates).notna().mean()),
        "last_bar_missing_days": int((~s.exists[np.arange(len(s.dates)), s.n_bars - 1]).sum()),
        "regular_rows": len(reg),
    })
    return s


# --- simulation ---------------------------------------------------------------

TRADE_COLUMNS = ["date", "size", "entry_bar", "exit_bar", "entry_price", "exit_price", "reason", "gross"]


def _fill_bar(exists_row: np.ndarray, i: int, n: int) -> int:
    """First existing bar after bar i in a session of n bars, or -1."""
    nxt = np.flatnonzero(exists_row[i + 1:n])
    return i + 1 + int(nxt[0]) if len(nxt) else -1


def _scan_exit(s: Session, d: int, a: int, b: int, size: float, stop: float, take: float):
    """First bar in [a, b) where the stop or take level is hit; (bar, price, reason) or None."""
    o, h, l = s.open[d, a:b], s.high[d, a:b], s.low[d, a:b]
    long = size > 0
    with np.errstate(invalid="ignore"):
        if long:
            gap_stop = o <= stop
            gap_take = o >= take
            hit_stop = l <= stop
            hit_take = h >= take
        else:
            gap_stop = o >= stop
            gap_take = o <= take
            hit_stop = h >= stop
            hit_take = l <= take
    any_hit = gap_stop | gap_take | hit_stop | hit_take
    if not any_hit.any():
        return None
    j = int(np.flatnonzero(any_hit)[0])
    if gap_stop[j]:
        return a + j, o[j], "stop"
    if gap_take[j]:
        return a + j, o[j], "take"
    if hit_stop[j]:
        return a + j, stop, "stop"
    return a + j, take, "take"


def simulate(s: Session, target: np.ndarray, stop: np.ndarray | None = None,
             take: np.ndarray | None = None) -> pd.DataFrame:
    """Gross trades for a target exposure array; see the module docstring for the rules."""
    D = len(s.dates)
    assert target.shape == (D, NBARS)
    stop = np.full(D, np.nan) if stop is None else np.asarray(stop, float)
    take = np.full(D, np.nan) if take is None else np.asarray(take, float)
    rows = []
    decided = ~np.isnan(target)
    for d in np.flatnonzero(decided.any(axis=1)):
        n = int(s.n_bars[d])
        fills: dict[int, float] = {}
        for i in np.flatnonzero(decided[d, : n - 1]):
            k = _fill_bar(s.exists[d], int(i), n)
            if k >= 0:
                fills[k] = float(target[d, i])  # a later decision for the same fill wins
        if not fills:
            continue
        ks = sorted(fills)
        cur, entry_bar, entry_px = 0.0, -1, np.nan
        st, tk = stop[d], take[d]
        has_levels = not (np.isnan(st) and np.isnan(tk))
        for c, k in enumerate(ks):
            new = fills[k]
            px = s.open[d, k]
            if new != cur:
                if cur != 0:
                    rows.append((s.dates[d], cur, entry_bar, k, entry_px, px, "signal", cur * (px / entry_px - 1)))
                cur = new
                if cur != 0:
                    entry_bar, entry_px = k, px
            if cur != 0 and has_levels:
                end = ks[c + 1] if c + 1 < len(ks) else n
                st_ = st if not np.isnan(st) else (-np.inf if cur > 0 else np.inf)
                tk_ = tk if not np.isnan(tk) else (np.inf if cur > 0 else -np.inf)
                hit = _scan_exit(s, d, k, end, cur, st_, tk_)
                if hit is not None:
                    j, xp, why = hit
                    rows.append((s.dates[d], cur, entry_bar, j, entry_px, xp, why, cur * (xp / entry_px - 1)))
                    cur = 0.0
        if cur != 0:
            xp = s.day_close[d]
            rows.append((s.dates[d], cur, entry_bar, n - 1, entry_px, xp, "close", cur * (xp / entry_px - 1)))
    return pd.DataFrame(rows, columns=TRADE_COLUMNS)


def net_trades(trades: pd.DataFrame, cost_bp: float) -> pd.DataFrame:
    t = trades.copy()
    t["cost"] = 2 * cost_bp * 1e-4 * t["size"].abs()
    t["net"] = t["gross"] - t["cost"]
    return t


def daily_returns(trades: pd.DataFrame, dates: pd.DatetimeIndex, cost_bp: float) -> pd.Series:
    """Return on equity per day: trades of a day compound in the order they were made."""
    t = net_trades(trades, cost_bp)
    r = (1 + t["net"]).groupby(t["date"]).prod() - 1 if len(t) else pd.Series(dtype=float)
    return r.reindex(dates, fill_value=0.0).rename("ret")


# --- metrics ------------------------------------------------------------------

def metrics(daily: pd.Series, trades: pd.DataFrame | None = None, cost_bp: float = 0.0) -> dict:
    r = daily.dropna()
    n = len(r)
    if n < 2:
        return {}
    years = n / TRADING_DAYS
    eq = (1 + r).cumprod()
    sd = r.std(ddof=1)
    out = {
        "start": r.index[0].date().isoformat(),
        "end": r.index[-1].date().isoformat(),
        "days": n,
        "CAGR": eq.iloc[-1] ** (1 / years) - 1 if eq.iloc[-1] > 0 else -1.0,
        "vol": sd * np.sqrt(TRADING_DAYS),
        "sharpe": r.mean() / sd * np.sqrt(TRADING_DAYS) if sd > 0 else np.nan,
        "t_stat": r.mean() / sd * np.sqrt(n) if sd > 0 else np.nan,
        "max_dd": float((eq / eq.cummax() - 1).min()),
    }
    if trades is not None:
        t = net_trades(trades, cost_bp)
        t = t[(t["date"] >= r.index[0]) & (t["date"] <= r.index[-1])]
        out.update({
            "trades": len(t),
            "trades_per_year": len(t) / years,
            "avg_trade_bp": float((t["net"] / t["size"].abs()).mean() * 1e4) if len(t) else np.nan,
            "hit_rate": float((t["net"] > 0).mean()) if len(t) else np.nan,
            "days_traded": t["date"].nunique() / n,
        })
    return out


def per_year(daily: pd.Series) -> pd.Series:
    return (1 + daily).groupby(daily.index.year).prod() - 1


def spans(daily: pd.Series, holdout: bool) -> dict[str, pd.Series]:
    out = {"dev": daily[DEV[0]:DEV[1]]}
    if holdout:
        out["holdout"] = daily[HOLDOUT_START:]
    return out


def evaluate(trades: pd.DataFrame, dates: pd.DatetimeIndex, cost_bps=(0.0, 1.0, 2.0),
             holdout: bool = False) -> pd.DataFrame:
    """Metrics table: one row per cost level x span. The holdout only when asked."""
    rows = []
    for c in cost_bps:
        d = daily_returns(trades, dates, c)
        for name, part in spans(d, holdout).items():
            rows.append({"cost_bp": c, "span": name, **metrics(part, trades, c)})
    return pd.DataFrame(rows)


def buy_and_hold_metrics(s: Session, holdout: bool = False) -> pd.DataFrame:
    d = s.close_to_close()
    return pd.DataFrame([{"span": k, **metrics(v)} for k, v in spans(d, holdout).items()])
