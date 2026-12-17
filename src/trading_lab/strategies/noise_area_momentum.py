"""Noise-area intraday momentum: Zarattini, Aziz and Barbon (2024), "Beat the market:
an effective intraday momentum strategy for S&P500 ETF (SPY)".

Rules as implemented (from memory of the paper; every assumption marked)
------------------------------------------------------------------------
- Move from the open at minute t of day d: |P(d,t) / Open(d) - 1|, with P the last
  traded price at t (close of the bar ending at t, carried forward over missing
  minutes) and Open the 09:30 bar's open.
- sigma(d,t): mean of that move at the same time of day over the previous 14
  trading days (d-14 ... d-1). [Assumption: at least 10 of the 14 values must
  exist; half days lack the afternoon and are skipped by the mean.]
- Noise area: UB(d,t) = max(Open(d), Close(d-1)) * (1 + sigma(d,t)),
  LB(d,t) = min(Open(d), Close(d-1)) * (1 - sigma(d,t)). Close(d-1) is the previous
  regular-session close less a dividend going ex today. Band multiplier 1 (paper's).
- Checks only at HH:00 and HH:30, from 10:00 to 15:30 (to 12:30 on early closes),
  on the close of the bar ending at that time; the order fills at the open of the
  next bar (e.g. the 10:00 bar). [Assumption: the first check is 10:00, so the
  first half hour is never traded.]
- ``band`` variant (the prompt's rule): at each check, long if P > UB, short if
  P < LB, flat otherwise, i.e. exit when the price crosses back into the noise
  area; a cross from above UB to below LB reverses.
- ``vwap`` variant (the paper's trailing stop): long if P > max(UB, VWAP), short if
  P < min(LB, VWAP), flat otherwise. VWAP is the regular-session VWAP up to t from
  the 1-minute bars. [Assumption: VWAP enters the entry condition too, so that a
  position is never opened at a check that would immediately stop it out; the
  stop is checked at the same 30-minute times, not intrabar.]
- Exit at the session close at the latest. One instrument, no overnight holding.
- Sizing, base: 1x equity. ``vwap_voltarget`` variant (the paper's dynamic sizing):
  exposure = min(4, 2% / sigma_daily), sigma_daily = standard deviation of the
  last 14 daily close-to-close returns (known before the open). [The paper's
  per-share commission and slippage are replaced by bp-per-side costs on the
  leveraged notional; the paper rounds to whole shares, we do not.]
- The paper's test: SPY 2007-2024. Here: SPY, QQQ, IWM, DIA 2016 on (first 14
  days used for the lookback).

Run: ``python -m trading_lab.strategies.noise_area_momentum [--holdout]``
"""

from __future__ import annotations

import argparse

import numpy as np
import pandas as pd

from ..backtest import intraday as ib
from . import _runner as R

STRATEGY = "noise_area_momentum"
LOOKBACK = 14
MIN_OBS = 10
TARGET_VOL = 0.02
MAX_LEV = 4.0


def check_bars() -> np.ndarray:
    return np.array([ib.bar_end(f"{h:02d}:{m:02d}") for h in range(10, 16) for m in (0, 30)])


def bands(s: ib.Session, lookback: int = LOOKBACK, mult: float = 1.0):
    idx = check_bars()
    p = s.price[:, idx]
    move = np.abs(p / s.day_open[:, None] - 1.0)
    roll = pd.DataFrame(move).rolling(lookback, min_periods=MIN_OBS)
    sigma = roll.mean().shift(1).to_numpy() * mult
    ref_prev = s.prev_close - s.dividend
    upper_ref = np.fmax(s.day_open, ref_prev)   # fmax: the first day has no previous close
    lower_ref = np.fmin(s.day_open, ref_prev)
    ub = upper_ref[:, None] * (1 + sigma)
    lb = lower_ref[:, None] * (1 - sigma)
    return idx, p, ub, lb


def daily_sigma(s: ib.Session, lookback: int = LOOKBACK) -> np.ndarray:
    r = s.close_to_close()
    return r.rolling(lookback, min_periods=lookback).std().shift(1).to_numpy()


def rule(variant: str = "band", voltarget: bool = False):
    def f(s: ib.Session):
        idx, p, ub, lb = bands(s)
        if variant == "band":
            up, dn = ub, lb
        elif variant == "vwap":
            vw = s.session_vwap()[:, idx]
            up, dn = np.fmax(ub, vw), np.fmin(lb, vw)
        else:
            raise ValueError(variant)
        with np.errstate(invalid="ignore"):
            sig = np.where(p > up, 1.0, np.where(p < dn, -1.0, 0.0))
        sig[np.isnan(ub) | np.isnan(p)] = np.nan
        if voltarget:
            lev = np.minimum(MAX_LEV, TARGET_VOL / daily_sigma(s))
            sig = sig * lev[:, None]
        tgt = np.full((len(s.dates), ib.NBARS), np.nan)
        tgt[:, idx] = sig
        # no check at or after the session end (early closes): the last check is 30 min before it
        tgt[np.arange(ib.NBARS)[None, :] > (s.n_bars - 31)[:, None]] = np.nan
        return tgt, None, None
    return f


VARIANTS = {
    "band": ("checks every 30 min 10:00-15:30: long above UB, short below LB, flat inside; exit at close; 1x",
             dict(variant="band")),
    "vwap": ("as band, with the VWAP trailing stop: long above max(UB, VWAP), short below min(LB, VWAP); 1x",
             dict(variant="vwap")),
    "vwap_voltarget": ("as vwap, exposure min(4, 2% / 14-day daily vol)", dict(variant="vwap", voltarget=True)),
}


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--holdout", action="store_true", help="the single final run on 2023->")
    ap.add_argument("--variant", choices=list(VARIANTS), nargs="*", default=list(VARIANTS))
    a = ap.parse_args(argv)
    if a.holdout:
        res = []
        for v in a.variant:
            text, kw = VARIANTS[v]
            trades, table = R.final_report_pieces(STRATEGY, v, rule(**kw), text, v)
            res.append((v, text, trades, table))
        print(R.write_report(STRATEGY, __doc__.split("Run:")[0], res))
        return
    for v in a.variant:
        text, kw = VARIANTS[v]
        trades, table = R.run_variant(rule(**kw))
        R.log_trial(STRATEGY, v, text, table)
        print(v)
        print(R.fmt_table(table))


if __name__ == "__main__":
    main()
