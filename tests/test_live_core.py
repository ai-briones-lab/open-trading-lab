"""Ledger, risk, router, broker of the live platform. Temp SQLite always; SQL Server too when
TRADING_LAB_TEST_DB_URL is set (tables dropped and recreated per test). No order ever reaches Alpaca."""

from __future__ import annotations

import json
import os

import pytest

sa = pytest.importorskip("sqlalchemy")

from trading_lab.alpaca import AlpacaClient, AlpacaError  # noqa: E402
from trading_lab.config import Settings  # noqa: E402
from trading_lab.live import schema as S  # noqa: E402
from trading_lab.live.broker import AlpacaBroker, FakeBroker, iso_z  # noqa: E402
from trading_lab.live.ledger import Ledger  # noqa: E402
from trading_lab.live.router import Router  # noqa: E402

TEST_URL = os.environ.get("TRADING_LAB_TEST_DB_URL")
PARAMS = ["sqlite"] + (["server"] if TEST_URL else [])


@pytest.fixture(params=PARAMS)
def engine(request, tmp_path):
    if request.param == "sqlite":
        eng = S.engine(f"sqlite:///{tmp_path / 'live.db'}")
    else:
        eng = S.engine(TEST_URL)
        S.metadata.drop_all(eng)
    S.create_all(eng)
    yield eng
    eng.dispose()


class Clock:
    def __init__(self, ts="2026-12-08T15:00:00Z"):
        self.ts = ts

    def __call__(self):
        return self.ts


def make(engine, mode="paper", books=(("aa", "SPY", 10_000.0),), **kw):
    led = Ledger(engine)
    led.upsert_strategy("st", "Test strategy")
    for bid, sym, cap in books:
        led.create_book(bid, "st", f"book {bid}", [sym], {"x": 1}, mode, cap, **kw)
    return led


def ts(n):
    return f"2026-12-08T15:{n:02d}:00Z"


def fill(led, book, sym, side, qty, price, n, exec_id=None, fee=0.0, ref=None):
    oid = led.new_order(book, sym, side, qty, ref_price=ref, now=ts(n))
    return oid, led.apply_fill(oid, qty=qty, price=price, ts=ts(n), exec_id=exec_id, fee=fee)


# --- ledger arithmetic -------------------------------------------------------------------------------------
def test_long_round_trip(engine):
    led = make(engine)
    fill(led, "aa", "SPY", "buy", 10, 100.0, 1, fee=1.0, ref=99.9)
    assert led.cash("aa") == pytest.approx(10_000 - 1000 - 1)
    assert led.position_qty("aa", "SPY") == 10
    assert led.equity("aa", {"SPY": 101.0}) == pytest.approx(10_000 - 1 + 10)
    fill(led, "aa", "SPY", "buy", 10, 102.0, 2)
    p = led.positions("aa")[0]
    assert p["avg_price"] == pytest.approx(101.0)
    fill(led, "aa", "SPY", "sell", 20, 103.0, 3, fee=1.0)
    assert led.position_qty("aa", "SPY") == 0
    assert led.positions("aa") == []
    assert led.cash("aa") == pytest.approx(10_000 + 40 - 2)
    (t,) = led.trades("aa")
    assert (t["side"], t["qty"], t["exit_ts"]) == ("long", 20, ts(3))
    assert t["entry_price"] == pytest.approx(101.0) and t["exit_price"] == pytest.approx(103.0)
    assert t["pnl"] == pytest.approx(38.0)
    assert t["return_bps"] == pytest.approx(38.0 / 2020 * 1e4)
    f = led.fills("aa")[0]
    assert f["slippage_bps"] == pytest.approx((100 - 99.9) / 99.9 * 1e4)


