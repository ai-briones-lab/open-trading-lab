"""Yardsticks: 60% SPY / 40% AGG, and 60% SPY / 40% IEF, rebalanced at every month end.

Run: `python -m trading_lab.strategies.sixty_forty [--final]` (default: development span to trials.md).
"""

from __future__ import annotations

import pandas as pd

from trading_lab.strategies import etf_alloc as ea

NAME = "sixty_forty"
TITLE = "60/40 yardsticks (SPY with AGG or IEF), monthly rebalance"


def weights(panel: pd.DataFrame, bond: str = "AGG", equity: float = 0.6, start=ea.START) -> pd.DataFrame:
    return ea.static({"SPY": equity, bond: 1.0 - equity}, panel, start)


RULES = """- `60/40 SPY/AGG`: 60% SPY, 40% AGG, back to target at every month end (traded next open).
- `60/40 SPY/IEF`: the same with IEF (7-10y Treasuries) as the bond leg.
- `SPY buy-and-hold`: SPY bought at the first open after the start, never traded."""


def variants(panel):
    return [
        ("60/40 SPY/AGG", "60 SPY / 40 AGG, monthly", weights(panel, "AGG"), ""),
        ("60/40 SPY/IEF", "60 SPY / 40 IEF, monthly", weights(panel, "IEF"), ""),
    ]


def main(argv=None) -> None:
    ea.cli(NAME, TITLE, RULES, variants, argv=argv)


if __name__ == "__main__":
    main()
