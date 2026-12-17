"""RSI(14) scalping: buy oversold, sell overbought, exit at 50.

Rules as implemented (fixed before any run)
-------------------------------------------
- Wilder's RSI(14) of closes of regular-session bars, one continuous series across
  days (minutes without a trade use the carried price).
- When flat: long 1x on a close with RSI < 30, short 1x on a close with RSI > 70,
  at the next 1-minute open. Exit a long on the first close with RSI >= 50 (a short
  on RSI <= 50), at the next open. No stop. Flat at the close.
- ``1min``: RSI and decisions on 1-minute closes. ``5min``: on 5-minute closes,
  filled at the next 1-minute open.

Run: ``python -m trading_lab.strategies.rsi_scalp [--holdout]``
"""

from __future__ import annotations

import sys

import numpy as np

from ..backtest import fast as F
from ..backtest import intraday as ib

STRATEGY = "rsi_scalp"
PERIOD, LO, HI, MID = 14, 30.0, 70.0, 50.0


def rsi_minutes(s: ib.Session, step: int) -> np.ndarray:
    if step == 1:
        r = F.continuous(s.price, F.valid_mask(s), F.rsi(PERIOD))
        r[~s.exists] = np.nan
        return r
    return F.to_minutes(F.continuous(F.bars5(s)[3], F.valid_mask(s, 5), F.rsi(PERIOD)))


def rule(step: int):
    def f(s: ib.Session) -> F.Decide:
        R = rsi_minutes(s, step)
        D = len(s.dates)

        def decide(i, want):
            r = R[:, i]
            if np.isnan(r).all():
                return None
            tgt = np.full(D, np.nan)
            with np.errstate(invalid="ignore"):
                tgt[(want == 0) & (r < LO)] = 1.0
                tgt[(want == 0) & (r > HI)] = -1.0
                tgt[((want > 0) & (r >= MID)) | ((want < 0) & (r <= MID))] = 0.0
            return tgt, None, None, None
        return decide
    return f


VARIANTS = {
    "1min": ("RSI(14) 1-min: long <30, short >70, exit at 50", rule(1)),
    "5min": ("RSI(14) 5-min: long <30, short >70, exit at 50", rule(5)),
}

if __name__ == "__main__":
    from . import _fast_runner as FR
    if "--holdout" in sys.argv:
        FR.holdout(STRATEGY, __doc__.split("Run:")[0], VARIANTS)
    else:
        FR.develop(STRATEGY, VARIANTS)
