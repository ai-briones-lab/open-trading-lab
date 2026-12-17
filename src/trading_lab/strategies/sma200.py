"""200-day moving-average timing on one index ETF (Faber, "A Quantitative Approach to Tactical
Asset Allocation", 2007, applied to a single index).

Rule: hold the ETF when its close is above its 200-day simple average, cash otherwise. Faber
checks at month ends only (`monthly`); the `daily` variant checks every close. Trades at the
next open.

Run: `python -m trading_lab.strategies.sma200 [--final | --report-only] [panel]`.
"""

from __future__ import annotations

import sys

import pandas as pd

from trading_lab import backtest as bt
from trading_lab.strategies import timing as tm

NAME = "sma200"
TITLE = "200-day moving-average timing on index ETFs"


def weights(panel: pd.DataFrame, symbol: str = "SPY", n: int = 200, check: str = "monthly", start=None) -> pd.DataFrame:
    close = tm.closes(panel, symbol)
    start = start or tm.start_date(panel, symbol)
    sig = (close > tm.sma(close, n)).astype(float).where(tm.sma(close, n).notna())
    if check == "monthly":
        me = bt.month_ends(panel).intersection(sig.index)
        sig = sig.reindex(me.union([start])).sort_index()
        sig = sig.ffill()  # the start row (if not a month end) carries its own signal
        sig.loc[start] = float(close.loc[start] > tm.sma(close, n).loc[start])
    elif check != "daily":
        raise ValueError("check must be 'monthly' or 'daily'")
    return tm.changes(sig, start, symbol)


RULES = """- 200-day simple average of adjusted closes.
- `monthly` (Faber): at each month's last session, weight 1 if close > SMA(200) else 0; held through the month.
  The common start date also gets a row with that day's signal.
- `daily`: the same test at every close.
- Both trade at the next session's open. Cash earns the risk-free rate."""

VARIANTS = [
    {"label": "monthly", "runner": tm.weights_runner(weights, {"check": "monthly"}, execution="next_open"),
     "settings": "close>SMA200 checked at month ends, execution=next_open"},
    {"label": "daily", "runner": tm.weights_runner(weights, {"check": "daily"}, execution="next_open"),
     "settings": "close>SMA200 checked daily, execution=next_open"},
]


def main(argv=None) -> None:
    tm.cli(NAME, TITLE, RULES, VARIANTS, sys.argv[1:] if argv is None else argv)


if __name__ == "__main__":
    main()