def test_short_and_realized(engine):
    led = make(engine)
    fill(led, "aa", "SPY", "sell", 10, 100.0, 1, ref=100.1)
    assert led.position_qty("aa", "SPY") == -10
    assert led.cash("aa") == pytest.approx(11_000)
    assert led.equity("aa", {"SPY": 98.0}) == pytest.approx(10_020)
    fill(led, "aa", "SPY", "buy", 4, 98.0, 2)
    p = led.positions("aa")[0]
    assert (p["qty"], p["avg_price"], p["realized_pnl"]) == (-6, pytest.approx(100.0), pytest.approx(8.0))
    t = led.trades("aa")[0]
    assert t["exit_ts"] is None and t["side"] == "short"
    assert led.fills("aa")[0]["slippage_bps"] == pytest.approx((100.1 - 100) / 100.1 * 1e4)  # sold low: cost


def test_through_zero(engine):
    led = make(engine)
    fill(led, "aa", "SPY", "buy", 10, 100.0, 1)
    fill(led, "aa", "SPY", "sell", 25, 104.0, 2, fee=2.5)
    p = led.positions("aa")[0]
    assert p["qty"] == -15 and p["avg_price"] == pytest.approx(104.0)
    assert p["realized_pnl"] == pytest.approx(40 - 2.5)
    t1, t2 = led.trades("aa")
    assert t1["side"] == "long" and t1["exit_ts"] == ts(2) and t1["pnl"] == pytest.approx(40 - 1.0)
    assert t2["side"] == "short" and t2["exit_ts"] is None and t2["qty"] == 15 and t2["fees"] == pytest.approx(1.5)
    fill(led, "aa", "SPY", "buy", 15, 103.0, 3)
    t2 = led.trades("aa")[1]
    assert t2["exit_ts"] == ts(3) and t2["pnl"] == pytest.approx(15 - 1.5)
    assert led.cash("aa") == pytest.approx(10_000 + 40 + 15 - 2.5)


def test_partial_and_idempotent_fills(engine):
    led = make(engine)
    oid = led.new_order("aa", "SPY", "buy", 10, ref_price=100.0, now=ts(1))
    assert led.apply_fill(oid, qty=4, price=100.0, ts=ts(1), exec_id="e1") is not None
    assert led.apply_fill(oid, qty=4, price=100.0, ts=ts(1), exec_id="e1") is None
    o = led.order(oid)
    assert (o["status"], o["filled_qty"]) == ("partially_filled", 4)
    assert led.open_orders("aa")[0]["remaining"] == 6
    led.apply_fill(oid, qty=6, price=101.0, ts=ts(2), exec_id="e2")
    o = led.order(oid)
    assert o["status"] == "filled" and o["filled_avg_price"] == pytest.approx(100.6)
    assert led.open_orders() == []
    assert led.position_qty("aa", "SPY") == 10 and len(led.fills()) == 2
    # shadow fills have no exec id: several NULLs are allowed
    led.apply_fill(led.new_order("aa", "SPY", "sell", 1, now=ts(3)), qty=1, price=101.0, ts=ts(3))
    led.apply_fill(led.new_order("aa", "SPY", "sell", 1, now=ts(3)), qty=1, price=101.0, ts=ts(3))
    assert led.position_qty("aa", "SPY") == 8


def test_two_books_one_symbol(engine):
    led = make(engine, books=(("aa", "SPY", 10_000.0), ("bb", "SPY", 5_000.0)))
    fill(led, "aa", "SPY", "buy", 10, 100.0, 1)
    fill(led, "bb", "SPY", "sell", 5, 100.0, 1)
    assert led.position_qty("aa", "SPY") == 10 and led.position_qty("bb", "SPY") == -5
    assert led.cash("aa") == 9_000 and led.cash("bb") == 5_500
    assert len(led.trades("aa")) == 1 and len(led.trades("bb")) == 1


def test_order_ids_and_restart(engine):
    led = make(engine)
    a = led.new_order("aa", "SPY", "buy", 1, now=ts(1))
    b = led.new_order("aa", "SPY", "buy", 1, now=ts(2))
    assert (a, b) == ("aa-20261208-1", "aa-20261208-2")
    led2 = Ledger(engine)  # a new process on the same database
    assert led2.new_order("aa", "SPY", "buy", 1, now=ts(3)) == "aa-20261208-3"
    assert led2.new_order("aa", "SPY", "buy", 1, now="2026-12-09T15:00:00Z") == "aa-20261209-1"
    # New York date: 00:30 UTC on the 10th is still the 9th in New York
    assert led2.new_order("aa", "SPY", "buy", 1, now="2026-12-10T00:30:00Z") == "aa-20261209-2"


