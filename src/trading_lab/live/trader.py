"""The trading loop: each minute, bars -> strategies -> target quantities -> router.

``Trader(ledger, router, broker, feed, clock).run()``:

- outside the session it sleeps until the next open (``broker.clock()``, checked at least every
  15 minutes), no busy loop;
- in the session, a few seconds after each minute mark: ``feed.update``, then for each active book
  its strategy's targets; ``target_qty`` = exposure x book equity / price, rounded toward zero to
  whole shares. A book acts only when the target's side differs from what it holds or has ordered
  (position + working orders): the backtests never resize an open position, and this keeps a
  restart from sending anything twice (all state comes from the ledger and the broker);
- ``router.poll()`` every ~2 s; every minute ``ledger.snapshot``, ``router.reconcile``,
  ``router.process_controls``, ``ledger.heartbeat("trader", ...)``;
- two minutes before the close (15:58 New York, 12:58 on early closes) every book is flattened and
  no new decision is taken that day;
- an exception in one book is logged and alerted, the other books go on.

``--dry-run`` (see ``cli.py``) runs the same loop on :class:`MemoryLedger` and :class:`PrintRouter`:
books and positions are read once from the database when it can be read (else the default
books), decisions are printed and filled at once in memory; nothing is written and no order is sent.
"""

from __future__ import annotations

import json
import logging
import math
import time
import traceback
from dataclasses import dataclass, field
from datetime import datetime, timedelta, timezone
from pathlib import Path

import pandas as pd

from .strategies import DEFAULT_BOOKS, REGISTRY

log = logging.getLogger("trading_lab.live.trader")

NY = "America/New_York"


def utcnow() -> datetime:
    return datetime.now(timezone.utc)


def iso(t) -> str:
    """UTC, second precision, the ledger's format (2026-12-08T15:00:05Z)."""
    return pd.Timestamp(t).tz_convert("UTC").strftime("%Y-%m-%dT%H:%M:%SZ")


class SystemClock:
    def now(self) -> datetime:
        return utcnow()

    def sleep(self, seconds: float) -> None:
        time.sleep(max(0.0, seconds))


def round_down(x: float) -> int:
    """Toward zero, to whole shares."""
    return int(math.trunc(x + (1e-9 if x > 0 else -1e-9)))


def _sign(x: float) -> int:
    return (x > 0) - (x < 0)


DELAYED = "delayed"   # book mode run by a separate process on a clock behind real time: never by this trader


def trader_books(ledger) -> list[dict]:
    """Active books this trader runs: every mode but ``delayed``."""
    return [b for b in ledger.books("active") if b.get("mode") != DELAYED]


def exposures(want: dict[str, float], prices: dict[str, float], equity: float) -> dict[str, float]:
    """Signed fraction of equity held per symbol (what the strategies get as ``current_exposure``)."""
    return {s: (q * prices[s] / equity if equity > 0 and s in prices else 0.0) for s, q in want.items()}


def target_qty(exposure: float, equity: float, price: float) -> int:
    """Whole shares for a target exposure: exposure x equity / price, toward zero."""
    return round_down(exposure * equity / price) if price > 0 and equity > 0 else 0


def acts(qty: float, cur: float) -> bool:
    """A book acts only when the target's side differs from what it holds or has ordered: the backtests
    never resize an open position."""
    return _sign(qty) != _sign(cur)


