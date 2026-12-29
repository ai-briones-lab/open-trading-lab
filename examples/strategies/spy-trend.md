# SPY Trend
Backtests: spy_trend-SPY-1min

**Always on the side of the day's average price.** A good test of the engine, because it trades often. It has no edge after costs.

## What it does
1. At the end of every minute it compares SPY with the average price paid that day (VWAP).
2. Above the average it holds SPY, below it is short.
3. Each time the price crosses the average, it turns around at the next minute, about 17 times a day.
4. Everything is closed at the end of the day.

The rules are those of a published paper (Zarattini and Aziz, 2023), not tuned.

## Result, 2016 to 2025
One-minute bars, the same money in every trade.

| Trades | Average gain, no costs | at 0.01% a side | at 0.02% a side | Won, at 0.01% | t by day, at 0.01% |
|---|---|---|---|---|---|
| 43,275 | +0.002% | -0.018% | -0.038% | 13% | -17.0 |

## What to make of it
A purchase and a sale may cost no more than 0.002% together, which no one gets. Look at costs before anything else.
