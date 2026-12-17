"""Router: turns a book's target position into orders, keeps the ledger in step with the broker.

- ``set_target`` remembers the target per (book, symbol) and tries to reach it now; what cannot be sent now
  (own opposite order being canceled, another book's opposite order working, the second leg of a position
  flip) stays pending and is retried by ``poll``. A target is done when position + working orders equal it
  and no order of the book on the symbol is working.
- Paper books: market orders through the broker; fills come from the broker's fill activities (idempotent
  on the execution id). A final broker status is copied only once the ledger holds all its fills, so an
  order whose fills are late still counts as working (no second order for the same shares).
- Shadow books: filled at once at the ask (buy) / bid (sell), no broker order.
- Pending targets live in memory: after a restart, the trader's next decision sets them again.
- Delayed books (``mode = 'delayed'``) are never routed: ``set_target`` refuses them, and flatten, loss limits
  and controls leave them to their own runner (a separate process, not included), which simulates every fill.
"""

from __future__ import annotations

import logging
from datetime import datetime, timedelta, timezone

from . import risk
from .ledger import EPS, TERMINAL, Ledger, ny_day
from .schema import utcnow

log = logging.getLogger(__name__)
MISSING_FILLS_ALERT_S = 60
NOT_AT_BROKER_S = 120
MAX_SHADOW_SPREAD = 0.005  # wider IEX quotes than 0.5 % of mid are not used for shadow fills


def _sign(x: float) -> int:
    return 1 if x > EPS else (-1 if x < -EPS else 0)


DELAYED = "delayed"


def _signed(o: dict) -> float:
    return o["remaining"] if o["side"] == "buy" else -o["remaining"]


def _dt(ts: str) -> datetime:
    return datetime.fromisoformat(ts.replace("Z", "+00:00"))


def _iso(dt: datetime) -> str:
    return dt.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


