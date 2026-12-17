"""Cross-sectional momentum (Jegadeesh and Titman 1993; the 12-1 form of Fama-French UMD).

Score at each month end t: adjusted close at the previous month end / adjusted close twelve month
ends ago, minus 1 (the return from 12 months to 1 month before t, skipping the last month).
Universe: index members with a close on t. Monthly rebalance, next-open execution.

Run: `python -m trading_lab.strategies.momentum_12_1 [--final | --report-only]`.
"""

from __future__ import annotations

import sys

import pandas as pd

from trading_lab.strategies import _factors as fx

NAME = "momentum_12_1"
TITLE = "12-1 momentum on S&P 500 members (Jegadeesh-Titman)"


def scores(panel: pd.DataFrame, start=fx.START) -> pd.DataFrame:
    return fx.momentum_scores(panel, start, lookback=12, skip=1)


def weights(panel: pd.DataFrame, kind: str = "long_q", start=fx.START) -> pd.DataFrame:
    """kind: long_q (top quintile), long_d (top decile), ls_q (top minus bottom quintile)."""
    s = scores(panel, start)
    return fx.select(s, kind, fx.members(panel))


RULES = """- Score at month end t = P(month end t-1) / P(month end t-12) - 1, adjusted closes (12-1 momentum).
  A stock needs a close on both month ends and on t, and must be an index member on t.
- `top_quintile`: highest 20% of scores (floor(n x 0.2), about 100 stocks), equal weight.
- `top_decile`: highest 10% (about 50), equal weight.
- `long_short_quintile`: +1 equal weight in the top quintile, -1 in the bottom quintile (dollar neutral).
- Rebalanced at every month end from 2017-01-31; trades at the next open. Weights drift within the month."""

VARIANTS = [
    fx.Variant("top_quintile", "12-1 momentum, top 20%, EW, monthly", lambda p: weights(p, "long_q")),
    fx.Variant("top_decile", "12-1 momentum, top 10%, EW, monthly", lambda p: weights(p, "long_d")),
    fx.Variant("long_short_quintile", "12-1 momentum, top minus bottom 20%, 1/1, monthly",
               lambda p: weights(p, "ls_q"), kind="ls"),
]


def main(argv=None) -> None:
    fx.cli(NAME, TITLE, RULES, VARIANTS, sys.argv[1:] if argv is None else argv)


if __name__ == "__main__":
    main()
