"""The ledger: the only code that writes the trading tables. Every public method is one transaction.

Accounting
----------
- Cash: the sum of ``cash_ledger`` (allocation, fills, fees ...).
- Position: one row per (book, symbol), signed quantity at average cost; realized P&L net of fees.
- Trades: round trips from flat back to flat. A fill through zero closes one trade and opens the next.
- Fills are idempotent on the broker's execution id (``apply_fill`` returns ``None`` for a repeat).
"""

from __future__ import annotations

import json
import random
import re
import time
from datetime import datetime, timezone
from zoneinfo import ZoneInfo

from sqlalchemy import and_, func, insert, select, update
from sqlalchemy.engine import Connection, Engine
from sqlalchemy.exc import DBAPIError, IntegrityError

from . import schema as S
from .schema import utcnow

NY = ZoneInfo("America/New_York")
EPS = 1e-9
BOOK_ID = re.compile(r"^[a-z0-9]{2,12}$")
# broker order states after which nothing more happens (``blocked`` is ours)
TERMINAL = frozenset({"filled", "canceled", "expired", "rejected", "blocked", "replaced"})
# shadow: real-time data, simulated fills (trader); paper: real-time data, paper orders (trader);
# delayed: SIP data 16 minutes late, simulated fills, run by a separate process (not included), never by the trader
MODES = ("shadow", "paper", "delayed")
DELAYED = "delayed"


def _json(obj) -> str | None:
    return None if obj is None else json.dumps(obj, default=str, sort_keys=True)


def ny_day(ts: str | datetime | None = None) -> str:
    """New York calendar date (YYYY-MM-DD) of a UTC ISO time (default: now)."""
    if ts is None:
        dt = datetime.now(timezone.utc)
    elif isinstance(ts, datetime):
        dt = ts if ts.tzinfo else ts.replace(tzinfo=timezone.utc)
    else:
        dt = datetime.fromisoformat(ts.replace("Z", "+00:00"))
    return dt.astimezone(NY).strftime("%Y-%m-%d")


def ny_day_start_utc(day: str) -> str:
    """UTC ISO time of New York midnight starting ``day``."""
    dt = datetime.fromisoformat(day).replace(tzinfo=NY)
    return dt.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _sign(x: float) -> int:
    return 1 if x > EPS else (-1 if x < -EPS else 0)