def test_snapshots_and_day_start(engine):
    led = make(engine)
    assert led.day_start_equity("aa", "2026-12-08") == 10_000
    fill(led, "aa", "SPY", "buy", 10, 100.0, 1)
    led.snapshot("2026-12-07T20:59:00Z", {"SPY": 99.0})
    led.snapshot("2026-12-07T21:00:00Z", {"SPY": 98.0}, account_equity=100_500.0, account_cash=90_000.0)
    led.snapshot("2026-12-07T21:00:00Z", {"SPY": 98.5}, account_equity=100_600.0, account_cash=90_000.0)  # upsert
    led.snapshot("2026-12-08T15:00:00Z", {"SPY": 90.0})
    assert led.day_start_equity("aa", "2026-12-08") == pytest.approx(10_000 - 15)
    with engine.connect() as c:
        rows = c.execute(sa.select(S.equity_snapshot).where(S.equity_snapshot.c.book_id == "ACCOUNT")).all()
    assert len(rows) == 1 and rows[0].equity == 100_600 and rows[0].position_value == 10_600


def test_misc_tables(engine):
    led = make(engine)
    led.heartbeat("trader", {"a": 1})
    led.heartbeat("trader", {"a": 2})
    with engine.connect() as c:
        hb = c.execute(sa.select(S.heartbeat)).all()
    assert len(hb) == 1 and json.loads(hb[0].info) == {"a": 2}
    d = led.record_decision("aa", "SPY", ts=ts(1), bar_ts=ts(0), target_exposure=1.0, target_qty=99, price=100.0,
                            reason="above vwap", inputs={"vwap": 99.5})
    assert isinstance(d, int)
    assert led.books()[0]["symbols"] == ["SPY"] and led.books()[0]["params"] == {"x": 1}
    led.set_book_status("aa", "paused")
    assert led.books() == [] and len(led.books(None)) == 1
    with pytest.raises(ValueError):
        led.create_book("aa", "st", "again", ["SPY"], {}, "paper", 1.0)
    led.upsert_strategy("st", "Renamed")


# --- router: shadow, paper, risk ---------------------------------------------------------------------------
def test_shadow_fills_at_quote(engine):
    led = make(engine, mode="shadow")
    br = FakeBroker({"SPY": 100.0}, spread=0.10)
    r = Router(led, br, now=Clock())
    oid = r.set_target("aa", "SPY", 50, ref_price=100.0)
    assert led.order(oid)["status"] == "filled" and br.submitted == []
    assert led.positions("aa")[0]["avg_price"] == pytest.approx(100.05)
    assert r.set_target("aa", "SPY", 50) is None
    br.set_price("SPY", 101.0)
    r.set_target("aa", "SPY", -20)
    assert led.position_qty("aa", "SPY") == -20
    assert led.fills("aa")[-1]["price"] == pytest.approx(100.95)


def test_paper_order_poll_and_partial(engine):
    led = make(engine)
    br = FakeBroker({"SPY": 100.0}, spread=0.0)
    br.partial = 0.5
    r = Router(led, br, now=Clock())
    oid = r.set_target("aa", "SPY", 40, ref_price=100.0)
    assert br.submitted[0]["client_order_id"] == oid and br.submitted[0]["qty"] == 40
    assert led.position_qty("aa", "SPY") == 0  # fills come through poll
    assert r.poll() == 1
    assert led.position_qty("aa", "SPY") == 20 and led.order(oid)["status"] == "partially_filled"
    # same target again: the working remainder counts, no second order
    assert r.set_target("aa", "SPY", 40) is None and len(br.submitted) == 1
    br.step()
    assert r.poll() == 1 and r.poll() == 0
    o = led.order(oid)
    assert o["status"] == "filled" and o["broker_order_id"] == br.orders[oid]["id"]
    assert led.position_qty("aa", "SPY") == 40 and r.pending() == {}


