"""Brokers: the protocol the router uses, Alpaca (paper account), and a fake for tests and dry runs.

All dicts are plain: floats for quantities and prices, ISO UTC text (``...Z``) for times,
except ``clock()`` whose ``next_open`` / ``next_close`` / ``timestamp`` are aware datetimes.
"""

from __future__ import annotations

import itertools
from datetime import datetime, timedelta, timezone
from typing import Protocol, runtime_checkable

from ..alpaca import AlpacaClient, AlpacaError

OPEN_STATES = ("new", "accepted", "pending_new", "partially_filled", "pending_cancel", "pending_replace",
               "accepted_for_bidding", "held", "calculated", "done_for_day", "stopped", "suspended")


def iso_z(value) -> str | None:
    """Any ISO time (or aware datetime) -> ``YYYY-MM-DDTHH:MM:SS(.ffffff)Z`` in UTC."""
    if value is None or value == "":
        return None
    if isinstance(value, datetime):
        dt = value
    else:
        s = str(value).replace("Z", "+00:00")
        # Alpaca sends nanoseconds; fromisoformat takes at most microseconds
        if "." in s:
            head, rest = s.split(".", 1)
            frac = "".join(itertools.takewhile(str.isdigit, rest))
            s = f"{head}.{frac[:6].ljust(6, '0')}{rest[len(frac):]}"
        dt = datetime.fromisoformat(s)
    if dt.tzinfo is None:
        dt = dt.replace(tzinfo=timezone.utc)
    dt = dt.astimezone(timezone.utc)
    fmt = "%Y-%m-%dT%H:%M:%S.%fZ" if dt.microsecond else "%Y-%m-%dT%H:%M:%SZ"
    return dt.strftime(fmt)


def _aware(value) -> datetime:
    return datetime.fromisoformat(iso_z(value).replace("Z", "+00:00"))


def _f(value, default=None):
    return default if value is None or value == "" else float(value)


@runtime_checkable
class Broker(Protocol):
    def clock(self) -> dict: ...
    def account(self) -> dict: ...
    def positions(self) -> dict[str, float]: ...
    def submit(self, client_order_id, symbol, side, qty, type="market", tif="day", limit_price=None) -> dict: ...
    def order(self, client_order_id) -> dict | None: ...
    def cancel(self, client_order_id) -> None: ...
    def fills(self, after: str | None) -> list[dict]: ...
    def quotes(self, symbols: list[str]) -> dict[str, dict]: ...


def _order_dict(o: dict) -> dict:
    return {
        "id": o.get("id"),
        "client_order_id": o.get("client_order_id"),
        "symbol": o.get("symbol"),
        "side": o.get("side"),
        "qty": _f(o.get("qty"), 0.0),
        "status": o.get("status"),
        "filled_qty": _f(o.get("filled_qty"), 0.0),
        "filled_avg_price": _f(o.get("filled_avg_price")),
        "submitted_at": iso_z(o.get("submitted_at")),
        "updated_at": iso_z(o.get("updated_at")),
        "raw": o,
    }


