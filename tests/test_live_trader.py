"""Trader loop with in-memory fakes of the CORE signatures and a fake clock."""

from __future__ import annotations

from datetime import datetime, timedelta, timezone

import pandas as pd

from trading_lab.live.strategies import Target
from trading_lab.live.trader import MemoryLedger, Trader, iso, round_down

NY = "America/New_York"


def ny(s: str) -> datetime:
    return pd.Timestamp(s, tz=NY).tz_convert("UTC").to_pydatetime()


class FakeClock:
    def __init__(self, t):
        self.t = t
        self.sleeps = []

    def now(self):
        return self.t

    def sleep(self, s):
        self.sleeps.append(s)
        self.t += timedelta(seconds=s)


class FakeBroker:
    def __init__(self, open_, close, next_open=None):
        self.open_, self.close, self.next_open = open_, close, next_open
        self.calls = 0

    def clock(self):
        self.calls += 1
        return {"is_open": self.open_, "next_close": self.close, "next_open": self.next_open,
                "timestamp": None}

    def account(self):
        return {"equity": 100_000.0}


class FakeLedger(MemoryLedger):
    """MemoryLedger with working orders and call records (as CORE's Ledger would hold them)."""

    def __init__(self, books):
        super().__init__(books, out=lambda m: None)
        self.orders = []
        self.alerts = []
        self.snapshots = 0
        self.heartbeats = 0

    def open_orders(self, book_id=None, symbol=None):
        return [o for o in self.orders if o["status"] == "accepted"
                and (book_id is None or o["book_id"] == book_id) and (symbol is None or o["symbol"] == symbol)]

    def alert(self, level, kind, message, book_id=None):
        self.alerts.append((level, kind, message, book_id))

    def snapshot(self, ts, prices, account_equity=None, account_cash=None):
        self.snapshots += 1

    def heartbeat(self, name, info):
        self.heartbeats += 1


class FakeRouter:
    """Router contract: delta = target - (position + working). Orders stay working unless fill=True."""

    def __init__(self, ledger: FakeLedger, fill=False):
        self.ledger, self.fill = ledger, fill
        self.sent = []
        self.flattens = []
        self.polls = 0

    def set_target(self, book_id, symbol, target_qty, *, decision_id=None, ref_price=None):
        held = self.ledger.position_qty(book_id, symbol) + sum(
            (o["qty"] if o["side"] == "buy" else -o["qty"]) for o in self.ledger.open_orders(book_id, symbol))
        delta = target_qty - held
        if delta == 0:
            return None
        oid = f"{book_id}-{len(self.ledger.orders) + 1}"
        self.sent.append((book_id, symbol, delta))
        if self.fill:
            self.ledger.pos[(book_id, symbol)] = self.ledger.position_qty(book_id, symbol) + delta
            self.ledger.cash_[book_id] -= delta * ref_price
        else:
            self.ledger.orders.append({"id": oid, "book_id": book_id, "symbol": symbol, "qty": abs(delta),
                                       "filled_qty": 0.0, "side": "buy" if delta > 0 else "sell",
                                       "status": "accepted"})
        return oid

    def poll(self):
        self.polls += 1
        return 0

    def flatten(self, book_id=None, reason=""):
        self.flattens.append(reason)
        for (b, s), q in list(self.ledger.pos.items()):
            if q:
                self.set_target(b, s, 0.0, ref_price=100.0)

    def reconcile(self):
        return []

    def process_controls(self):
        pass


class FakeFeed:
    def __init__(self, price=100.0):
        self.price = price
        self.updates = []

    def update(self, now):
        self.updates.append(now)
        return {"SPY": None}

    def sessions(self):
        return {}

    def prices(self):
        return {"SPY": self.price, "QQQ": self.price}


def const_strategy(exposure, raise_for=None):
    class S:
        id = "const"

        def __init__(self, symbols, params):
            self.symbols = symbols

        def on_minute(self, now, sessions, current_exposure):
            if raise_for and self.symbols[0] == raise_for:
                raise ValueError("boom")
            return [Target(s, exposure, 100.0, pd.Timestamp(now).isoformat(), "test", {"price": 100.0})
                    for s in self.symbols]
    return S