def test_late_fill_activity_keeps_order_working(engine):
    led = make(engine)
    br = FakeBroker({"SPY": 100.0})
    br.activity_lag = 2
    r = Router(led, br, now=Clock())
    oid = r.set_target("aa", "SPY", 10, ref_price=100.0)
    assert r.poll() == 0
    assert led.order(oid)["status"] == "accepted"   # broker says filled, the ledger lacks the fill: still working
    assert r.set_target("aa", "SPY", 10) is None and len(br.submitted) == 1
    assert r.poll() == 0
    assert r.poll() == 1
    assert led.position_qty("aa", "SPY") == 10 and led.order(oid)["status"] == "filled"


def test_flip_goes_through_zero_in_two_orders(engine):
    led = make(engine)
    br = FakeBroker({"SPY": 100.0})
    r = Router(led, br, now=Clock())
    r.set_target("aa", "SPY", 30, ref_price=100.0)
    r.poll()
    r.set_target("aa", "SPY", -30, ref_price=100.0)
    assert [o["qty"] for o in br.submitted] == [30, 30] and br.submitted[1]["side"] == "sell"
    r.poll()  # books the fill of the closing order and sends the opening one
    r.poll()
    assert [o["qty"] for o in br.submitted] == [30, 30, 30]
    assert led.position_qty("aa", "SPY") == -30 and br.positions() == {"SPY": -30}


def test_reject_is_recorded(engine):
    led = make(engine)
    br = FakeBroker({"SPY": 100.0})
    br.reject_next = "insufficient buying power"
    r = Router(led, br, now=Clock())
    oid = r.set_target("aa", "SPY", 10, ref_price=100.0)
    o = led.order(oid)
    assert o["status"] == "rejected" and "insufficient" in o["reason"]
    assert led.alerts()[0]["kind"] == "reject" and r.pending() == {}


def test_risk_blocks(engine):
    led = make(engine, max_orders_per_day=2)
    br = FakeBroker({"SPY": 100.0})
    r = Router(led, br, now=Clock())
    # leverage: 10,000 equity x 1.0 (+1 % slack) -> 102 shares at 100 is over
    oid = r.set_target("aa", "SPY", 102, ref_price=100.0)
    assert led.order(oid)["status"] == "blocked" and br.submitted == []
    assert led.alerts()[0]["kind"] == "risk_block"
    r.set_target("aa", "SPY", 50, ref_price=100.0)
    r.poll()
    r.set_target("aa", "SPY", 60, ref_price=100.0)
    r.poll()
    oid = r.set_target("aa", "SPY", 70, ref_price=100.0)  # third order today
    assert "max orders" in led.order(oid)["reason"]
    r.set_target("aa", "SPY", 0, ref_price=100.0)          # reducing passes anyway
    r.poll()
    assert led.position_qty("aa", "SPY") == 0
    # paused book: adding blocked
    led.set_book_status("aa", "paused")
    oid = r.set_target("aa", "SPY", -5, ref_price=100.0)
    assert led.order(oid)["status"] == "blocked" and "paused" in led.order(oid)["reason"]


def test_daily_loss_pauses_book(engine):
    led = make(engine, max_daily_loss_pct=3.0)
    br = FakeBroker({"SPY": 100.0}, spread=0.0)
    r = Router(led, br, now=Clock())
    r.set_target("aa", "SPY", 90, ref_price=100.0)
    r.poll()
    oid = r.set_target("aa", "SPY", 95, ref_price=96.0)  # equity 10,000 - 360: down 3.6 %
    assert led.order(oid)["status"] == "blocked" and led.book("aa")["status"] == "paused"
    r.poll()                                             # the book was flattened with the pause
    assert led.position_qty("aa", "SPY") == 0