class AlpacaBroker:
    """The Alpaca trading API (paper by default: ``Settings.trading_url``) and IEX quotes."""

    def __init__(self, client: AlpacaClient, feed: str = "iex"):
        self.client = client
        self.feed = feed
        self.t = client.settings.trading_url
        self.d = client.settings.data_url

    @classmethod
    def from_env(cls, env_file=None, data_dir=None) -> "AlpacaBroker":
        from ..config import Settings
        return cls(AlpacaClient(Settings.from_env(env_file, data_dir)))

    def clock(self) -> dict:
        c = self.client.get(f"{self.t}/v2/clock")
        return {"is_open": bool(c["is_open"]), "next_open": _aware(c["next_open"]),
                "next_close": _aware(c["next_close"]), "timestamp": _aware(c["timestamp"])}

    def account(self) -> dict:
        a = self.client.get(f"{self.t}/v2/account")
        return {"equity": _f(a.get("equity"), 0.0), "cash": _f(a.get("cash"), 0.0),
                "buying_power": _f(a.get("buying_power"), 0.0), "status": a.get("status")}

    def positions(self) -> dict[str, float]:
        out = {}
        for p in self.client.get(f"{self.t}/v2/positions"):
            q = abs(float(p["qty"]))
            out[p["symbol"]] = -q if p.get("side") == "short" else q
        return out

    def submit(self, client_order_id, symbol, side, qty, type="market", tif="day", limit_price=None) -> dict:
        body = {"symbol": symbol, "qty": f"{float(qty):g}", "side": side, "type": type, "time_in_force": tif,
                "client_order_id": client_order_id}
        if limit_price is not None:
            body["limit_price"] = f"{float(limit_price):.2f}"
        try:
            return _order_dict(self.client.send("POST", f"{self.t}/v2/orders", json=body))
        except AlpacaError as e:
            # 4xx: the broker refused it (nothing was placed). Otherwise the outcome is unknown: ask by our id.
            if e.status_code is not None and 400 <= e.status_code < 500:
                raise
            found = self.order(client_order_id)
            if found is None:
                raise
            return found

    def order(self, client_order_id) -> dict | None:
        try:
            o = self.client.get(f"{self.t}/v2/orders:by_client_order_id", {"client_order_id": client_order_id})
        except AlpacaError as e:
            if e.status_code == 404:
                return None
            raise
        return _order_dict(o)

    def cancel(self, client_order_id) -> None:
        o = self.order(client_order_id)
        if o is None or o["status"] not in OPEN_STATES:
            return
        try:
            self.client.send("DELETE", f"{self.t}/v2/orders/{o['id']}")
        except AlpacaError as e:
            if e.status_code not in (404, 422):  # gone, or no longer cancelable (filled meanwhile)
                raise

    def fills(self, after: str | None) -> list[dict]:
        """Account activities of type FILL after ``after`` (ISO), oldest first."""
        params = {"direction": "asc", "page_size": 100}
        if after:
            params["after"] = after
        out = []
        while True:
            page = self.client.get(f"{self.t}/v2/account/activities/FILL", dict(params))
            for a in page:
                out.append({"exec_id": a["id"], "order_id": a["order_id"], "symbol": a["symbol"],
                            "side": "sell" if a["side"] in ("sell", "sell_short") else "buy",
                            "qty": float(a["qty"]), "price": float(a["price"]),
                            "ts": iso_z(a["transaction_time"]), "cum_qty": _f(a.get("cum_qty")),
                            "leaves_qty": _f(a.get("leaves_qty")), "type": a.get("type")})
            if len(page) < params["page_size"]:
                return out
            params["page_token"] = page[-1]["id"]

    def quotes(self, symbols: list[str]) -> dict[str, dict]:
        if not symbols:
            return {}
        snaps = self.client.get(f"{self.d}/v2/stocks/snapshots", {"symbols": ",".join(symbols), "feed": self.feed})
        out = {}
        for sym, s in (snaps or {}).items():
            if not s:
                continue
            q = s.get("latestQuote") or {}
            t = s.get("latestTrade") or {}
            out[sym] = {"bid": _f(q.get("bp")) or None, "ask": _f(q.get("ap")) or None, "last": _f(t.get("p")),
                        "ts": iso_z(q.get("t") or t.get("t"))}
        return out


