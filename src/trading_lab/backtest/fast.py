"""Bar-by-bar engine for fast intraday rules with per-trade stops and targets.

Same session and execution model as :mod:`trading_lab.backtest.intraday` (one
instrument, flat overnight, a decision on the close of bar i fills at the open of
the next bar that exists in the same session, stops and targets on bar high/low,
stop first when both are touched in one bar, every position closed at the close
of the day, costs per side applied afterwards). What it adds: the strategy
decides bar by bar while seeing its own position (so it knows when a stop took
it out), and each entry carries its own stop and target levels.

The loop runs over the 390 minutes of the session and is vectorised over days
(days are independent because nothing is held overnight).

A strategy is a callable ``decide(i, want)`` called after the close of bar i,
where ``want`` is the position the strategy holds or has already ordered (days
array). It returns ``None`` (no decision anywhere) or a tuple
``(target, stop, take, take_r)`` of day arrays: ``target`` NaN where no
decision; ``stop``/``take`` absolute price levels for the new position (NaN for
none); ``take_r`` if not NaN sets the target at the fill as
``entry + take_r * (entry - stop)``, i.e. a multiple of the risk actually taken.
A decision that does not change the position changes nothing (levels included).

Trades come out in the format of ``intraday.simulate`` so its ``daily_returns``,
``net_trades`` and ``metrics`` apply unchanged.
"""

from __future__ import annotations

from typing import Callable

import numpy as np
import pandas as pd

from .intraday import NBARS, TRADE_COLUMNS, Session

Decide = Callable[[int, np.ndarray], tuple | None]


def run(s: Session, decide: Decide) -> pd.DataFrame:
    D = len(s.dates)
    n = s.n_bars
    pos = np.zeros(D)
    entry_px = np.full(D, np.nan)
    entry_bar = np.full(D, -1)
    stop = np.full(D, np.nan)
    take = np.full(D, np.nan)
    p_tgt = np.full(D, np.nan)
    p_stop = np.full(D, np.nan)
    p_take = np.full(D, np.nan)
    p_r = np.full(D, np.nan)
    out = []

    def record(mask, bar, px, reason):
        idx = np.flatnonzero(mask)
        if len(idx):
            xp = px[idx] if np.ndim(px) else np.full(len(idx), px)
            out.append(pd.DataFrame({
                "date": s.dates[idx], "size": pos[idx], "entry_bar": entry_bar[idx], "exit_bar": bar,
                "entry_price": entry_px[idx], "exit_price": xp, "reason": reason,
                "gross": pos[idx] * (xp / entry_px[idx] - 1.0)}))

    with np.errstate(invalid="ignore"):
        for i in range(NBARS):
            live = i < n
            ex = s.exists[:, i] & live
            o, h, l = s.open[:, i], s.high[:, i], s.low[:, i]
            # 1. fill orders decided on an earlier close at this bar's open
            f = ex & ~np.isnan(p_tgt)
            chg = f & (p_tgt != pos)
            record(chg & (pos != 0), i, o, "signal")
            pos[chg] = p_tgt[chg]
            new = chg & (pos != 0)
            entry_px[new], entry_bar[new] = o[new], i
            stop[chg] = np.where(new, p_stop, np.nan)[chg]
            tk = np.where(np.isnan(p_r), p_take, o + p_r * (o - p_stop))
            take[chg] = np.where(new, tk, np.nan)[chg]
            p_tgt[f] = np.nan
            # 2. stops and targets on this bar (stop first)
            act = ex & (pos != 0) & ~(np.isnan(stop) & np.isnan(take))
            if act.any():
                lg = pos > 0
                gs = act & np.where(lg, o <= stop, o >= stop)
                gt = act & ~gs & np.where(lg, o >= take, o <= take)
                hs = act & ~gs & ~gt & np.where(lg, l <= stop, h >= stop)
                ht = act & ~gs & ~gt & ~hs & np.where(lg, h >= take, l <= take)
                record(gs, i, o, "stop")
                record(gt, i, o, "take")
                record(hs, i, stop, "stop")
                record(ht, i, take, "take")
                hit = gs | gt | hs | ht
                pos[hit] = 0.0
                stop[hit] = take[hit] = np.nan
            # 3. the strategy decides on this bar's close
            want = np.where(np.isnan(p_tgt), pos, p_tgt)
            dec = decide(i, want)
            if dec is not None:
                tgt, st, tkl, r = dec
                m = ~np.isnan(tgt) & (i < n - 1)
                p_tgt[m] = tgt[m]
                p_stop[m] = st[m] if st is not None else np.nan
                p_take[m] = tkl[m] if tkl is not None else np.nan
                p_r[m] = r[m] if r is not None else np.nan
            # 4. session close
            last = i == n - 1
            record(last & (pos != 0), i, s.day_close, "close")
            pos[last] = 0.0
            p_tgt[last] = np.nan
    if not out:
        return pd.DataFrame(columns=TRADE_COLUMNS)
    t = pd.concat(out, ignore_index=True)[TRADE_COLUMNS]
    return t.sort_values(["date", "entry_bar", "exit_bar"], kind="stable").reset_index(drop=True)


def from_target(target: np.ndarray, stop=None, take=None) -> Decide:
    """Adapter: a fixed target array (and per-day levels) as a decide function."""
    D = target.shape[0]
    st = np.full(D, np.nan) if stop is None else np.asarray(stop, float)
    tk = np.full(D, np.nan) if take is None else np.asarray(take, float)

    def decide(i, want):
        col = target[:, i]
        if np.isnan(col).all():
            return None
        return col, st, tk, None
    return decide


# --- helpers for indicators on a continuous regular-session series -------------