class Trader:
    def __init__(self, ledger, router, broker, feed, clock=None, *, registry=None, decision_delay: float = 4.0,
                 poll_every: float = 2.0, flatten_before: timedelta = timedelta(minutes=2), max_sleep: float = 900.0,
                 inputs_dir: Path | None = None):
        self.ledger = ledger
        self.router = router
        self.broker = broker
        self.feed = feed
        self.clock = clock or SystemClock()
        self.inputs_dir = Path(inputs_dir) if inputs_dir else None
        self.registry = registry or REGISTRY
        self.decision_delay = decision_delay
        self.poll_every = poll_every
        self.flatten_before = flatten_before
        self.max_sleep = max_sleep
        self.close: datetime | None = None
        self.flatten_at: datetime | None = None
        self.flattened = False
        self.last_minute: pd.Timestamp | None = None
        self.last_poll: datetime | None = None
        self.strategies: dict[str, object] = {}
        self.stopped = False
        self.minutes = 0

    # --- loop -----------------------------------------------------------------
    def run(self, until: datetime | None = None) -> None:
        log.info("trader started")
        while not self.stopped:
            now = self.clock.now()
            if until is not None and now >= until:
                break
            if self.close is None or now >= self.close:
                try:
                    c = self.broker.clock()
                except Exception as e:
                    log.error("broker clock: %s", e)
                    self.clock.sleep(30)
                    continue
                if not c["is_open"]:
                    self.close = None
                    wait = (pd.Timestamp(c["next_open"]) - pd.Timestamp(now)).total_seconds()
                    log.info("market closed; next open %s", c["next_open"])
                    self.clock.sleep(max(1.0, min(wait, self.max_sleep)))
                    continue
                self.close = pd.Timestamp(c["next_close"]).to_pydatetime()
                self.flatten_at = self.close - self.flatten_before
                self.flattened = False
                log.info("session open until %s; flatten at %s", self.close, self.flatten_at)
            self.step(now)
            self.clock.sleep(self.poll_every)
        log.info("trader stopped")

    def step(self, now: datetime) -> None:
        """One pass of the loop inside the session."""
        mark = pd.Timestamp(now).floor("min")
        new_minute = (self.last_minute is None or mark > self.last_minute) and \
            (pd.Timestamp(now) - mark).total_seconds() >= self.decision_delay
        if now >= self.flatten_at:
            if not self.flattened:
                log.info("flatten all books before the close")
                self._safe(lambda: self.router.flatten(None, reason="end of day"), "flatten")
                self.flattened = True
            if new_minute:
                self.last_minute = mark
                self._safe(lambda: self.feed.update(now), "feed")
                self.housekeeping(now)
        elif new_minute:
            self.last_minute = mark
            self.on_minute(now)
        if self.last_poll is None or (now - self.last_poll).total_seconds() >= self.poll_every * 0.9:
            self.last_poll = now
            self._safe(self.router.poll, "poll")

    def _safe(self, fn, what: str, book_id=None):
        try:
            return fn()
        except Exception as e:
            log.error("%s%s: %s\n%s", what, f" [{book_id}]" if book_id else "", e, traceback.format_exc())
            try:
                self.ledger.alert("error", "trader", f"{what}: {type(e).__name__}: {e}", book_id=book_id)
            except Exception:
                log.exception("alert failed")
            return None

    # --- one minute -------------------------------------------------------------
    def on_minute(self, now: datetime) -> None:
        self.minutes += 1
        if self._safe(lambda: self.feed.update(now), "feed") is None:
            self.housekeeping(now)
            return
        sessions = self._safe(self.feed.sessions, "sessions") or {}
        prices = self.feed.prices()
        for book in trader_books(self.ledger):
            self._safe(lambda b=book: self.book_minute(b, now, sessions, prices), "book", book_id=book["id"])
        self.housekeeping(now)

    def strategy(self, book: dict):
        key = f"{book['id']}|{book['strategy_id']}|{json.dumps(book.get('params') or {}, sort_keys=True)}"
        if key not in self.strategies:
            cls = self.registry[book["strategy_id"]]
            self.strategies[key] = cls(book["symbols"], book.get("params") or {})
        return self.strategies[key]

    def held_qty(self, book_id: str, symbol: str) -> float:
        """Position plus the unfilled part of working orders, signed."""
        q = float(self.ledger.position_qty(book_id, symbol) or 0.0)
        for o in self.ledger.open_orders(book_id, symbol):
            rest = float(o["qty"]) - float(o.get("filled_qty") or 0.0)
            q += rest if o["side"] == "buy" else -rest
        return q

    def book_minute(self, book: dict, now: datetime, sessions: dict, prices: dict) -> None:
        bid = book["id"]
        strat = self.strategy(book)
        equity = float(self.ledger.equity(bid, prices))
        held = {s: self.held_qty(bid, s) for s in book["symbols"]}
        # a target the router is still waiting on (second leg of a flip through zero) counts as held
        pending = getattr(self.router, "pending", lambda: {})()
        want = {s: pending.get((bid, s), held[s]) for s in held}
        exposure = exposures(want, prices, equity)
        for t in strat.on_minute(now, sessions, exposure):
            self.record_inputs(bid, now, t)
            cur = want.get(t.symbol, 0.0)
            qty = target_qty(t.exposure, equity, t.price)
            if not acts(qty, cur):
                continue   # same side (or flat and staying flat): the backtests never resize
            dec = self.ledger.record_decision(bid, t.symbol, ts=iso(now), bar_ts=t.bar_ts,
                                              target_exposure=t.exposure, target_qty=float(qty), price=t.price,
                                              reason=t.reason, inputs=t.inputs)
            log.info("%s %s %s -> %d (held %g): %s", bid, t.symbol, t.bar_ts, qty, cur, t.reason)
            self.router.set_target(bid, t.symbol, float(qty), decision_id=dec, ref_price=t.price)

    def record_inputs(self, book_id: str, now: datetime, t) -> None:
        """Every evaluation of a rule, also when it changes nothing: one JSON line in
        ``<inputs_dir>/<book>/<YYYY-MM-DD>.jsonl`` (New York date), for the charts."""
        if self.inputs_dir is None:
            return
        try:
            day = pd.Timestamp(now).tz_convert(NY).strftime("%Y-%m-%d")
            f = self.inputs_dir / book_id / f"{day}.jsonl"
            f.parent.mkdir(parents=True, exist_ok=True)
            row = {"ts": iso(now), "bar_ts": t.bar_ts, "symbol": t.symbol, "exposure": t.exposure,
                   "reason": t.reason, **(t.inputs or {})}
            with f.open("a") as fh:
                fh.write(json.dumps(row, default=str) + "\n")
        except Exception as e:   # a chart aid must never stop trading
            log.warning("inputs record [%s]: %s", book_id, e)

    def housekeeping(self, now: datetime) -> None:
        prices = self.feed.prices()
        acct = self._safe(self.broker.account, "account")
        eq = float(acct["equity"]) if acct and acct.get("equity") is not None else None
        cash = float(acct["cash"]) if acct and acct.get("cash") is not None else None
        self._safe(lambda: self.ledger.snapshot(iso(now), prices, eq, account_cash=cash), "snapshot")
        if hasattr(self.router, "enforce_loss_limits"):
            self._safe(lambda: self.router.enforce_loss_limits(prices), "loss limits")
        self._safe(self.router.reconcile, "reconcile")
        self._safe(self.router.process_controls, "controls")
        self._safe(lambda: self.ledger.heartbeat("trader", {
            "ts": iso(now), "minutes": self.minutes, "prices": prices, "close": iso(self.close) if self.close else None,
            "flattened": self.flattened}), "heartbeat")