def books(*specs):
    return [{"id": b, "strategy_id": "const", "symbols": [s], "params": {}, "capital": 30_000.0, "status": "active"}
            for b, s in specs]


def make(exposure=1.0, fill=False, raise_for=None, specs=(("a", "SPY"),), start="2026-12-08 10:00:00"):
    led = FakeLedger(books(*specs))
    router = FakeRouter(led, fill=fill)
    clock = FakeClock(ny(start))
    broker = FakeBroker(True, ny("2026-12-08 16:00"))
    trader = Trader(led, router, broker, FakeFeed(), clock, registry={"const": const_strategy(exposure, raise_for)})
    return led, router, clock, broker, trader


def test_round_down():
    assert round_down(299.9999) == 299 and round_down(-299.9) == -299 and round_down(300.0) == 300


def test_decisions_and_no_double_orders_on_restart():
    led, router, clock, broker, trader = make(fill=False)
    trader.run(until=ny("2026-12-08 10:03:00"))
    # 30,000 / 100 = 300 shares, sent once although the strategy says "long" every minute
    assert router.sent == [("a", "SPY", 300.0)]
    assert len(led.decisions) == 1 and led.decisions[0]["target_qty"] == 300
    # restart: a new trader on the same ledger and broker state sends nothing more
    t2 = Trader(led, router, broker, FakeFeed(), clock, registry=trader.registry)
    t2.run(until=ny("2026-12-08 10:06:00"))
    assert router.sent == [("a", "SPY", 300.0)] and len(led.decisions) == 1
    # same once the order has filled
    led.orders.clear()
    led.pos[("a", "SPY")] = 300.0
    Trader(led, router, broker, FakeFeed(), clock, registry=trader.registry).run(until=ny("2026-12-08 10:09:00"))
    assert router.sent == [("a", "SPY", 300.0)]
    assert led.snapshots >= 8 and led.heartbeats >= 8 and router.polls > 0


def test_reversal_goes_through_zero_in_one_target():
    led, router, clock, broker, trader = make(exposure=-1.0, fill=True)
    led.pos[("a", "SPY")] = 300.0
    led.cash_["a"] = 0.0
    trader.run(until=ny("2026-12-08 10:01:30"))
    assert router.sent == [("a", "SPY", -600.0)]


def test_flatten_two_minutes_before_close_and_nothing_after():
    led, router, clock, broker, trader = make(fill=True, start="2026-12-08 15:56:30")
    trader.run(until=ny("2026-12-08 16:00:00"))
    assert router.flattens == ["end of day"]
    # long at 15:57, flattened at 15:58; no decision from 15:58 on
    assert router.sent == [("a", "SPY", 300.0), ("a", "SPY", -300.0)]
    assert max(d["ts"] for d in led.decisions) < iso(ny("2026-12-08 15:58"))
    assert led.pos[("a", "SPY")] == 0.0


def test_flatten_on_early_close():
    led, router, clock, broker, trader = make(fill=True, start="2026-11-27 12:55:30")
    broker.close = ny("2026-11-27 13:00")
    trader.run(until=ny("2026-11-27 12:59:30"))
    assert router.flattens == ["end of day"]
    last = max(d["ts"] for d in led.decisions)
    assert last < iso(ny("2026-11-27 12:58"))


def test_one_book_failing_does_not_stop_the_others():
    led, router, clock, broker, trader = make(raise_for="SPY", specs=(("a", "SPY"), ("b", "QQQ")))
    trader.run(until=ny("2026-12-08 10:01:30"))
    assert router.sent == [("b", "QQQ", 300.0)]
    assert led.alerts and led.alerts[0][3] == "a" and "boom" in led.alerts[0][2]


