"""Parity: the live strategies, fed minute by minute through BarFeed, give the backtest's targets.

Past days are replayed from the local raw 1-minute files: a fake client serves them as both SIP
and IEX, the feed rebuilds the session each minute (history + today up to the closed bar), and
``on_minute`` must return exactly the backtest rule's target cell for every minute of the day
(nothing where the backtest has NaN). The reference is the backtest itself: the rule on the
full-history session of ``backtest.intraday.load_session``.
"""

from __future__ import annotations

import os
from pathlib import Path

import numpy as np
import pandas as pd
import pytest

from trading_lab import bars as B
from trading_lab.backtest import intraday as ib
from trading_lab.live import strategies as LS
from trading_lab.live.feed import BarFeed
from trading_lab.strategies import noise_area_momentum as nam
from trading_lab.strategies import rsi_scalp as rsi
from trading_lab.strategies import vwap_trend as vwt

DATA = Path(os.environ.get("TRADING_LAB_DATA", "data"))
NY = "America/New_York"
EARLY_DAY = pd.Timestamp("2026-11-27")

pytestmark = pytest.mark.skipif(
    not all((DATA / "bars" / "1Min" / "raw" / s / "2026-11.parquet").exists() for s in ("SPY", "QQQ", "IWM")),
    reason="needs the local raw 1-minute bars of SPY, QQQ, IWM for 2026-11")


class LocalClient:
    """Serves local raw bars as both feeds, and a calendar from the backtest's own day list."""

    def __init__(self, symbol: str, dates: pd.DatetimeIndex, early: frozenset):
        self.df = B.load(DATA, symbol, adjustment="raw", start="2026-08-01")
        self.dates, self.early = dates, early
        self.calls = []

    def calendar(self, start, end):
        d = self.dates[(self.dates >= pd.Timestamp(start)) & (self.dates <= pd.Timestamp(end))]
        return [{"date": x.date().isoformat(), "open": "09:30", "close": "13:00" if x in self.early else "16:00"}
                for x in d]

    def stock_bars(self, symbol, timeframe, start, end, adjustment="raw", feed="sip"):
        self.calls.append(feed)
        if not hasattr(self, "rows"):
            self.ix = self.df.index.asi8
            self.rows = [{"t": t.isoformat(), "o": float(o), "h": float(h), "l": float(lo), "c": float(c),
                          "v": float(v), "n": int(n), "vw": float(w)}
                         for t, o, h, lo, c, v, n, w in zip(self.df.index, *(self.df[k].to_numpy() for k in (
                             "open", "high", "low", "close", "volume", "trade_count", "vwap")))]
        a = self.ix.searchsorted(pd.Timestamp(start).as_unit("ns").value, "left")
        b = self.ix.searchsorted(pd.Timestamp(end).as_unit("ns").value, "right")
        yield from self.rows[a:b]


_REF: dict[str, ib.Session] = {}


def reference(symbol: str) -> ib.Session:
    if symbol not in _REF:
        _REF[symbol] = ib.load_session(symbol, DATA)
    return _REF[symbol]


def replay(symbol: str, day: pd.Timestamp, strat, ref_cell, tmp_path, stateful=False, minutes=None):
    """Run the day minute by minute; return (live, ref) arrays of targets (NaN = no decision).

    ``minutes(n)``: the bars replayed (default all); the reference must have no decision elsewhere."""
    S = reference(symbol)
    d = int(S.dates.get_loc(day))
    n = int(S.n_bars[d])
    client = LocalClient(symbol, S.dates, ib.early_close_days(DATA))
    feed = BarFeed(client, [symbol], DATA, out_dir=tmp_path, write=False)
    live = np.full(n, np.nan)
    ref = np.full(n, np.nan)
    want = 0.0
    todo = set(range(n)) if minutes is None else set(minutes(n))
    for i in range(n):
        if i not in todo:
            ref[i] = ref_cell(S, d, i, want)
            assert np.isnan(ref[i]), f"minute {i} not replayed but the backtest decides there"
            continue
        now = (day + pd.Timedelta(minutes=570 + i + 1, seconds=5)).tz_localize(NY).tz_convert("UTC")
        feed.update(now)
        sess = feed.sessions()
        if i == 0:
            s = sess[symbol]
            assert s.dates[-1] == day and len(s.dates) == 21
            assert bool(s.early_close[-1]) == (day == EARLY_DAY)
        targets = strat.on_minute(now, sess, {symbol: want})
        assert len(targets) <= 1
        if targets:
            t = targets[0]
            assert t.symbol == symbol and t.price > 0 and "price" in t.inputs
            live[i] = t.exposure
        ref[i] = ref_cell(S, d, i, want)
        if stateful and not np.isnan(ref[i]) and i < n - 1:
            want = ref[i]
    return live, ref


def assert_same(live, ref):
    bad = np.flatnonzero(~((np.isnan(live) & np.isnan(ref)) | (live == ref)))
    assert not len(bad), f"minutes {bad[:10]}: live {live[bad[:10]]} ref {ref[bad[:10]]}"


@pytest.mark.parametrize("day", ["2026-11-27", "2026-11-20", "2026-12-03"])
def test_parity_noise_area_momentum(day, tmp_path):
    tgt = {}

    def cell(S, d, i, want):
        if "t" not in tgt:
            tgt["t"] = nam.rule("vwap")(S)[0]
        return tgt["t"][d, i]

    def minutes(n):   # the checks, the minute after each, and a few others
        c = nam.check_bars()
        return sorted(set(c) | set(c + 1) | {0, 1, 2, 100, n - 2, n - 1})

    live, ref = replay("QQQ", pd.Timestamp(day), LS.NoiseAreaMomentum(["QQQ"], {"variant": "vwap", "leverage": 1.0}), cell, tmp_path,
                       minutes=minutes)
    assert_same(live, ref)
    assert (~np.isnan(ref)).sum() == (6 if pd.Timestamp(day) == EARLY_DAY else 12)


@pytest.mark.parametrize("day", ["2026-11-27", "2026-12-04"])
def test_parity_vwap_trend(day, tmp_path):
    tgt = {}

    def cell(S, d, i, want):
        if "t" not in tgt:
            tgt["t"] = vwt.target(S)
        return tgt["t"][d, i]

    live, ref = replay("SPY", pd.Timestamp(day), LS.VwapTrend(["SPY"], {"variant": "1min"}), cell, tmp_path)
    assert_same(live, ref)
    assert np.nansum(np.abs(np.diff(ref[~np.isnan(ref)]))) > 0   # it reverses during the day


@pytest.mark.parametrize("day", ["2026-11-27", "2026-12-02"])
def test_parity_rsi_scalp(day, tmp_path):
    dec = {}

    def cell(S, d, i, want):
        if "f" not in dec:
            dec["f"] = rsi.rule(5)(S)
        w = np.zeros(len(S.dates))
        w[d] = want
        out = dec["f"](i, w)
        return np.nan if out is None else out[0][d]

    def minutes(n):   # every 5-minute close, and the minute before and after some
        return sorted(set(range(4, n, 5)) | set(range(3, n, 25)) | set(range(5, n, 25)))

    live, ref = replay("IWM", pd.Timestamp(day), LS.RsiScalp(["IWM"], {"variant": "5min"}), cell, tmp_path, stateful=True,
                       minutes=minutes)
    assert_same(live, ref)