class FakeBroker:
    """In-memory broker for tests and dry runs.

    Market orders fill at ``prices[symbol]`` (+/- half ``spread``) when submitted, unless:
    ``reject_next`` (the next submit raises), ``partial`` (fraction filled at submit, the rest on ``step()``),
    ``delay`` (nothing fills until ``step()``), ``activity_lag`` (fills appear in ``fills()`` only after that
    many calls). ``submitted`` keeps every order sent, for assertions.
    """

    def __init__(self, prices: dict[str, float] | None = None, spread: float = 0.02, cash: float = 100_000.0,
                 now=None):
        self.prices = dict(prices or {})
        self.spread = spread
        self.cash = cash
        self.pos: dict[str, float] = {}
        self.orders: dict[str, dict] = {}
        self.activities: list[dict] = []
        self.submitted: list[dict] = []
        self.reject_next: str | None = None
        self.partial: float | None = None
        self.delay = False
        self.activity_lag = 0
        self._lagged: list[tuple[int, dict]] = []
        self._fills_calls = 0
        self._ids = itertools.count(1)
        self.is_open = True
        self.now = now or (lambda: datetime.now(timezone.utc))

    # helpers for tests
    def set_price(self, symbol, price):
        self.prices[symbol] = float(price)

    def step(self) -> None:
        """Fill whatever is still working."""
        for o in self.orders.values():
            if o["status"] in ("accepted", "partially_filled"):
                self._fill(o, o["qty"] - o["filled_qty"])

    def _px(self, symbol, side):
        p = self.prices[symbol]
        return p + self.spread / 2 if side == "buy" else p - self.spread / 2

    def _fill(self, o, qty):
        if qty <= 0:
            return
        px = self._px(o["symbol"], o["side"])
        s = qty if o["side"] == "buy" else -qty
        tot = o["filled_qty"] + qty
        o["filled_avg_price"] = ((o["filled_avg_price"] or 0.0) * o["filled_qty"] + px * qty) / tot
        o["filled_qty"] = tot
        o["status"] = "filled" if tot >= o["qty"] - 1e-9 else "partially_filled"
        self.pos[o["symbol"]] = self.pos.get(o["symbol"], 0.0) + s
        if abs(self.pos[o["symbol"]]) < 1e-9:
            del self.pos[o["symbol"]]
        self.cash -= s * px
        act = {"exec_id": f"x{next(self._ids)}", "order_id": o["id"], "symbol": o["symbol"], "side": o["side"],
               "qty": qty, "price": px, "ts": iso_z(self.now()), "cum_qty": tot, "leaves_qty": o["qty"] - tot,
               "type": "fill" if o["status"] == "filled" else "partial_fill"}
        self._lagged.append((self._fills_calls + self.activity_lag, act))

    # protocol
    def clock(self) -> dict:
        now = self.now()
        return {"is_open": self.is_open, "next_open": now + timedelta(hours=1), "next_close": now + timedelta(hours=2),
                "timestamp": now}

    def account(self) -> dict:
        eq = self.cash + sum(q * self.prices.get(s, 0.0) for s, q in self.pos.items())
        return {"equity": eq, "cash": self.cash, "buying_power": 2 * eq, "status": "ACTIVE"}

    def positions(self) -> dict[str, float]:
        return dict(self.pos)

    def submit(self, client_order_id, symbol, side, qty, type="market", tif="day", limit_price=None) -> dict:
        if client_order_id in self.orders:
            raise AlpacaError("client_order_id must be unique", 422)
        if self.reject_next:
            msg, self.reject_next = self.reject_next, None
            raise AlpacaError(msg, 403)
        o = {"id": f"b{next(self._ids)}", "client_order_id": client_order_id, "symbol": symbol, "side": side,
             "qty": float(qty), "status": "accepted", "filled_qty": 0.0, "filled_avg_price": None,
             "type": type, "tif": tif, "limit_price": limit_price, "submitted_at": iso_z(self.now())}
        self.orders[client_order_id] = o
        self.submitted.append(dict(o))
        if not self.delay:
            self._fill(o, o["qty"] if self.partial is None else float(int(o["qty"] * self.partial)))
        return self._view(o)

    @staticmethod
    def _view(o):
        return {k: o[k] for k in ("id", "client_order_id", "symbol", "side", "qty", "status", "filled_qty",
                                  "filled_avg_price", "submitted_at")}

    def order(self, client_order_id) -> dict | None:
        o = self.orders.get(client_order_id)
        return self._view(o) if o else None

    def cancel(self, client_order_id) -> None:
        o = self.orders.get(client_order_id)
        if o and o["status"] in ("accepted", "partially_filled"):
            o["status"] = "canceled"

    def fills(self, after: str | None) -> list[dict]:
        self._fills_calls += 1
        out = [a for due, a in self._lagged if due < self._fills_calls]
        self.activities.extend(out)
        self._lagged = [(d, a) for d, a in self._lagged if d >= self._fills_calls]
        return [a for a in self.activities if after is None or a["ts"] > after]

    def quotes(self, symbols: list[str]) -> dict[str, dict]:
        return {s: {"bid": self.prices[s] - self.spread / 2, "ask": self.prices[s] + self.spread / 2,
                    "last": self.prices[s], "ts": iso_z(self.now())} for s in symbols if s in self.prices}
