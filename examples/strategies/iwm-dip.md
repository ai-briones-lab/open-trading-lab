# IWM Dip
Backtests: iwm_dip-IWM-5min

**Bets that a quick fall or rise turns back.** About nothing is left after costs.

## What it does
1. Every five minutes it computes the RSI of the last 14 steps, a measure from 0 to 100 of how one-sided the last moves were.
2. Under 30, after a quick fall, it buys IWM. Over 70, after a quick rise, it sells short.
3. It closes the trade when the RSI is back at 50.
4. There is no stop. Everything is closed at the end of the day.

## Result, 2016 to 2025
One-minute bars, the same money in every trade.

| Trades | Average gain, no costs | at 0.01% a side | at 0.02% a side | Won, at 0.01% | t by day, at 0.01% |
|---|---|---|---|---|---|
| 3,072 | +0.021% | +0.001% | -0.019% | 57% | 0.1 |

## What to make of it
It wins more often than it loses and still earns nothing: the losses are larger than the gains. The share of trades won says little by itself.