# --- dry run --------------------------------------------------------------------

@dataclass
class MemoryLedger:
    """Books, cash and positions in memory: the Ledger methods the trader calls, nothing written."""

    book_rows: list[dict]
    pos: dict = field(default_factory=dict)      # (book, symbol) -> qty
    cash_: dict = field(default_factory=dict)    # book -> cash
    out: object = print
    decisions: list = field(default_factory=list)

    def __post_init__(self):
        for b in self.book_rows:
            self.cash_.setdefault(b["id"], float(b.get("capital", 0.0)))

    def books(self, status="active"):
        return [b for b in self.book_rows if b.get("status", "active") == status]

    def position_qty(self, book_id, symbol):
        return self.pos.get((book_id, symbol), 0.0)

    def open_orders(self, book_id=None, symbol=None):
        return []

    def cash(self, book_id):
        return self.cash_[book_id]

    def equity(self, book_id, prices):
        return self.cash_[book_id] + sum(q * prices.get(s, 0.0) for (b, s), q in self.pos.items() if b == book_id)

    def record_decision(self, book_id, symbol, *, ts, bar_ts, target_exposure, target_qty, price, reason, inputs):
        self.decisions.append(dict(book_id=book_id, symbol=symbol, ts=ts, bar_ts=bar_ts,
                                   target_exposure=target_exposure, target_qty=target_qty, price=price,
                                   reason=reason, inputs=inputs))
        nums = " ".join(f"{k}={v}" for k, v in inputs.items() if isinstance(v, (int, float)) and k != "price")
        self.out(f"{ts[11:19]} {book_id:8s} {symbol:5s} bar {bar_ts[11:16]}Z -> {target_qty:+.0f} sh "
                 f"(exp {target_exposure:+.2f} @ {price:.2f})  {reason}  [{nums}]")
        return len(self.decisions)

    def snapshot(self, ts, prices, account_equity=None, account_cash=None):
        pass

    def heartbeat(self, name, info):
        pass

    def alert(self, level, kind, message, book_id=None):
        self.out(f"ALERT {level} {kind} {book_id or ''}: {message}")


