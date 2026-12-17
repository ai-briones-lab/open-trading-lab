"""Faber (2007), "A quantitative approach to tactical asset allocation": five asset classes at 20%
each (SPY, EFA, IEF, VNQ, DBC); each held only while its month-end close is above its 10-month
simple average of month-end closes, otherwise that 20% is in cash (BIL).

Run: `python -m trading_lab.strategies.gtaa [--final]` (default: development span to trials.md).
"""

from __future__ import annotations

import pandas as pd

from trading_lab.strategies import etf_alloc as ea

NAME = "gtaa"
TITLE = "Faber GTAA: five asset classes with a 10-month moving-average filter"
ASSETS = ["SPY", "EFA", "IEF", "VNQ", "DBC"]


def weights(panel: pd.DataFrame, assets=ASSETS, months: int = 10, timing: bool = True, cash: str | None = ea.CASH,
            start=ea.START) -> pd.DataFrame:
    """timing=False: the plain equal-weight version, rebalanced monthly. cash=None leaves the
    timed-out weight uninvested (earns the risk-free rate in the engine) instead of buying BIL."""
    dates = ea.decision_dates(panel, start)
    base = pd.DataFrame(1.0 / len(assets), index=dates, columns=assets)
    if not timing:
        return base
    sig = ea.above_sma(panel, months).reindex(dates)[assets]
    if sig.isna().any().any():
        raise ValueError("10-month average not available at some decision date")
    w = base * sig
    if cash is not None:
        w[cash] = 1.0 - w.sum(axis=1)
    return w


RULES = """- Assets SPY, EFA, IEF, VNQ, DBC, 20% each.
- `GTAA timing`: at each month end, an asset whose adjusted close is above the mean of its last 10 month-end adjusted
  closes (current month included) gets 20%; otherwise its 20% goes to BIL.
- `GTAA timing, cash uninvested`: the same, but the timed-out 20% is left as cash earning the risk-free rate
  (checks that BIL vs plain cash does not matter).
- `GTAA buy-and-hold`: the five at 20% each, rebalanced monthly (Faber's own benchmark)."""


def variants(panel):
    return [
        ("GTAA timing", "SPY EFA IEF VNQ DBC 20% each, close > 10-month SMA else BIL", weights(panel), ""),
        ("GTAA timing, cash uninvested", "as GTAA timing, timed-out weight uninvested (RF)", weights(panel, cash=None),
         "check of BIL vs cash"),
        ("GTAA buy-and-hold", "the five at 20%, monthly rebalance", weights(panel, timing=False), "benchmark"),
    ]


def main(argv=None) -> None:
    ea.cli(NAME, TITLE, RULES, variants, argv=argv)


if __name__ == "__main__":
    main()
