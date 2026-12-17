"""Live strategies: the backtest rules, called minute by minute on a session rebuilt from the feed.

Each live strategy calls the SAME rule functions as its backtest (``strategies.noise_area_momentum``,
``strategies.vwap_trend``, ``strategies.rsi_scalp``) on a :class:`~trading_lab.backtest.intraday.Session`
that holds the lookback days and today up to the last closed bar, and reads the cell of the bar
that has just closed. A decision on the close of bar ``i`` is what the backtest fills at the open of
bar ``i + 1``; live, the order goes out a few seconds after that close.

``on_minute(now, sessions, current_exposure)``: ``now`` is an aware time a few seconds after a
minute mark; the bar that has just closed is the one that started a minute before that mark.
``current_exposure`` is the book's exposure per symbol counting working orders (signed fraction of
equity); the RSI rule reads only its sign, as the backtest engine's ``want``.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Protocol

import numpy as np
import pandas as pd

from ..backtest import intraday as ib
from ..strategies import noise_area_momentum as nam
from ..strategies import rsi_scalp as rsi
from ..strategies import vwap_trend as vwt

NY = "America/New_York"


@dataclass
class Target:
    symbol: str
    exposure: float          # fraction of book equity, signed
    price: float             # last price the decision saw
    bar_ts: str              # start of the bar decided on (UTC, ISO)
    reason: str
    inputs: dict = field(default_factory=dict)


class LiveStrategy(Protocol):
    id: str

    def __init__(self, symbols, params): ...

    def on_minute(self, now, sessions: dict[str, ib.Session],
                  current_exposure: dict[str, float]) -> list[Target]: ...


def closed_bar(now) -> tuple[pd.Timestamp, int]:
    """(New York day, index of the bar that closed at the last minute mark) for an aware time."""
    t = pd.Timestamp(now).tz_convert(NY)
    return t.tz_localize(None).normalize(), t.hour * 60 + t.minute - 570 - 1


def bar_ts(day: pd.Timestamp, i: int) -> str:
    start = (day + pd.Timedelta(minutes=570 + int(i))).tz_localize(NY).tz_convert("UTC")
    return start.strftime("%Y-%m-%dT%H:%M:%SZ")


def today_cell(s: ib.Session | None, now) -> tuple[int, int] | None:
    """(row of today, bar index) when the session has today and the bar is inside it, else None."""
    if s is None or not len(s.dates):
        return None
    day, i = closed_bar(now)
    if s.dates[-1] != day or i < 0 or i >= int(s.n_bars[-1]):
        return None
    return len(s.dates) - 1, i


def _f(x) -> float | None:
    x = float(x)
    return None if np.isnan(x) else round(x, 6)


class NoiseAreaMomentum:
    """Zarattini-Aziz-Barbon noise area, checks at HH:00 / HH:30.

    params: ``variant`` (a key of the backtest's VARIANTS: band | vwap | vwap_voltarget), ``leverage``
    (multiplies the exposure; 1.0 is the backtest)."""

    id = "noise_area_momentum"

    def __init__(self, symbols, params=None):
        params = dict(params or {})
        self.symbols = list(symbols)
        name = params.get("variant", "vwap")
        kw = nam.VARIANTS[name][1]
        self.variant = kw["variant"]
        self.leverage = float(params.get("leverage", 1.0))
        self.rule = nam.rule(**kw)
        self._seen: dict[str, pd.Timestamp] = {}

    def on_minute(self, now, sessions, current_exposure):
        out = []
        checks = nam.check_bars()
        for sym in self.symbols:
            s = sessions.get(sym)
            cell = today_cell(s, now)
            if cell is None:
                continue
            d, i = cell
            first_call = self._seen.get(sym) != s.dates[d]
            self._seen[sym] = s.dates[d]
            if i in checks:
                k = i
            elif first_call and (checks <= i).any():
                # started (or restarted) between checks: the last check still stands
                k = int(checks[checks <= i].max())
            else:
                continue
            tgt = self.rule(s)[0]
            e = tgt[d, k]
            if np.isnan(e):
                continue
            e = e * self.leverage
            idx, p, ub, lb = nam.bands(s)
            j = int(np.flatnonzero(idx == k)[0])
            vw = s.session_vwap()[d, k]
            upper_ref = np.fmax(s.day_open[d], s.prev_close[d] - s.dividend[d])
            sigma = ub[d, j] / upper_ref - 1.0
            px = float(p[d, j])
            up, dn = (max(ub[d, j], vw), min(lb[d, j], vw)) if self.variant == "vwap" else (ub[d, j], lb[d, j])
            side = "long" if e > 0 else "short" if e < 0 else "flat"
            where = "above" if px > up else "below" if px < dn else "inside"
            reason = (f"{ib.bar_label(k + 1)} check: price {px:.2f} {where} "
                      f"[{dn:.2f}, {up:.2f}] -> {side}")
            if k != i:
                reason += f" (check of {ib.bar_label(k + 1)} restated at start)"
            out.append(Target(sym, float(e), px, bar_ts(s.dates[d], k), reason, {
                "price": px, "ub": _f(ub[d, j]), "lb": _f(lb[d, j]), "vwap": _f(vw), "sigma": _f(sigma),
                "upper": _f(up), "lower": _f(dn), "day_open": _f(s.day_open[d]),
                "prev_close": _f(s.prev_close[d] - s.dividend[d]), "check": ib.bar_label(k + 1),
                "variant": self.variant}))
        return out


class VwapTrend:
    """Zarattini-Aziz VWAP trend: long above the session VWAP, short below, on every 1-minute close.

    params: ``variant`` = 1min (the only one)."""

    id = "vwap_trend"

    def __init__(self, symbols, params=None):
        params = dict(params or {})
        if params.get("variant", "1min") != "1min":
            raise ValueError(f"vwap_trend variant {params['variant']!r}: only 1min")
        self.symbols = list(symbols)

    def on_minute(self, now, sessions, current_exposure):
        out = []
        for sym in self.symbols:
            s = sessions.get(sym)
            cell = today_cell(s, now)
            if cell is None:
                continue
            d, i = cell
            e = vwt.target(s)[d, i]
            if np.isnan(e):
                continue
            px = float(s.price[d, i])
            vw = float(s.session_vwap()[d, i])
            side = "long" if e > 0 else "short"
            reason = f"close {px:.2f} {'above' if e > 0 else 'below'} session VWAP {vw:.2f} -> {side}"
            out.append(Target(sym, float(e), px, bar_ts(s.dates[d], i), reason,
                              {"price": px, "vwap": _f(vw), "dist_bp": _f((px / vw - 1) * 1e4)}))
        return out


class RsiScalp:
    """RSI(14) scalp: long < 30, short > 70, exit at 50. params: ``variant`` 1min | 5min."""

    id = "rsi_scalp"

    def __init__(self, symbols, params=None):
        params = dict(params or {})
        self.symbols = list(symbols)
        variant = params.get("variant", "5min")
        if variant not in rsi.VARIANTS:
            raise ValueError(f"rsi_scalp variant {variant!r}")
        self.step = int(variant.removesuffix("min"))
        self.rule = rsi.rule(self.step)

    def on_minute(self, now, sessions, current_exposure):
        out = []
        for sym in self.symbols:
            s = sessions.get(sym)
            cell = today_cell(s, now)
            if cell is None:
                continue
            d, i = cell
            if self.step > 1 and i % self.step != self.step - 1:
                continue
            want = np.zeros(len(s.dates))
            want[d] = np.sign(current_exposure.get(sym, 0.0) or 0.0)
            dec = self.rule(s)(i, want)
            if dec is None or np.isnan(dec[0][d]):
                continue
            e = float(dec[0][d])
            r = float(rsi.rsi_minutes(s, self.step)[d, i])
            px = float(s.price[d, i])
            if e == 0:
                reason = f"RSI {r:.1f} crossed {rsi.MID:g}: exit"
            else:
                reason = f"RSI {r:.1f} {'<' if e > 0 else '>'} {rsi.LO if e > 0 else rsi.HI:g} -> {'long' if e > 0 else 'short'}"
            out.append(Target(sym, e, px, bar_ts(s.dates[d], i), reason,
                              {"price": px, "rsi": _f(r), "lo": rsi.LO, "hi": rsi.HI, "mid": rsi.MID,
                               "step": self.step}))
        return out


REGISTRY = {
    "noise_area_momentum": NoiseAreaMomentum,
    "vwap_trend": VwapTrend,
    "rsi_scalp": RsiScalp,
}

# The first three books, as in books.example.toml (used by `live run --dry-run` without a database).
DEFAULT_BOOKS = [
    {"id": "namqqq", "strategy_id": "noise_area_momentum", "symbols": ["QQQ"],
     "params": {"variant": "vwap", "leverage": 1.0}, "capital": 40_000.0},
    {"id": "vwapspy", "strategy_id": "vwap_trend", "symbols": ["SPY"], "params": {"variant": "1min"},
     "capital": 30_000.0},
    {"id": "rsiiwm", "strategy_id": "rsi_scalp", "symbols": ["IWM"], "params": {"variant": "5min"},
     "capital": 30_000.0},
]