class PrintRouter:
    """Fills every target at once at the decision price, in memory. Sends nothing."""

    def __init__(self, ledger: MemoryLedger, prices=None):
        self.ledger = ledger
        self.prices = prices or (lambda: {})

    def set_target(self, book_id, symbol, target_qty, *, decision_id=None, ref_price=None):
        cur = self.ledger.position_qty(book_id, symbol)
        delta = target_qty - cur
        if delta == 0:
            return None
        self.ledger.pos[(book_id, symbol)] = target_qty
        self.ledger.cash_[book_id] -= delta * (ref_price or 0.0)
        return f"dry-{book_id}-{decision_id}"

    def poll(self):
        return 0

    def flatten(self, book_id=None, reason=""):
        px = self.prices()
        for (b, s), q in list(self.ledger.pos.items()):
            if q and (book_id is None or b == book_id):
                self.ledger.out(f"FLATTEN {b} {s} {q:+.0f} @ {px.get(s, float('nan')):.2f} ({reason})")
                self.set_target(b, s, 0.0, ref_price=px.get(s))

    def reconcile(self):
        return []

    def process_controls(self):
        pass


class ReadOnlyBroker:
    """CORE's AlpacaBroker for the read-only calls (clock, account, positions, quotes); no orders."""

    def __init__(self, client):
        from .broker import AlpacaBroker
        self._b = AlpacaBroker(client)

    def clock(self) -> dict:
        return self._b.clock()

    def account(self) -> dict:
        return self._b.account()

    def positions(self) -> dict:
        return self._b.positions()

    def quotes(self, symbols):
        return self._b.quotes(symbols)

    def submit(self, *a, **k):
        raise RuntimeError("read-only broker: no orders")

    def cancel(self, *a, **k):
        raise RuntimeError("read-only broker: no orders")


def dry_run_books() -> tuple[list[dict], dict]:
    """Active books and their positions read from the live database if there is one, else the defaults."""
    try:
        from . import schema
        from .ledger import Ledger

        url = schema.default_url()
        if url.startswith("sqlite") and not Path(url.split("///", 1)[-1]).exists():
            raise FileNotFoundError(url)
        led = Ledger(schema.engine(url))
        books = trader_books(led)
        if books:
            pos = {(p["book_id"], p["symbol"]): float(p["qty"]) for p in led.positions()}
            cash = {b["id"]: float(led.cash(b["id"])) for b in books}
            for b in books:
                b["capital"] = cash[b["id"]]
            return books, pos
    except (Exception, SystemExit) as e:
        log.info("dry run: live database not used (%s); default books", e)
    return [dict(b, status="active", mode="shadow") for b in DEFAULT_BOOKS], {}


def setup_logging(data_dir: Path) -> None:
    path = Path(data_dir) / "logs" / "trader.log"
    path.parent.mkdir(parents=True, exist_ok=True)
    h = logging.FileHandler(path)
    h.setFormatter(logging.Formatter("%(asctime)s %(levelname)s %(name)s %(message)s"))
    root = logging.getLogger("trading_lab")
    root.addHandler(h)
    root.setLevel(logging.INFO)
