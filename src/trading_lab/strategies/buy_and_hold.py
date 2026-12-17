"""Worked example of the strategy convention: buy and hold, monthly rebalanced to equal weights.

Convention every strategy module follows:
- `weights(panel, **params) -> DataFrame`: index = decision dates (panel sessions), columns =
  sids, values = target weights. Uses only data known at each row's close; never `shift(-k)`.
- `main()`: loads the panel, builds the weights, runs `backtest.run` (default next-open
  execution and costs), and writes the report to `results/<name>/`.
Run: `python -m trading_lab.strategies.buy_and_hold`.
"""

from __future__ import annotations

from pathlib import Path

import pandas as pd

from trading_lab import backtest as bt

NAME = "buy_and_hold"


def weights(panel: pd.DataFrame, sids: list[str] | None = None, rebalance: str = "monthly") -> pd.DataFrame:
    """Equal weight over `sids` (default: every sid in the panel).

    rebalance="monthly": back to 1/n at each month end, among sids with a close that day;
    rebalance="never": a single row on the first session when all sids trade, then drift.
    """
    close = bt.wide(panel, "adj_close")
    if sids is not None:
        close = close[sids]
    alive = close.notna()
    if rebalance == "never":
        first = alive.all(axis=1).idxmax()
        return pd.DataFrame(1.0 / close.shape[1], index=[first], columns=close.columns)
    dates = bt.month_ends(panel)
    a = alive.loc[dates].astype(float)
    return a.div(a.sum(axis=1).where(lambda n: n > 0), axis=0).fillna(0.0)


def main(panel_name: str = "fixture28") -> None:
    panel = bt.load_panel(panel_name)
    w = weights(panel)
    res = bt.run(w, panel)
    out = Path("results") / NAME
    bt.report(res, out, f"Equal weight, monthly rebalance ({panel_name})",
              notes=f"Every sid of the `{panel_name}` panel, rebalanced to 1/n at each month end.")
    print(bt.summary(res)["metrics"].round(3).to_string())
    print(f"report: {out / 'report.md'}")


if __name__ == "__main__":
    main()