class Router:
    def __init__(self, ledger: Ledger, broker, now=utcnow):
        self.ledger = ledger
        self.broker = broker
        self.now = now
        self.prices: dict[str, float] = {}           # last price seen per symbol (risk and equity)
        self._pending: dict[tuple[str, str], dict] = {}
        self._cancel_sent: set[str] = set()
        self._missing_alerted: set[str] = set()
        self._recon_alerted: dict[str, float] = {}

    # --- targets -------------------------------------------------------------
    def set_target(self, book_id, symbol, target_qty: float, *, decision_id=None, ref_price=None) -> str | None:
        """Ask for ``target_qty`` (signed) on ``symbol``. Returns the id of the order written now (sent, filled in
        shadow, rejected or ``blocked``), or None when nothing was written now (no change, or waiting)."""
        if ref_price:
            self.prices[symbol] = float(ref_price)
        self._pending[(book_id, symbol)] = {"target": float(target_qty), "decision_id": decision_id,
                                            "ref_price": ref_price}
        return self._try(book_id, symbol)

    def pending(self) -> dict[tuple[str, str], float]:
        return {k: v["target"] for k, v in self._pending.items()}

    def _books(self) -> dict[str, dict]:
        return {b["id"]: b for b in self.ledger.books(status=None)}

    def _try(self, book_id, symbol) -> str | None:
        p = self._pending.get((book_id, symbol))
        if p is None:
            return None
        books = self._books()
        book = books.get(book_id)
        if book is None or book["mode"] == DELAYED:
            self._pending.pop((book_id, symbol), None)
            raise KeyError(f"no book {book_id}" if book is None else f"{book_id} is a delayed book: never routed")
        pos = self.ledger.position_qty(book_id, symbol)
        opens = self.ledger.open_orders(book_id, symbol)
        working = sum(_signed(o) for o in opens)
        delta = p["target"] - pos - working
        if abs(delta) <= EPS:
            if not opens:
                self._pending.pop((book_id, symbol), None)
            return None
        side = "buy" if delta > 0 else "sell"
        clipped = False

        if book["mode"] == "paper":
            opposite = [o for o in opens if o["side"] != side]
            if opposite:  # cancel our own opposite orders first; retry once they are gone
                for o in opposite:
                    self._cancel(o)
                return None
            paper = {b for b, d in books.items() if d["mode"] == "paper"}
            sym_orders = [o for o in self.ledger.open_orders(symbol=symbol) if o["book_id"] in paper]
            if any(o["book_id"] != book_id and o["side"] != side for o in sym_orders):
                return None  # another book's opposite order is working: wash-trade check, wait for it
            acct_pos = sum(r["qty"] for r in self.ledger.positions() if r["symbol"] == symbol and r["book_id"] in paper)
            acct_cur = acct_pos + sum(_signed(o) for o in sym_orders)
            if _sign(acct_cur) and _sign(acct_cur + delta) == -_sign(acct_cur):
                delta, clipped = -acct_cur, True      # the broker takes a flip in two orders: to zero first
                side = "buy" if delta > 0 else "sell"
            elif not _sign(acct_cur) and _sign(acct_pos) and _sign(delta) == -_sign(acct_pos):
                return None                           # closing orders still working: open the other side after

        now = self.now()
        ref = p["ref_price"] or self.prices.get(symbol)
        quote = None
        try:
            quote = self.broker.quotes([symbol]).get(symbol)
        except Exception as e:  # quotes are nice to have for paper, needed for shadow (fallback below)
            log.warning("quotes %s: %s", symbol, e)
        if quote:
            ref = ref or quote.get("last") or quote.get("ask") or quote.get("bid")
        if ref:
            self.prices[symbol] = float(ref)
        ref_bid = quote.get("bid") if quote else None
        ref_ask = quote.get("ask") if quote else None
        qty = abs(delta)

        # risk gate
        prices = dict(self.prices)
        equity = self.ledger.equity(book_id, prices)
        gross_other = sum(abs(r["qty"] * prices.get(r["symbol"], r["avg_price"] or 0.0))
                          for r in self.ledger.positions(book_id) if r["symbol"] != symbol)
        res = risk.check(book, symbol, pos, working, delta, ref, equity=equity,
                         day_start_equity=self.ledger.day_start_equity(book_id, ny_day(now)),
                         orders_today=self.ledger.orders_today(book_id, now), gross_other=gross_other)
        if not res.ok:
            oid = self.ledger.new_order(book_id, symbol, side, qty, decision_id=p["decision_id"], ref_price=ref,
                                        ref_bid=ref_bid, ref_ask=ref_ask, status="blocked", reason=res.reason, now=now)
            self.ledger.alert("warning", "risk_block", f"{book_id} {side} {qty:g} {symbol} blocked: {res.reason}",
                              book_id=book_id)
            self._pending.pop((book_id, symbol), None)
            if res.pause and book["status"] == "active":
                self._stop_out(book_id, res.reason)
            return oid

        if book["mode"] == "shadow":
            px = (ref_ask if side == "buy" else ref_bid) if quote else None
            if ref_bid and ref_ask and (ref_ask - ref_bid) / ((ref_ask + ref_bid) / 2) > MAX_SHADOW_SPREAD:
                px = None  # a stale or empty IEX book (wide quote): take the last trade or the decision price
            px = px or (quote.get("last") if quote else None) or ref
            if not px:
                self.ledger.alert("error", "reject", f"{book_id} {symbol}: no price for a shadow fill", book_id=book_id)
                self._pending.pop((book_id, symbol), None)
                return None
            oid = self.ledger.new_order(book_id, symbol, side, qty, decision_id=p["decision_id"], ref_price=ref,
                                        ref_bid=ref_bid, ref_ask=ref_ask, now=now)
            self.ledger.apply_fill(oid, qty=qty, price=px, ts=now)
            self._pending.pop((book_id, symbol), None)
            return oid

        oid = self.ledger.new_order(book_id, symbol, side, qty, decision_id=p["decision_id"], ref_price=ref,
                                    ref_bid=ref_bid, ref_ask=ref_ask, now=now)
        try:
            r = self.broker.submit(oid, symbol, side, qty)
        except Exception as e:
            self.ledger.order_update(oid, "rejected", now=self.now(), event="rejected", reason=str(e)[:500])
            self.ledger.alert("error", "reject", f"{oid} {side} {qty:g} {symbol} rejected: {e}", book_id=book_id)
            self._pending.pop((book_id, symbol), None)
            return oid
        status = r.get("status") or "accepted"
        if status in TERMINAL and status != "rejected":
            status = "accepted"  # fills are booked by poll(); a final status follows them
        self.ledger.order_update(oid, status, now=self.now(), broker_order_id=r.get("id"), event="submitted",
                                 payload={k: v for k, v in r.items() if k != "raw"},
                                 reason="rejected by broker" if status == "rejected" else None)
        if status == "rejected":
            self.ledger.alert("error", "reject", f"{oid} rejected by broker", book_id=book_id)
            self._pending.pop((book_id, symbol), None)
        # otherwise the target stays pending until the order is done (first lines of _try), or for the
        # second leg when ``clipped``
        return oid

    def _cancel(self, o: dict) -> None:
        if o["id"] in self._cancel_sent:
            return
        try:
            self.broker.cancel(o["id"])
            self._cancel_sent.add(o["id"])
            self.ledger.order_update(o["id"], "pending_cancel", now=self.now(), event="cancel_requested")
        except Exception as e:
            self.ledger.alert("error", "trader", f"cancel {o['id']} failed: {e}", book_id=o["book_id"])

    # --- broker sync ---------------------------------------------------------
    def poll(self) -> int:
        """Sync working paper orders and their fills from the broker; retry pending targets. Returns new fills."""
        books = self._books()
        now = self.now()
        opens = [o for o in self.ledger.open_orders() if books.get(o["book_id"], {}).get("mode") == "paper"]
        states: dict[str, dict] = {}
        need_fills = False
        for o in opens:
            try:
                b = self.broker.order(o["id"])
            except Exception as e:
                log.warning("order %s: %s", o["id"], e)
                continue
            if b is None:
                if (_dt(now) - _dt(o["created_at"])).total_seconds() > NOT_AT_BROKER_S:
                    self.ledger.order_update(o["id"], "rejected", now=self.now(), event="rejected", reason="not found at the broker")
                    self.ledger.alert("error", "reject", f"{o['id']} not found at the broker", book_id=o["book_id"])
                continue
            states[o["id"]] = b
            if (b.get("filled_qty") or 0.0) > (o["filled_qty"] or 0.0) + EPS:
                need_fills = True

        new = 0
        if need_fills:
            since = min(o["submitted_at"] or o["created_at"] for o in opens if o["id"] in states)
            after = _iso(_dt(since) - timedelta(minutes=5))
            by_broker_id = {b["id"]: oid for oid, b in states.items() if b.get("id")}
            for a in self.broker.fills(after):
                oid = by_broker_id.get(a["order_id"])
                if oid is None:
                    lo = self.ledger.order_by_broker_id(a["order_id"])
                    oid = lo["id"] if lo else None
                if oid is None:
                    continue  # not ours (manual order?): reconcile() will show it
                if self.ledger.apply_fill(oid, qty=a["qty"], price=a["price"], ts=a["ts"],
                                          exec_id=a["exec_id"]) is not None:
                    new += 1
                    self.prices[a["symbol"]] = a["price"]

        for oid, b in states.items():
            lo = self.ledger.order(oid)
            if lo is None or lo["status"] in TERMINAL:
                continue
            bs = b.get("status")
            missing = (b.get("filled_qty") or 0.0) - (lo["filled_qty"] or 0.0)
            if bs in TERMINAL and missing > EPS:
                if oid not in self._missing_alerted and (
                        _dt(now) - _dt(lo["updated_at"] or lo["created_at"])).total_seconds() > MISSING_FILLS_ALERT_S:
                    self._missing_alerted.add(oid)
                    self.ledger.alert("warning", "trader", f"{oid}: broker reports {b.get('filled_qty'):g} filled, "
                                      f"ledger {lo['filled_qty']:g}; waiting for the fill activities", lo["book_id"])
                continue
            if bs and bs != lo["status"] and not (bs == "pending_cancel" or
                                                  (lo["status"] == "pending_cancel" and bs not in TERMINAL)):
                self.ledger.order_update(oid, bs, now=self.now(), broker_order_id=b.get("id") if not lo["broker_order_id"] else None,
                                         event=bs, payload={k: v for k, v in b.items() if k != "raw"})

        for key in list(self._pending):
            try:
                self._try(*key)
            except Exception as e:
                log.exception("target %s", key)
                self.ledger.alert("error", "trader", f"target {key}: {e}", book_id=key[0])
        return new

    # --- whole-book actions --------------------------------------------------
    def flatten(self, book_id=None, reason="") -> None:
        """Cancel the books' working orders that add to the position and bring every position to 0."""
        books = [self.ledger.book(book_id)] if book_id else [b for b in self.ledger.books(None)
                                                              if b["status"] != "closed" and b["mode"] != DELAYED]
        for b in books:
            if b is None:
                raise KeyError(book_id)
            if b["mode"] == DELAYED:
                raise ValueError(f"{b['id']} is a delayed book: its runner flattens it")
            syms = {r["symbol"] for r in self.ledger.positions(b["id"])}
            syms |= {o["symbol"] for o in self.ledger.open_orders(b["id"])}
            for sym in sorted(syms):
                self.set_target(b["id"], sym, 0.0)
            self.ledger.alert("info", "flatten", f"flatten {b['id']}" + (f": {reason}" if reason else ""), b["id"])

    def _stop_out(self, book_id: str, reason: str) -> None:
        """Daily loss limit: pause the book and close what it holds at once."""
        self.ledger.set_book_status(book_id, "paused")
        self.ledger.alert("error", "risk_block", f"{book_id} paused and flattened: {reason}", book_id=book_id)
        self.flatten(book_id, reason="daily loss limit")

    def enforce_loss_limits(self, prices: dict[str, float] | None = None) -> list[str]:
        """Every active book down ``max_daily_loss_pct`` or more since the day's start is paused and
        flattened, whether or not it is trying to trade. Returns the books stopped. Call each minute."""
        if prices:
            self.prices.update({k: float(v) for k, v in prices.items() if v})
        now = self.now()
        stopped = []
        for b in self.ledger.books("active"):
            if b["mode"] == DELAYED:
                continue
            start = self.ledger.day_start_equity(b["id"], ny_day(now))
            if not start or start <= 0:
                continue
            loss_pct = (start - self.ledger.equity(b["id"], dict(self.prices))) / start * 100
            if loss_pct >= b["max_daily_loss_pct"]:
                self._stop_out(b["id"], f"daily loss {loss_pct:.2f}% >= {b['max_daily_loss_pct']:g}%")
                stopped.append(b["id"])
        return stopped

    def reconcile(self) -> list[dict]:
        """Sum of paper books per symbol vs the broker's positions; writes ``reconciliation`` rows."""
        books = {b["id"]: b for b in self.ledger.books(None)}
        paper = {i for i, b in books.items() if b["mode"] == "paper"}
        ours: dict[str, float] = {}
        for r in self.ledger.positions():
            if r["book_id"] in paper:
                ours[r["symbol"]] = ours.get(r["symbol"], 0.0) + r["qty"]
        theirs = self.broker.positions()
        working = {o["symbol"] for o in self.ledger.open_orders() if o["book_id"] in paper}
        rows = []
        for sym in sorted(set(ours) | set(theirs)):
            a, b = ours.get(sym, 0.0), float(theirs.get(sym, 0.0))
            if abs(a) <= EPS and abs(b) <= EPS:
                continue
            diff = b - a
            ok = abs(diff) <= 1e-6
            rows.append({"symbol": sym, "books_qty": a, "broker_qty": b, "diff": diff, "ok": int(ok)})
            if ok:
                self._recon_alerted.pop(sym, None)
            elif sym not in working and self._recon_alerted.get(sym) != diff:
                self._recon_alerted[sym] = diff
                self.ledger.alert("error", "reconciliation",
                                  f"{sym}: books {a:g}, broker {b:g} (difference {diff:+g})")
        self.ledger.record_reconciliation(self.now(), rows)
        return rows

    def process_controls(self) -> None:
        """Run pending ``control`` rows: pause | resume | flatten | kill (= pause + flatten)."""
        delayed = {b["id"] for b in self.ledger.books(None) if b["mode"] == DELAYED}
        for c in self.ledger.pending_controls():
            if c["book_id"] in delayed:
                continue   # the delayed runner's
            try:
                ids = [c["book_id"]] if c["book_id"] else [b["id"] for b in self.ledger.books(None)
                                                          if b["status"] != "closed" and b["id"] not in delayed]
                act = c["action"]
                if act in ("pause", "kill"):
                    for i in ids:
                        self.ledger.set_book_status(i, "paused")
                if act == "resume":
                    for i in ids:
                        self.ledger.set_book_status(i, "active")
                if act in ("flatten", "kill"):
                    for i in ids:
                        self.flatten(i, reason=f"control {c['id']} {act}")
                if act not in ("pause", "resume", "flatten", "kill"):
                    raise ValueError(f"unknown action {act!r}")
                self.ledger.finish_control(c["id"], "done")
                self.ledger.alert("info", "control", f"{act} {c['book_id'] or 'all books'} done", c["book_id"])
            except Exception as e:
                log.exception("control %s", c["id"])
                self.ledger.finish_control(c["id"], "failed", note=str(e)[:500])
                self.ledger.alert("error", "control", f"control {c['id']} {c['action']} failed: {e}", c["book_id"])