def test_daily_loss_flattens_a_book_that_is_not_trading(engine):
    led = make(engine, max_daily_loss_pct=3.0)
    br = FakeBroker({"SPY": 100.0}, spread=0.0)
    r = Router(led, br, now=Clock())
    r.set_target("aa", "SPY", 90, ref_price=100.0)
    r.poll()
    assert r.enforce_loss_limits({"SPY": 98.0}) == []    # down 1.8 %: nothing
    assert led.book("aa")["status"] == "active" and led.position_qty("aa", "SPY") == 90
    br.prices["SPY"] = 96.0
    assert r.enforce_loss_limits({"SPY": 96.0}) == ["aa"]   # down 3.6 %
    r.poll()
    assert led.book("aa")["status"] == "paused" and led.position_qty("aa", "SPY") == 0
    assert r.enforce_loss_limits({"SPY": 90.0}) == []    # paused books are left alone
    assert any("paused and flattened" in a["message"] for a in led.alerts())


def test_wash_trade_wait_two_books(engine):
    led = make(engine, books=(("aa", "SPY", 10_000.0), ("bb", "SPY", 10_000.0)))
    br = FakeBroker({"SPY": 100.0})
    br.delay = True
    r = Router(led, br, now=Clock())
    r.set_target("aa", "SPY", 10, ref_price=100.0)
    assert r.set_target("bb", "SPY", -10, ref_price=100.0) is None   # aa's buy is working: wait
    assert len(br.submitted) == 1 and r.pending()[("bb", "SPY")] == -10
    br.step()
    r.poll()   # books aa's fill; bb may now sell, the account goes from +10 to 0 (no flip)
    r.poll()
    assert len(br.submitted) == 2 and br.submitted[1]["side"] == "sell"
    br.step()
    r.poll()
    assert led.position_qty("aa", "SPY") == 10 and led.position_qty("bb", "SPY") == -10
    assert br.positions() == {}
    assert all(row["ok"] for row in r.reconcile())


def test_reconcile_alerts_on_difference(engine):
    led = make(engine)
    br = FakeBroker({"SPY": 100.0})
    r = Router(led, br, now=Clock())
    r.set_target("aa", "SPY", 10, ref_price=100.0)
    r.poll()
    assert r.reconcile() == [{"symbol": "SPY", "books_qty": 10, "broker_qty": 10, "diff": 0, "ok": 1}]
    br.pos["QQQ"] = 3.0  # a position no book holds
    rows = r.reconcile()
    assert [x["symbol"] for x in rows if not x["ok"]] == ["QQQ"]
    assert led.alerts()[0]["kind"] == "reconciliation"
    n = len(led.alerts())
    r.reconcile()
    assert len(led.alerts()) == n  # same difference: no second alert
    with engine.connect() as c:
        assert c.execute(sa.select(sa.func.count()).select_from(S.reconciliation)).scalar() == 5


def test_flatten_and_controls(engine):
    led = make(engine, books=(("aa", "SPY", 10_000.0), ("bb", "QQQ", 10_000.0)))
    br = FakeBroker({"SPY": 100.0, "QQQ": 50.0})
    r = Router(led, br, now=Clock())
    r.set_target("aa", "SPY", 10, ref_price=100.0)
    r.set_target("bb", "QQQ", -20, ref_price=50.0)
    r.poll()
    br.delay = True
    r.set_target("aa", "SPY", 30, ref_price=100.0)   # a working buy, then flatten
    r.flatten("aa", reason="test")
    assert br.orders[led.open_orders("aa")[0]["id"]]["status"] == "canceled"
    br.delay = False
    r.poll()
    r.poll()
    assert led.position_qty("aa", "SPY") == 0 and led.position_qty("bb", "QQQ") == -20
    led.add_control("pause", "bb")
    led.add_control("bogus")
    r.process_controls()
    assert led.book("bb")["status"] == "paused"
    led.add_control("kill")
    r.process_controls()
    r.poll()
    assert led.positions() == [] and {b["status"] for b in led.books(None)} == {"paused"}
    with engine.connect() as c:
        st = [x.status for x in c.execute(sa.select(S.control).order_by(S.control.c.id))]
    assert st == ["done", "failed", "done"]
    led.add_control("resume")
    r.process_controls()
    assert len(led.books()) == 2


