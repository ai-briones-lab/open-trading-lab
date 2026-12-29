# QQQ Range
Backtests: qqq_range-QQQ-vwap, qqq_range-QQQ-band

**Follows a day that moves more than usual.** When QQQ leaves the range that is normal for that time of day, it goes along until the close.

## What it does
1. For each half hour it knows how far QQQ usually is from its opening price, from the last 14 days.
2. Every half hour from 10:00 to 15:30 it looks at the price.
3. Above that range, and above the day's average price (VWAP), it buys. Below both, it sells short. Otherwise it holds nothing.
4. Everything is closed at the end of the day.

The rules are those of a published paper (Zarattini, Aziz and Barbon, 2024), not tuned.

## Result, 2016 to 2025
One-minute bars, the same money in every trade.

| Out when the price comes back to | Trades | Average gain, no costs | at 0.01% a side | at 0.02% a side | Won | t by day, at 0.01% |
|---|---|---|---|---|---|---|
| the average price | 2,130 | +0.058% | +0.038% | +0.018% | 39% | 3.0 |
| the edge of the range | 2,076 | +0.059% | +0.039% | +0.019% | 39% | 2.9 |

## What to make of it
- It earned less than QQQ itself. What speaks for it is that its days have little to do with those of QQQ.
- The median trade loses. Without the best 1% of the trades the average is +0.007%: a few big days make the result.
- Half of the gain is gone at 0.02% a side. Minute bars only sort ideas: they do not show the spread or the price an order really gets.
- It is published, so others trade it too.
