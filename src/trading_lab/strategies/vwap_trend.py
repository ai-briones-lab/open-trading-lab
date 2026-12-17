"""VWAP trend: Zarattini and Aziz (2023), "Volume Weighted Average Price (VWAP): the
holy grail for day trading systems".

Rules as implemented (from memory of the paper; assumptions marked)
------------------------------------------------------------------
- On the close of every 1-minute bar of the regular session, from the first
  (09:30) bar on: long 1x if the close is above the session VWAP up to that bar,
  short 1x if below; unchanged if equal. A change reverses the position at the
  next bar's open. [The paper trades from the first bar; the first decision is on
  the close of the 09:30 bar and fills at the 09:31 open.]
- Session VWAP: cumulative sum of (bar VWAP x volume) / cumulative volume over the
  regular-session 1-minute bars (Alpaca's per-bar VWAP).
- No decision on a minute without a bar. Flat at the close.

Run: ``python -m trading_lab.strategies.vwap_trend [--holdout]``
"""

from __future__ import annotations

import sys

import numpy as np

from ..backtest import fast as F
from ..backtest import intraday as ib

STRATEGY = "vwap_trend"


def target(s: ib.Session) -> np.ndarray:
    vw = s.session_vwap()
    with np.errstate(invalid="ignore"):
        sig = np.sign(s.price - vw)
    sig[sig == 0] = np.nan
    sig[~s.exists] = np.nan
    return sig


def rule(s: ib.Session) -> F.Decide:
    return F.from_target(target(s))


VARIANTS = {"1min": ("1-minute closes vs session VWAP, always in, reverse on each cross, from 09:31", rule)}

if __name__ == "__main__":
    from . import _fast_runner as FR
    if "--holdout" in sys.argv:
        FR.holdout(STRATEGY, __doc__.split("Run:")[0], VARIANTS)
    else:
        FR.develop(STRATEGY, VARIANTS)