def valid_mask(s: Session, step: int = 1) -> np.ndarray:
    """(days x 390/step) mask of the bars inside each session."""
    m = NBARS // step
    return np.arange(m)[None, :] < (s.n_bars // step)[:, None]


def continuous(arr: np.ndarray, valid: np.ndarray, fn) -> np.ndarray:
    """Apply ``fn`` (Series -> Series) to the valid cells in time order, across days."""
    flat = pd.Series(arr[valid])
    res = np.full(arr.shape, np.nan)
    res[valid] = fn(flat).to_numpy()
    return res


def bars5(s: Session):
    """5-minute bars on the 1-minute grid: (open, high, low, close), days x 78.

    Bar j covers minutes 5j..5j+4; its close is the price carried to minute 5j+4,
    so a decision on it is taken at the close of 1-minute bar 5j+4. High and low
    over the minutes that traded (the carried price if none did).
    """
    D = len(s.dates)
    c = s.price[:, 4::5]
    h = np.nanmax(np.where(s.exists, s.high, -np.inf).reshape(D, 78, 5), axis=2)
    l = np.nanmin(np.where(s.exists, s.low, np.inf).reshape(D, 78, 5), axis=2)
    o5 = s.open.reshape(D, 78, 5)
    first = np.argmax(~np.isnan(o5), axis=2)
    o = np.take_along_axis(o5, first[..., None], axis=2)[..., 0]
    none = ~s.exists.reshape(D, 78, 5).any(axis=2)
    h = np.where(none, c, h)
    l = np.where(none, c, l)
    o = np.where(none, c, o)
    return o, h, l, c


def to_minutes(a5: np.ndarray) -> np.ndarray:
    """Place a days x 78 array of 5-minute decisions at the 1-minute bar where each 5-minute bar closes."""
    out = np.full((a5.shape[0], NBARS), np.nan)
    out[:, 4::5] = a5
    return out


def ema(span: int):
    return lambda x: x.ewm(span=span, adjust=False).mean()


def rsi(period: int = 14):
    """Wilder's RSI."""
    def f(x):
        d = x.diff()
        up = d.clip(lower=0).ewm(alpha=1 / period, adjust=False, min_periods=period).mean()
        dn = (-d.clip(upper=0)).ewm(alpha=1 / period, adjust=False, min_periods=period).mean()
        return 100 - 100 / (1 + up / dn)
    return f


# --- statistics of fast rules -------------------------------------------------

def trade_stats(trades: pd.DataFrame, s: Session, start=None, end=None) -> dict:
    """Turnover and gross edge per round trip (size-normalised, in bp)."""
    t = trades
    days = s.dates
    if start is not None:
        t = t[(t["date"] >= start) & (t["date"] <= end)]
        days = days[(days >= start) & (days <= end)]
    nd = len(days)
    session_min = s.n_bars[np.isin(s.dates, days)].sum()
    if not len(t):
        return {"trades_per_day": 0.0, "hold_min": np.nan, "time_in_mkt": 0.0, "gross_bp": np.nan,
                "gross_t": np.nan, "gross_t_day": np.nan, "breakeven_bp": np.nan, "hit_gross": np.nan}
    g = (t["gross"] / t["size"].abs()) * 1e4
    hold = (t["exit_bar"] - t["entry_bar"] + (t["reason"] == "close")).astype(float)
    # t-stat with trades clustered by day (trades of one day are not independent)
    day_sum = g.groupby(t["date"]).sum().reindex(days, fill_value=0.0)
    t_day = day_sum.mean() / day_sum.std(ddof=1) * np.sqrt(nd) if day_sum.std() > 0 else np.nan
    return {
        "trades_per_day": len(t) / nd,
        "hold_min": float(hold.mean()),
        "time_in_mkt": float(hold.sum() / session_min),
        "gross_bp": float(g.mean()),
        "gross_t": float(g.mean() / g.std(ddof=1) * np.sqrt(len(g))) if len(g) > 1 else np.nan,
        "gross_t_day": float(t_day),
        "breakeven_bp": float(g.mean() / 2),
        "hit_gross": float((g > 0).mean()),
    }


def bucket_stats(trades: pd.DataFrame, labels: pd.Series) -> pd.DataFrame:
    """Gross bp per round trip by a label per trade: n, mean, t (per trade)."""
    g = (trades["gross"] / trades["size"].abs()) * 1e4
    grp = g.groupby(labels.values)
    return pd.DataFrame({"n": grp.size(), "gross_bp": grp.mean(),
                         "t": grp.mean() / grp.std(ddof=1) * np.sqrt(grp.size())})


def time_of_day(trades: pd.DataFrame, s: Session) -> pd.Series:
    """Entry time bucket: first 30 minutes, middle, last hour."""
    n = pd.Series(s.n_bars, index=s.dates).reindex(trades["date"]).to_numpy()
    e = trades["entry_bar"].to_numpy()
    lab = np.where(e < 30, "1 open-10:00", np.where(e >= n - 60, "3 last hour", "2 middle"))
    return pd.Series(lab, index=trades.index)


def delayed(decide: Decide, k: int = 1) -> Decide:
    """Execution-delay check: the decision from bar i's data is taken k bars later.

    For a rule whose gross edge comes from bid-ask bounce or from the very next
    print, the gross result falls sharply with one extra minute of delay.
    """
    def f(i, want):
        return decide(i - k, want) if i >= k else None
    return f


def half_tick_bp(s: Session, start=None, end=None) -> float:
    """Half a cent as bp of the price, averaged over days: the cost of crossing a
    one-cent spread from the midpoint, a floor under the real per-side cost."""
    m = np.ones(len(s.dates), bool) if start is None else (s.dates >= start) & (s.dates <= end)
    return float(np.nanmean(0.005 / s.day_close[m]) * 1e4)