def test_sleeps_until_open_without_busy_loop():
    led, router, clock, broker, trader = make(start="2026-12-08 06:00:00")
    broker.open_ = False
    broker.next_open = ny("2026-12-08 09:30")
    trader.run(until=ny("2026-12-08 09:29:00"))
    # 3.5 hours asleep in chunks of at most 15 minutes: a handful of clock calls, no decision
    assert broker.calls <= 16 and max(clock.sleeps) == 900 and not router.sent


# --- integration with CORE: real Ledger and Router on a temp SQLite DB, FakeBroker ------------------

def test_integration_ledger_router_fake_broker(tmp_path):
    from trading_lab.live import schema as S
    from trading_lab.live.broker import FakeBroker
    from trading_lab.live.ledger import Ledger
    from trading_lab.live.router import Router

    eng = S.engine(f"sqlite:///{tmp_path / 'live.db'}")
    S.create_all(eng)
    led = Ledger(eng)
    led.upsert_strategy("const", "test")
    led.create_book("aa", "const", "A", ["SPY"], {}, "paper", 30_000.0)
    led.create_book("bb", "const", "B", ["QQQ"], {}, "shadow", 30_000.0)
    clock = FakeClock(ny("2026-12-08 10:00:00"))
    broker = FakeBroker({"SPY": 100.0, "QQQ": 100.0}, spread=0.02, now=clock.now)
    broker.next_close = ny("2026-12-08 16:00")
    broker.clock = lambda: {"is_open": True, "next_close": ny("2026-12-08 16:00"),
                            "next_open": ny("2026-12-09 09:30"), "timestamp": clock.now()}
    router = Router(led, broker, now=lambda: iso(clock.now()))
    reg = {"const": const_strategy(1.0)}
    Trader(led, router, broker, FakeFeed(), clock, registry=reg).run(until=ny("2026-12-08 10:03:00"))
    # decision -> order -> fill -> position, once per book
    assert len(broker.submitted) == 1 and broker.submitted[0]["qty"] == 300   # 30,000 / 100
    assert led.position_qty("aa", "SPY") == 300 and led.position_qty("bb", "QQQ") > 0
    assert not led.open_orders()
    n_orders = len(led.orders())
    # restart: new Ledger, Router, Trader on the same DB and broker: no new order
    led2 = Ledger(eng)
    router2 = Router(led2, broker, now=lambda: iso(clock.now()))
    Trader(led2, router2, broker, FakeFeed(), clock, registry=reg).run(until=ny("2026-12-08 10:06:00"))
    assert len(broker.submitted) == 1 and len(led2.orders()) == n_orders
    # the strategy flips to short: one decision, the flip goes through zero, ends at the short target
    reg["const"] = const_strategy(-1.0)
    Trader(led2, router2, broker, FakeFeed(), clock, registry=reg).run(until=ny("2026-12-08 10:09:00"))
    assert led2.position_qty("aa", "SPY") < 0 and broker.positions()["SPY"] == led2.position_qty("aa", "SPY")
    assert len(broker.submitted) == 3   # close 300, then open the short


def test_record_inputs_writes_one_json_line_per_evaluation(tmp_path):
    import json
    from datetime import datetime, timezone

    from trading_lab.live.strategies import Target
    from trading_lab.live.trader import Trader

    tr = Trader(None, None, None, None, inputs_dir=tmp_path)
    now = datetime(2026, 12, 8, 15, 0, 5, tzinfo=timezone.utc)
    t = Target("QQQ", 0.0, 650.0, "2026-12-08T14:59:00Z", "inside", {"price": 650.0, "ub": 652.0, "lb": None})
    tr.record_inputs("namqqq", now, t)
    tr.record_inputs("namqqq", now, t)
    lines = (tmp_path / "namqqq" / "2026-12-08.jsonl").read_text().splitlines()
    assert len(lines) == 2
    row = json.loads(lines[0])
    assert row["ub"] == 652.0 and row["lb"] is None and row["bar_ts"] == "2026-12-08T14:59:00Z"
    Trader(None, None, None, None).record_inputs("namqqq", now, t)   # no folder set: nothing happens
