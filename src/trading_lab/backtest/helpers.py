"""Matrices, calendars and score-to-weight rules for strategies."""

from __future__ import annotations

import numpy as np
import pandas as pd

from .engine import wide


def universe_mask(panel: pd.DataFrame) -> pd.DataFrame:
    """date x sid bool: True where the sid is an index member (`in_index`) on that date."""
    return wide(panel, "in_index").fillna(0.0).astype(bool)


def _sessions(panel: pd.DataFrame) -> pd.Series:
    d = pd.DatetimeIndex(np.unique(panel["date"].to_numpy())).as_unit("ns")
    return pd.Series(d, index=d)


def month_ends(panel: pd.DataFrame) -> pd.DatetimeIndex:
    """Last session of each calendar month in the panel (the last month may be incomplete)."""
    s = _sessions(panel)
    return pd.DatetimeIndex(s.groupby([s.index.year, s.index.month]).max().to_numpy(), name="date")


def week_ends(panel: pd.DataFrame) -> pd.DatetimeIndex:
    """Last session of each ISO week in the panel."""
    s = _sessions(panel)
    iso = s.index.isocalendar()
    return pd.DatetimeIndex(s.groupby([iso["year"].to_numpy(), iso["week"].to_numpy()]).max().to_numpy(), name="date")


def _masked(scores: pd.DataFrame, mask: pd.DataFrame | None) -> pd.DataFrame:
    s = scores.astype(float)
    if mask is not None:
        m = mask.reindex(index=s.index, columns=s.columns).fillna(False).astype(bool)
        s = s.where(m)
    return s


def top_n(scores: pd.DataFrame, n: int, mask: pd.DataFrame | None = None, highest: bool = True) -> pd.DataFrame:
    """Equal weight 1/n in the n highest (or lowest) scores of each row; NaN scores and mask=False are never chosen.

    Rows with fewer than n eligible sids hold all eligible ones at 1/count. Ties broken by column order.
    Pass only the rebalance rows, e.g. `top_n(scores.loc[month_ends(panel)], 50, mask)`.
    """
    s = _masked(scores, mask)
    rank = s.rank(axis=1, ascending=not highest, method="first")
    chosen = rank <= n
    count = chosen.sum(axis=1).replace(0, np.nan)
    return chosen.astype(float).div(count, axis=0).fillna(0.0)


def long_short(scores: pd.DataFrame, quantile: float = 0.1, mask: pd.DataFrame | None = None,
               leg: float = 1.0) -> pd.DataFrame:
    """Long the top `quantile` of each row's eligible scores, short the bottom `quantile`, equal weight.

    Each leg has gross `leg` (default: +1 long, -1 short, so net 0 and gross 2). A row with
    fewer than 2 eligible sids gets no position.
    """
    if not 0 < quantile <= 0.5:
        raise ValueError("quantile must be in (0, 0.5]")
    s = _masked(scores, mask)
    count = s.notna().sum(axis=1)
    k = np.maximum(np.floor(count * quantile), 1).where(count >= 2, 0)
    rank = s.rank(axis=1, method="first")
    longs = rank.gt(count - k, axis=0) & s.notna()
    shorts = rank.le(k, axis=0) & s.notna()
    kk = k.replace(0, np.nan)
    w = longs.astype(float).div(kk, axis=0) - shorts.astype(float).div(kk, axis=0)
    return (w * leg).fillna(0.0)