class Ledger:
    def __init__(self, engine: Engine):
        self.engine = engine

    # --- strategies and books ------------------------------------------------
    def upsert_strategy(self, id, title, description=None, module=None, research_ref=None):
        vals = dict(title=title, description=description, module=module, research_ref=research_ref)
        with self.engine.begin() as c:
            if c.execute(update(S.strategy).where(S.strategy.c.id == id).values(**vals)).rowcount == 0:
                c.execute(insert(S.strategy).values(id=id, **vals))

    def create_book(self, id, strategy_id, title, symbols: list[str], params: dict, mode: str, capital: float,
                    max_leverage=1.0, max_daily_loss_pct=3.0, max_orders_per_day=200, note=None):
        if not BOOK_ID.match(id):
            raise ValueError(f"book id {id!r}: use 2-12 characters a-z 0-9")
        if mode not in MODES:
            raise ValueError(f"book {id}: mode must be one of {', '.join(MODES)}, not {mode!r}")
        if capital <= 0:
            raise ValueError(f"book {id}: capital must be positive")
        now = utcnow()
        with self.engine.begin() as c:
            if c.execute(select(S.book.c.id).where(S.book.c.id == id)).first():
                raise ValueError(f"book {id} exists")
            c.execute(insert(S.book).values(
                id=id, strategy_id=strategy_id, title=title, symbols=_json([s.upper() for s in symbols]),
                params=_json(params), mode=mode, status="active", capital=float(capital),
                max_leverage=float(max_leverage), max_daily_loss_pct=float(max_daily_loss_pct),
                max_orders_per_day=int(max_orders_per_day), created_at=now, note=note))
            c.execute(insert(S.cash_ledger).values(book_id=id, ts=now, kind="allocation", amount=float(capital),
                                                   note="initial allocation"))

    @staticmethod
    def _book_dict(row) -> dict:
        d = dict(row._mapping)
        d["symbols"] = json.loads(d["symbols"])
        d["params"] = json.loads(d["params"])
        return d

    def books(self, status="active") -> list[dict]:
        q = select(S.book).order_by(S.book.c.id)
        if status is not None:
            q = q.where(S.book.c.status == status)
        with self.engine.connect() as c:
            return [self._book_dict(r) for r in c.execute(q)]

    def book(self, book_id) -> dict | None:
        with self.engine.connect() as c:
            r = c.execute(select(S.book).where(S.book.c.id == book_id)).first()
        return self._book_dict(r) if r else None

    def set_book_status(self, book_id, status):
        if status not in ("active", "paused", "closed"):
            raise ValueError(f"status {status!r}")
        with self.engine.begin() as c:
            if c.execute(update(S.book).where(S.book.c.id == book_id).values(status=status)).rowcount == 0:
                raise KeyError(book_id)

    # --- decisions -----------------------------------------------------------
    def record_decision(self, book_id, symbol, *, ts, bar_ts, target_exposure, target_qty, price, reason,
                        inputs: dict) -> int:
        with self.engine.begin() as c:
            r = c.execute(insert(S.decision).values(
                book_id=book_id, symbol=symbol, ts=ts, bar_ts=bar_ts, target_exposure=target_exposure,
                target_qty=target_qty, price=price, reason=reason, inputs=_json(inputs)))
            return int(r.inserted_primary_key[0])

    def update_decision_inputs(self, decision_id, extra: dict) -> None:
        """Merge ``extra`` into a decision's inputs JSON (the delayed runner adds fill model (a) a minute later)."""
        with self.engine.begin() as c:
            old = c.execute(select(S.decision.c.inputs).where(S.decision.c.id == decision_id)).scalar()
            d = json.loads(old) if old else {}
            d.update(extra)
            c.execute(update(S.decision).where(S.decision.c.id == decision_id).values(inputs=_json(d)))

    def decisions(self, book_id=None, since: str | None = None, until: str | None = None) -> list[dict]:
        """Decisions by ``ts`` in [since, until), oldest first; ``inputs`` parsed."""
        q = select(S.decision).order_by(S.decision.c.ts, S.decision.c.id)
        if book_id is not None:
            q = q.where(S.decision.c.book_id == book_id)
        if since is not None:
            q = q.where(S.decision.c.ts >= since)
        if until is not None:
            q = q.where(S.decision.c.ts < until)
        with self.engine.connect() as c:
            out = []
            for r in c.execute(q):
                d = dict(r._mapping)
                d["inputs"] = json.loads(d["inputs"]) if d["inputs"] else {}
                out.append(d)
            return out

    def last_snapshot_ts(self, book_id, since: str | None = None) -> str | None:
        q = select(func.max(S.equity_snapshot.c.ts)).where(S.equity_snapshot.c.book_id == book_id)
        if since is not None:
            q = q.where(S.equity_snapshot.c.ts >= since)
        with self.engine.connect() as c:
            return c.execute(q).scalar()

    # --- reading state -------------------------------------------------------
    def cash(self, book_id) -> float:
        with self.engine.connect() as c:
            return self._cash(c, book_id)

    @staticmethod
    def _cash(c: Connection, book_id) -> float:
        v = c.execute(select(func.sum(S.cash_ledger.c.amount)).where(S.cash_ledger.c.book_id == book_id)).scalar()
        return float(v or 0.0)

    def position_qty(self, book_id, symbol) -> float:
        with self.engine.connect() as c:
            v = c.execute(select(S.position.c.qty).where(
                and_(S.position.c.book_id == book_id, S.position.c.symbol == symbol))).scalar()
        return float(v or 0.0)

    def positions(self, book_id=None) -> list[dict]:
        """Rows of ``position`` (open ones only: qty != 0)."""
        q = select(S.position).order_by(S.position.c.book_id, S.position.c.symbol)
        if book_id is not None:
            q = q.where(S.position.c.book_id == book_id)
        with self.engine.connect() as c:
            return [dict(r._mapping) for r in c.execute(q) if abs(r.qty) > EPS]

    def equity(self, book_id, prices: dict[str, float]) -> float:
        with self.engine.connect() as c:
            return self._equity(c, book_id, prices)[2]

    def _equity(self, c: Connection, book_id, prices) -> tuple[float, float, float]:
        cash = self._cash(c, book_id)
        value = 0.0
        for r in c.execute(select(S.position).where(S.position.c.book_id == book_id)):
            if abs(r.qty) > EPS:
                px = prices.get(r.symbol)
                value += r.qty * (px if px is not None else (r.avg_price or 0.0))
        return cash, value, cash + value

    def day_start_equity(self, book_id, day: str) -> float:
        """Equity of the last snapshot before New York date ``day``; the book's capital when there is none."""
        with self.engine.connect() as c:
            v = c.execute(select(S.equity_snapshot.c.equity)
                          .where(and_(S.equity_snapshot.c.book_id == book_id,
                                      S.equity_snapshot.c.ts < ny_day_start_utc(day)))
                          .order_by(S.equity_snapshot.c.ts.desc()).limit(1)).scalar()
            if v is None:
                v = c.execute(select(S.book.c.capital).where(S.book.c.id == book_id)).scalar()
        return float(v or 0.0)

    def snapshot(self, ts, prices: dict[str, float], account_equity: float | None = None,
                 account_cash: float | None = None, modes: tuple[str, ...] | None = None, book_ids=None):
        """One ``equity_snapshot`` row per book that is not closed, plus ``ACCOUNT`` when given (upsert on ts).

        ``modes``: the book modes to snapshot; default every mode but ``delayed`` (whose books run on a
        clock 16 minutes behind and are snapshotted by their own runner, at sim time). ``book_ids``: only these."""
        modes = tuple(modes) if modes is not None else tuple(m for m in MODES if m != DELAYED)
        with self.engine.begin() as c:
            ids = [r.id for r in c.execute(select(S.book.c.id).where(
                and_(S.book.c.status != "closed", S.book.c.mode.in_(modes))))]
            if book_ids is not None:
                ids = [b for b in ids if b in set(book_ids)]
            rows = [(b, *self._equity(c, b, prices)) for b in ids]
            if account_equity is not None:
                cash = account_cash if account_cash is not None else account_equity
                rows.append((S.ACCOUNT, cash, account_equity - cash, account_equity))
            for b, cash, value, eq in rows:
                key = and_(S.equity_snapshot.c.book_id == b, S.equity_snapshot.c.ts == ts)
                vals = dict(cash=cash, position_value=value, equity=eq)
                if c.execute(update(S.equity_snapshot).where(key).values(**vals)).rowcount == 0:
                    c.execute(insert(S.equity_snapshot).values(book_id=b, ts=ts, **vals))

    def orders_today(self, book_id, now: str | None = None, include_blocked=False) -> int:
        start = ny_day_start_utc(ny_day(now))
        q = select(func.count()).select_from(S.order_).where(
            and_(S.order_.c.book_id == book_id, S.order_.c.created_at >= start))
        if not include_blocked:
            q = q.where(S.order_.c.status != "blocked")
        with self.engine.connect() as c:
            return int(c.execute(q).scalar() or 0)

    # --- alerts, heartbeats, controls ----------------------------------------
    def alert(self, level, kind, message, book_id=None):
        with self.engine.begin() as c:
            c.execute(insert(S.alert).values(ts=utcnow(), level=level, book_id=book_id, kind=kind,
                                             message=message, acked=0))

    def alerts(self, book_id=None, limit=100) -> list[dict]:
        q = select(S.alert).order_by(S.alert.c.id.desc()).limit(limit)
        if book_id is not None:
            q = q.where(S.alert.c.book_id == book_id)
        with self.engine.connect() as c:
            return [dict(r._mapping) for r in c.execute(q)]

    def heartbeat(self, name, info: dict):
        with self.engine.begin() as c:
            vals = dict(ts=utcnow(), info=_json(info))
            if c.execute(update(S.heartbeat).where(S.heartbeat.c.name == name).values(**vals)).rowcount == 0:
                c.execute(insert(S.heartbeat).values(name=name, **vals))

    def add_control(self, action, book_id=None, note=None) -> int:
        """Queue a command (the API does the same insert)."""
        with self.engine.begin() as c:
            r = c.execute(insert(S.control).values(ts=utcnow(), book_id=book_id, action=action,
                                                   status="pending", note=note))
            return int(r.inserted_primary_key[0])

    def pending_controls(self) -> list[dict]:
        with self.engine.connect() as c:
            return [dict(r._mapping) for r in c.execute(
                select(S.control).where(S.control.c.status == "pending").order_by(S.control.c.id))]

    def finish_control(self, control_id, status="done", note=None):
        vals = dict(status=status, done_at=utcnow())
        if note is not None:
            vals["note"] = note
        with self.engine.begin() as c:
            c.execute(update(S.control).where(S.control.c.id == control_id).values(**vals))

    def record_reconciliation(self, ts, rows: list[dict]):
        if not rows:
            return
        with self.engine.begin() as c:
            c.execute(insert(S.reconciliation), [dict(ts=ts, **r) for r in rows])

    # --- orders --------------------------------------------------------------
    def new_order(self, book_id, symbol, side, qty, *, decision_id=None, type="market", tif="day", ref_price=None,
                  ref_bid=None, ref_ask=None, status="new", reason=None, limit_price=None, now=None) -> str:
        """Insert an order and return its client order id ``<book>-<yyyymmdd>-<n>`` (n from the DB)."""
        if side not in ("buy", "sell"):
            raise ValueError(f"side {side!r}")
        if qty <= 0:
            raise ValueError(f"qty must be positive, not {qty}")
        now = now or utcnow()
        prefix = f"{book_id}-{ny_day(now).replace('-', '')}-"
        for attempt in range(20):
            try:
                with self.engine.begin() as c:
                    ids = c.execute(select(S.order_.c.id).where(S.order_.c.id.like(prefix + "%"))).scalars().all()
                    n = max((int(i[len(prefix):]) for i in ids if i[len(prefix):].isdigit()), default=0) + 1
                    oid = f"{prefix}{n}"
                    c.execute(insert(S.order_).values(
                        id=oid, book_id=book_id, decision_id=decision_id, symbol=symbol, side=side, qty=float(qty),
                        type=type, limit_price=limit_price, tif=tif, status=status, created_at=now, updated_at=now,
                        filled_qty=0.0, ref_price=ref_price, ref_bid=ref_bid, ref_ask=ref_ask, reason=reason))
                    c.execute(insert(S.order_event).values(order_id=oid, ts=now, event="blocked" if status == "blocked"
                                                           else "created", status=status,
                                                           payload=_json({"reason": reason} if reason else None)))
                    return oid
            except DBAPIError:
                # another process took the same number (key violation) or a deadlock victim: count again
                if attempt == 19:
                    raise
                time.sleep(random.uniform(0.005, 0.05) * (1 + attempt))
        raise RuntimeError("unreachable")

    def order_update(self, order_id, status, *, broker_order_id=None, filled_qty=None, filled_avg_price=None,
                     event=None, payload=None, reason=None, now=None):
        now = now or utcnow()
        vals = dict(status=status, updated_at=now)
        if broker_order_id is not None:
            vals["broker_order_id"] = broker_order_id
        if filled_qty is not None:
            vals["filled_qty"] = float(filled_qty)
        if filled_avg_price is not None:
            vals["filled_avg_price"] = float(filled_avg_price)
        if reason is not None:
            vals["reason"] = reason
        if event == "submitted":
            vals["submitted_at"] = now
        with self.engine.begin() as c:
            if c.execute(update(S.order_).where(S.order_.c.id == order_id).values(**vals)).rowcount == 0:
                raise KeyError(order_id)
            c.execute(insert(S.order_event).values(order_id=order_id, ts=now, event=event or status, status=status,
                                                   payload=_json(payload)))

    def order(self, order_id) -> dict | None:
        with self.engine.connect() as c:
            r = c.execute(select(S.order_).where(S.order_.c.id == order_id)).first()
        return dict(r._mapping) if r else None

    def order_by_broker_id(self, broker_order_id) -> dict | None:
        with self.engine.connect() as c:
            r = c.execute(select(S.order_).where(S.order_.c.broker_order_id == broker_order_id)).first()
        return dict(r._mapping) if r else None

    def open_orders(self, book_id=None, symbol=None) -> list[dict]:
        """Orders not in a final state, oldest first; each with ``remaining`` = qty - filled_qty."""
        q = select(S.order_).where(S.order_.c.status.notin_(sorted(TERMINAL))).order_by(S.order_.c.created_at,
                                                                                         S.order_.c.id)
        if book_id is not None:
            q = q.where(S.order_.c.book_id == book_id)
        if symbol is not None:
            q = q.where(S.order_.c.symbol == symbol)
        with self.engine.connect() as c:
            out = []
            for r in c.execute(q):
                d = dict(r._mapping)
                d["remaining"] = max(0.0, d["qty"] - (d["filled_qty"] or 0.0))
                out.append(d)
            return out

    def orders(self, book_id=None, since: str | None = None) -> list[dict]:
        q = select(S.order_).order_by(S.order_.c.created_at, S.order_.c.id)
        if book_id is not None:
            q = q.where(S.order_.c.book_id == book_id)
        if since is not None:
            q = q.where(S.order_.c.created_at >= since)
        with self.engine.connect() as c:
            return [dict(r._mapping) for r in c.execute(q)]

    # --- fills ---------------------------------------------------------------
    def apply_fill(self, order_id, *, qty, price, ts, exec_id=None, fee=0.0) -> int | None:
        """Book one execution of an order. Returns the fill id, or None if ``exec_id`` was already booked."""
        qty, price, fee = float(qty), float(price), float(fee or 0.0)
        if qty <= 0:
            raise ValueError(f"fill qty must be positive, not {qty}")
        try:
            with self.engine.begin() as c:
                if exec_id is not None and c.execute(
                        select(S.fill.c.id).where(S.fill.c.broker_exec_id == exec_id)).first():
                    return None
                o = c.execute(select(S.order_).where(S.order_.c.id == order_id)).first()
                if o is None:
                    raise KeyError(order_id)
                return self._apply_fill(c, o, qty, price, ts, exec_id, fee)
        except IntegrityError:
            # a second process booked the same execution between our check and insert
            if exec_id is not None:
                with self.engine.connect() as c:
                    if c.execute(select(S.fill.c.id).where(S.fill.c.broker_exec_id == exec_id)).first():
                        return None
            raise

    def _apply_fill(self, c: Connection, o, qty, price, ts, exec_id, fee) -> int:
        book_id, symbol, side = o.book_id, o.symbol, o.side
        s = qty if side == "buy" else -qty
        slip = None
        if o.ref_price:
            slip = (price - o.ref_price) / o.ref_price * 1e4 * (1 if side == "buy" else -1)
        fill_id = int(c.execute(insert(S.fill).values(
            order_id=o.id, book_id=book_id, broker_exec_id=exec_id, ts=ts, symbol=symbol, side=side, qty=qty,
            price=price, fee=fee, ref_price=o.ref_price, slippage_bps=slip)).inserted_primary_key[0])
        c.execute(insert(S.cash_ledger).values(book_id=book_id, ts=ts, kind="fill", amount=-s * price,
                                               fill_id=fill_id, note=f"{side} {qty:g} {symbol} @ {price:g}"))
        if fee:
            c.execute(insert(S.cash_ledger).values(book_id=book_id, ts=ts, kind="fee", amount=-fee, fill_id=fill_id))

        # order: cumulative fill quantity and average price
        old_f = o.filled_qty or 0.0
        new_f = old_f + qty
        avg = ((o.filled_avg_price or 0.0) * old_f + price * qty) / new_f
        status = o.status
        if status not in TERMINAL or status == "filled":
            status = "filled" if new_f >= o.qty - EPS else "partially_filled"
        c.execute(update(S.order_).where(S.order_.c.id == o.id).values(
            filled_qty=new_f, filled_avg_price=avg, status=status, updated_at=ts))
        c.execute(insert(S.order_event).values(
            order_id=o.id, ts=ts, event="fill" if new_f >= o.qty - EPS else "partial_fill", status=status,
            payload=_json({"qty": qty, "price": price, "exec_id": exec_id, "fee": fee})))

        # position at average cost
        pkey = and_(S.position.c.book_id == book_id, S.position.c.symbol == symbol)
        p = c.execute(select(S.position).where(pkey)).first()
        q0 = p.qty if p else 0.0
        a0 = (p.avg_price or 0.0) if p else 0.0
        realized = p.realized_pnl if p else 0.0
        if _sign(q0) == 0 or _sign(q0) == _sign(s):
            q1 = q0 + s
            a1 = (abs(q0) * a0 + qty * price) / abs(q1)
            closing = 0.0
        else:
            closing = min(qty, abs(q0))
            realized += closing * (price - a0) * _sign(q0)
            q1 = q0 + s
            if abs(q1) <= EPS:
                q1, a1 = 0.0, None
            elif _sign(q1) != _sign(q0):
                a1 = price
            else:
                a1 = a0
        realized -= fee
        vals = dict(qty=q1, avg_price=a1, realized_pnl=realized, updated_at=ts)
        if p:
            c.execute(update(S.position).where(pkey).values(**vals))
        else:
            c.execute(insert(S.position).values(book_id=book_id, symbol=symbol, **vals))

        # round trips
        self._update_trades(c, o, book_id, symbol, q0, s, qty, price, ts, fee, closing)
        return fill_id

    def _update_trades(self, c, o, book_id, symbol, q0, s, qty, price, ts, fee, closing):
        T = S.trade
        t = c.execute(select(T).where(and_(T.c.book_id == book_id, T.c.symbol == symbol, T.c.exit_ts.is_(None)))
                      .order_by(T.c.id.desc()).limit(1)).first()
        opening = qty - closing  # part of the fill that opens or adds
        fee_close = fee * closing / qty
        fee_open = fee - fee_close
        if t is not None and closing > 0:
            exit_q0 = t.exit_qty or 0.0
            exit_q1 = exit_q0 + closing
            exit_px = ((t.exit_price or 0.0) * exit_q0 + price * closing) / exit_q1
            fees = (t.fees or 0.0) + fee_close
            d = 1 if t.side == "long" else -1
            entry_q = t.entry_qty or t.qty
            gross = (exit_px - t.entry_price) * exit_q1 * d
            vals = dict(exit_qty=exit_q1, exit_price=exit_px, fees=fees, pnl=gross - fees)
            if abs(q0) - closing <= EPS:  # back to flat: the trade is closed
                vals.update(exit_ts=ts, exit_decision_id=o.decision_id,
                            return_bps=(gross - fees) / (t.entry_price * entry_q) * 1e4 if t.entry_price else None)
            c.execute(update(T).where(T.c.id == t.id).values(**vals))
            if abs(q0) - closing <= EPS:
                t = None
        if opening > EPS:
            if t is None:  # from flat (or through zero): a new trade
                c.execute(insert(T).values(
                    book_id=book_id, symbol=symbol, side="long" if s > 0 else "short", qty=opening, entry_ts=ts,
                    entry_price=price, entry_decision_id=o.decision_id, entry_qty=opening, exit_qty=0.0,
                    fees=fee_open, pnl=-fee_open))
            else:  # adding to the open trade
                entry_q0 = t.entry_qty or t.qty
                entry_q1 = entry_q0 + opening
                size = abs(q0 + s)
                fees = (t.fees or 0.0) + fee_open
                exit_q = t.exit_qty or 0.0
                entry_px = (t.entry_price * entry_q0 + price * opening) / entry_q1
                d = 1 if t.side == "long" else -1
                gross = ((t.exit_price or 0.0) - entry_px) * exit_q * d if exit_q else 0.0
                c.execute(update(T).where(T.c.id == t.id).values(
                    qty=max(t.qty, size), entry_qty=entry_q1, entry_price=entry_px, fees=fees, pnl=gross - fees))

    def trades(self, book_id=None) -> list[dict]:
        q = select(S.trade).order_by(S.trade.c.id)
        if book_id is not None:
            q = q.where(S.trade.c.book_id == book_id)
        with self.engine.connect() as c:
            return [dict(r._mapping) for r in c.execute(q)]

    def fills(self, book_id=None) -> list[dict]:
        q = select(S.fill).order_by(S.fill.c.id)
        if book_id is not None:
            q = q.where(S.fill.c.book_id == book_id)
        with self.engine.connect() as c:
            return [dict(r._mapping) for r in c.execute(q)]


__all__ = ["Ledger", "TERMINAL", "MODES", "DELAYED", "ny_day", "ny_day_start_utc"]