def test_restart_continues(engine):
    led = make(engine)
    br = FakeBroker({"SPY": 100.0})
    br.delay = True
    r = Router(led, br, now=Clock())
    oid = r.set_target("aa", "SPY", 10, ref_price=100.0)
    # the process dies; a new one starts on the same database and broker
    led2 = Ledger(engine)
    r2 = Router(led2, br, now=Clock())
    assert r2.set_target("aa", "SPY", 10, ref_price=100.0) is None   # the working order counts
    br.step()
    assert r2.poll() == 1
    assert led2.position_qty("aa", "SPY") == 10 and led2.order(oid)["status"] == "filled"
    oid2 = r2.set_target("aa", "SPY", 0, ref_price=100.0)
    assert oid2 == "aa-20261208-2"


# --- Alpaca broker on a mocked HTTP layer -------------------------------------------------------------------
class Resp:
    def __init__(self, status, body):
        self.status_code = status
        self._body = body
        self.text = json.dumps(body)
        self.content = self.text.encode()
        self.headers = {}

    def json(self):
        return self._body


class FakeSession:
    def __init__(self, routes):
        self.routes = routes   # (method, path suffix) -> Resp or exception
        self.calls = []

    def _go(self, method, url, params=None, json=None):
        self.calls.append((method, url, params, json))
        for (m, suffix), resp in self.routes.items():
            if m == method and url.endswith(suffix):
                if isinstance(resp, Exception):
                    raise resp
                return resp
        return Resp(404, {"message": "not found"})

    def get(self, url, params=None, timeout=None):
        return self._go("GET", url, params)

    def request(self, method, url, json=None, params=None, timeout=None):
        return self._go(method, url, params, json)


def alpaca(routes):
    st = Settings(key_id="k", secret_key="s", data_dir=".", trading_url="https://paper", data_url="https://data")
    client = AlpacaClient(st, per_minute=6000, max_retries=0)
    sess = FakeSession(routes)
    client._local.session = sess
    return AlpacaBroker(client), sess


ORDER = {"id": "b-1", "client_order_id": "aa-20261208-1", "symbol": "SPY", "side": "buy", "qty": "10",
         "status": "accepted", "filled_qty": "0", "filled_avg_price": None,
         "submitted_at": "2026-12-08T15:00:01.123456789Z"}


def test_alpaca_submit_and_parse():
    br, sess = alpaca({("POST", "/v2/orders"): Resp(200, ORDER)})
    o = br.submit("aa-20261208-1", "SPY", "buy", 10)
    method, url, _, body = sess.calls[0]
    assert (method, url) == ("POST", "https://paper/v2/orders")
    assert body == {"symbol": "SPY", "qty": "10", "side": "buy", "type": "market", "time_in_force": "day",
                    "client_order_id": "aa-20261208-1"}
    assert o["id"] == "b-1" and o["filled_qty"] == 0.0 and o["submitted_at"] == "2026-12-08T15:00:01.123456Z"


def test_alpaca_submit_refused_and_unknown_outcome():
    br, _ = alpaca({("POST", "/v2/orders"): Resp(403, {"message": "insufficient buying power"})})
    with pytest.raises(AlpacaError) as e:
        br.submit("aa-20261208-1", "SPY", "buy", 10)
    assert e.value.status_code == 403
    # network error on POST: the order may exist; found by our id -> returned, not sent again
    import requests
    br, sess = alpaca({("POST", "/v2/orders"): requests.ConnectionError("reset"),
                       ("GET", "/v2/orders:by_client_order_id"): Resp(200, ORDER)})
    assert br.submit("aa-20261208-1", "SPY", "buy", 10)["id"] == "b-1"
    assert [c[0] for c in sess.calls] == ["POST", "GET"]
    br, _ = alpaca({("POST", "/v2/orders"): requests.ConnectionError("reset")})
    with pytest.raises(AlpacaError):
        br.submit("aa-20261208-1", "SPY", "buy", 10)


