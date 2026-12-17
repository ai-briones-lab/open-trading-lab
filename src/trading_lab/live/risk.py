"""Risk gate for one order of one book. Pure checks; the router writes the outcome.

An order that only reduces the book's absolute position on the symbol always passes (a paused book,
a book over its loss limit or its order count must still be able to flatten). An order that adds risk
is blocked when:
- the book is not ``active``;
- the book has sent ``max_orders_per_day`` orders today (New York date);
- the book is down ``max_daily_loss_pct`` or more since the day's start (then the book is also paused and
  flattened; ``Router.enforce_loss_limits`` checks the same limit every minute, order or not);
- gross exposure after the order would exceed ``equity * max_leverage`` (+ ``LEVERAGE_SLACK``).
"""

from __future__ import annotations

from dataclasses import dataclass

LEVERAGE_SLACK = 0.01  # 1 %: prices move between the decision and the check


@dataclass
class RiskResult:
    ok: bool
    reason: str = ""
    pause: bool = False  # the book must be paused and flattened (daily loss)


def is_reducing(position: float, delta: float) -> bool:
    """True when the order moves the position toward zero without crossing it."""
    return position * delta < 0 and abs(delta) <= abs(position) + 1e-9


def check(book: dict, symbol: str, position: float, working: float, delta: float, price: float, *,
          equity: float, day_start_equity: float, orders_today: int, gross_other: float) -> RiskResult:
    """``position`` and ``working`` (signed remaining of open orders) on ``symbol``; ``gross_other``: absolute value
    of the book's positions on its other symbols."""
    current = position + working
    if is_reducing(current, delta):
        return RiskResult(True, "reduces risk")
    if book["status"] != "active":
        return RiskResult(False, f"book is {book['status']}")
    if orders_today >= book["max_orders_per_day"]:
        return RiskResult(False, f"max orders per day reached ({orders_today} >= {book['max_orders_per_day']})")
    if day_start_equity > 0:
        loss_pct = (day_start_equity - equity) / day_start_equity * 100
        if loss_pct >= book["max_daily_loss_pct"]:
            return RiskResult(False, f"daily loss {loss_pct:.2f}% >= {book['max_daily_loss_pct']:g}%: book paused",
                              pause=True)
    if price is None or price <= 0:
        return RiskResult(False, "no price to check exposure")
    gross_after = abs(current + delta) * price + gross_other
    limit = max(equity, 0.0) * book["max_leverage"]
    if gross_after > limit * (1 + LEVERAGE_SLACK):
        return RiskResult(False, f"gross exposure {gross_after:,.0f} > equity x max_leverage {limit:,.0f}")
    return RiskResult(True)