def test_alpaca_order_cancel_fills_positions_quotes_clock():
    filled = dict(ORDER, status="filled", filled_qty="10", filled_avg_price="100.5")
    acts = [{"id": f"2026120815000{i}::x", "activity_type": "FILL", "transaction_time": "2026-12-08T15:00:02.5Z",
             "type": "fill", "price": "100.5", "qty": "5", "side": "buy", "symbol": "SPY", "leaves_qty": "0",
             "order_id": "b-1", "cum_qty": "10"} for i in range(2)]
    br, sess = alpaca({
        ("GET", "/v2/orders:by_client_order_id"): Resp(200, filled),
        ("GET", "/v2/account/activities/FILL"): Resp(200, acts),
        ("GET", "/v2/positions"): Resp(200, [{"symbol": "SPY", "qty": "10", "side": "long"},
                                             {"symbol": "IWM", "qty": "-3", "side": "short"}]),
        ("GET", "/v2/stocks/snapshots"): Resp(200, {"SPY": {"latestQuote": {"bp": 100.1, "ap": 100.2,
                                                                             "t": "2026-12-08T15:00:00Z"},
                                                             "latestTrade": {"p": 100.15}}}),
        ("GET", "/v2/clock"): Resp(200, {"is_open": True, "timestamp": "2026-12-08T10:00:00.1-05:00",
                                         "next_open": "2026-12-09T09:30:00-05:00",
                                         "next_close": "2026-12-08T16:00:00-05:00"}),
        ("GET", "/v2/account"): Resp(200, {"equity": "100000.5", "cash": "90000", "buying_power": "200000"}),
    })
    o = br.order("aa-20261208-1")
    assert o["status"] == "filled" and o["filled_qty"] == 10 and o["filled_avg_price"] == 100.5
    br.cancel("aa-20261208-1")  # filled: no DELETE
    assert not any(c[0] == "DELETE" for c in sess.calls)
    f = br.fills("2026-12-08T14:55:00Z")
    assert len(f) == 2 and f[0]["exec_id"].endswith("::x") and f[0]["ts"] == "2026-12-08T15:00:02.500000Z"
    assert br.positions() == {"SPY": 10.0, "IWM": -3.0}
    assert br.quotes(["SPY"])["SPY"]["bid"] == 100.1
    c = br.clock()
    assert c["is_open"] and c["next_close"].isoformat() == "2026-12-08T21:00:00+00:00"
    assert br.account()["equity"] == 100000.5
    br2, sess2 = alpaca({("GET", "/v2/orders:by_client_order_id"): Resp(200, ORDER),
                         ("DELETE", "/v2/orders/b-1"): Resp(204, None)})
    br2.cancel("aa-20261208-1")
    assert sess2.calls[-1][:2] == ("DELETE", "https://paper/v2/orders/b-1")
    br3, _ = alpaca({})
    assert br3.order("nope") is None


def test_iso_z():
    assert iso_z("2026-12-08T10:00:00-05:00") == "2026-12-08T15:00:00Z"
    assert iso_z("2026-12-08T15:00:00.123456789Z") == "2026-12-08T15:00:00.123456Z"


# --- CLI ---------------------------------------------------------------------------------------------------
def test_cli_init_status_flatten(tmp_path, monkeypatch, capsys):
    from trading_lab import cli
    monkeypatch.setenv("TRADING_LAB_DB_URL", f"sqlite:///{tmp_path / 'cli.db'}")
    cli.main(["live", "init"])
    cli.main(["live", "init"])
    out = capsys.readouterr().out
    assert "book namqqq: created" in out and "book namqqq: exists" in out
    led = Ledger(S.engine(f"sqlite:///{tmp_path / 'cli.db'}"))
    assert [b["id"] for b in led.books()] == ["namqqq", "rsiiwm", "vwapspy"]
    assert led.book("namqqq")["capital"] == 40_000 and led.book("namqqq")["symbols"] == ["QQQ"]
    cli.main(["live", "status", "--no-quotes"])
    assert "vwapspy" in capsys.readouterr().out
    cli.main(["live", "flatten", "--book", "rsiiwm"])
    assert led.pending_controls()[0]["action"] == "flatten"
