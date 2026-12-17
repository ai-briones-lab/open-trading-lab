"""Dashboard API on a seeded temporary SQLite database and a small synthetic data folder."""

from __future__ import annotations

import json

import numpy as np
import pandas as pd
import pytest
from fastapi.testclient import TestClient
from sqlalchemy import create_engine

from trading_lab.live import demo, sqlbench
from trading_lab.live import schema as S
from trading_lab.live.api import create_app
from trading_lab.live.examples import EXAMPLES

SYMS = {"QQQ": 500.0, "SPY": 600.0, "IWM": 220.0}


def _sessions(n=20):
    days = pd.bdate_range("2026-11-02", periods=n)
    return [d.date() for d in days]


def _make_data(root):
    rng = np.random.default_rng(7)
    days = _sessions()
    daily = []
    for sym, p0 in SYMS.items():
        rows = []
        price = p0
        for d in days:
            start = pd.Timestamp(f"{d} 09:30", tz="America/New_York").tz_convert("UTC")
            # 30 pre-market minutes, then the session
            ts = pd.date_range(start - pd.Timedelta(minutes=30), periods=420, freq="1min")
            ret = rng.normal(0, 0.0007, len(ts)) + 0.0003 * np.sin(np.arange(len(ts)) / 25)
            close = price * np.cumprod(1 + ret)
            open_ = np.r_[price, close[:-1]]
            high = np.maximum(open_, close) * 1.0003
            low = np.minimum(open_, close) * 0.9997
            vol = rng.integers(1000, 50000, len(ts)).astype(float)
            rows.append(pd.DataFrame({"timestamp": ts, "open": open_, "high": high, "low": low, "close": close,
                                      "volume": vol, "trade_count": (vol / 10).astype("int64"),
                                      "vwap": (high + low + close) / 3}))
            price = close[-1]
            sess = rows[-1].iloc[30:]
            daily.append({"symbol": sym, "timestamp": pd.Timestamp(str(d), tz="America/New_York").tz_convert("UTC"),
                          "open": sess["open"].iloc[0], "high": sess["high"].max(), "low": sess["low"].min(),
                          "close": sess["close"].iloc[-1], "volume": sess["volume"].sum(),
                          "trade_count": int(sess["trade_count"].sum()), "vwap": sess["vwap"].mean()})
        df = pd.concat(rows, ignore_index=True)
        df["timestamp"] = df["timestamp"].astype("datetime64[ns, UTC]")
        d = root / "bars" / "1Min" / "raw" / sym
        d.mkdir(parents=True)
        for month, g in df.groupby(df["timestamp"].dt.strftime("%Y-%m")):
            g.to_parquet(d / f"{month}.parquet", index=False)
    dd = pd.DataFrame(daily)
    dd["timestamp"] = dd["timestamp"].astype("datetime64[ns, UTC]")
    y = root / "bars" / "1Day" / "raw" / "year=2026"
    y.mkdir(parents=True)
    dd.to_parquet(y / "universe-0000.parquet", index=False)
    ref = root / "reference"
    ref.mkdir()
    pd.DataFrame({"sid": ["QQQ", "SPY", "IWM", "QQQM"], "symbol": ["QQQ", "SPY", "IWM", "QQQM"],
                  "first_date": pd.to_datetime(["2016-01-04"] * 4).date, "last_date": pd.to_datetime(["2026-12-07"] * 4).date,
                  "n_bars": [10, 10, 10, 10],
                  "names": ["Invesco QQQ Trust", "SPDR S&P 500 ETF", "iShares Russell 2000 ETF", "Invesco NASDAQ 100"],
                  "exchange": ["NASDAQ", "ARCA", "ARCA", "NASDAQ"]}).to_parquet(ref / "securities.parquet")
    ev = root / "events"
    ev.mkdir()
    pd.DataFrame({"symbol": ["QQQ", "SPY", "IWM"], "date": [days[3], days[5], days[8]],
                  "prev_close": [1.0, 1.0, 1.0], "close": [1.2, 1.3, 1.1], "ret_1d": [0.2, 0.3, 0.1],
                  "ret_5d": [0.2, 0.3, 0.1], "volume": [1e6] * 3, "dollar_volume": [3e6, 1e6, 2e6],
                  "rel_volume": [5.0, 6.0, 7.0], "aliases": [None] * 3, "sid": ["QQQ", "SPY", "IWM"]}
                 ).to_parquet(ev / "spikes.parquet")
    ca = root / "corporate_actions"
    ca.mkdir()
    pd.DataFrame({"type": ["cash_dividends"], "symbol": ["SPY"], "ex_date": [str(days[6])], "rate": [1.75],
                  "cash_rate": [np.nan], "new_rate": [np.nan], "old_rate": [np.nan]}).to_parquet(ca / "2026.parquet")
    dl = root / "derived" / "daily"
    dl.mkdir(parents=True)
    etf = dd.rename(columns={"timestamp": "date"}).copy()
    etf["date"] = etf["date"].dt.tz_convert("America/New_York").dt.tz_localize(None).dt.normalize()
    etf["sid"] = etf["symbol"]
    for c in ("open", "high", "low", "close"):
        etf["adj_" + c] = etf[c]
    etf["ret"] = etf.groupby("symbol")["close"].pct_change()
    etf.to_parquet(dl / "etf.parquet", index=False)
    etf.to_parquet(dl / "sp500.parquet", index=False)
    return root


@pytest.fixture(scope="module")
def dirs(tmp_path_factory):
    base = tmp_path_factory.mktemp("live")
    data = _make_data(base / "data")
    res = base / "results"
    (res / "intraday").mkdir(parents=True)
    (res / "COMPARISON.md").write_text("# Comparison\n\n| a | b |\n|---|---|\n| 1 | 2 |\n")
    (res / "intraday" / "SUMMARY.md").write_text("# Intraday summary\n\ntext\n")
    (res / "intraday" / "trials.md").write_text("# Trials\n")
    (res / "intraday" / "equity.png").write_bytes(b"\x89PNG\r\n\x1a\nfake")
    (base / "secret.txt").write_text("nope")
    return base, data, res


@pytest.fixture(scope="module")
def seeded(dirs):
    base, data, res = dirs
    eng = S.engine(f"sqlite:///{base / 'live.db'}")
    info = demo.seed(eng, days=3, seed=3, data_dir=data)
    app = create_app(eng, data_dir=data, results_dir=res, web_dist=base / "nodist")
    return TestClient(app, raise_server_exceptions=False), eng, info


@pytest.fixture()
def empty(dirs, tmp_path):
    _, data, res = dirs
    eng = S.engine(f"sqlite:///{tmp_path / 'empty.db'}")
    return TestClient(create_app(eng, data_dir=data, results_dir=res, web_dist=tmp_path / "nodist"),
                      raise_server_exceptions=False)


def ok(r):
    assert r.status_code == 200, r.text
    return r.json()


# ---------------------------------------------------------------- demo

def test_demo_is_consistent(seeded):
    c, eng, info = seeded
    assert len(info["days"]) == 3 and info["fills"] > 0 and info["trades"] > 0
    with eng.connect() as conn:
        from sqlalchemy import text
        for b in ("namqqq", "vwapspy", "rsiiwm"):
            cash = conn.execute(text("SELECT SUM(amount) FROM cash_ledger WHERE book_id=:b"), {"b": b}).scalar()
            snap = conn.execute(text("SELECT cash, position_value, equity FROM equity_snapshot WHERE book_id=:b "
                                     "ORDER BY ts DESC LIMIT 1"), {"b": b}).one()
            assert abs(snap.cash - cash) < 0.02
            assert abs(snap.cash + snap.position_value - snap.equity) < 0.02
            closed = conn.execute(text("SELECT SUM(pnl) FROM trade WHERE book_id=:b AND exit_ts IS NOT NULL"),
                                  {"b": b}).scalar() or 0.0
            open_fees = conn.execute(text("SELECT COALESCE(SUM(fees), 0) FROM trade WHERE book_id=:b AND exit_ts IS NULL"),
                                     {"b": b}).scalar()
            realized = conn.execute(text("SELECT realized_pnl FROM position WHERE book_id=:b"), {"b": b}).scalar()
            assert abs(closed - open_fees - realized) < 0.05
        first = conn.execute(text("SELECT kind FROM cash_ledger ORDER BY id LIMIT 1")).scalar()
        assert first == "allocation"
        assert conn.execute(text("SELECT COUNT(*) FROM order_ WHERE status='blocked'")).scalar() == 1
        assert conn.execute(text("SELECT COUNT(*) FROM alert WHERE kind='risk_block'")).scalar() == 1
        assert conn.execute(text("SELECT COUNT(*) FROM trade WHERE exit_ts IS NULL")).scalar() == 1
        assert conn.execute(text("SELECT COUNT(*) FROM position WHERE qty <> 0")).scalar() == 1


def test_demo_refuses_real_database():
    eng = create_engine("mssql+pymssql://u:p@nowhere/trading_lab")
    with pytest.raises(SystemExit):
        demo.seed(eng)


# ---------------------------------------------------------------- basics

def test_health_and_version(seeded, monkeypatch):
    c, _, _ = seeded
    h = ok(c.get("/api/health"))
    assert h["db"]["ok"] and h["db"]["dialect"] == "sqlite" and h["token_required"] is False
    monkeypatch.setenv("TRADING_LAB_API_TOKEN", "t0k")
    assert ok(c.get("/api/health"))["token_required"] is True
    s1 = ok(c.get("/api/version"))["stamp"]
    assert s1 == ok(c.get("/api/version"))["stamp"]
    ok(c.post("/api/control", json={"action": "pause", "book_id": "namqqq"}, headers={"X-Token": "t0k"}))
    assert ok(c.get("/api/version"))["stamp"] != s1


def test_unknown_api_is_json_404(seeded):
    c, _, _ = seeded
    r = c.get("/api/nothing")
    assert r.status_code == 404 and "detail" in r.json()


def test_overview_and_books(seeded):
    c, _, _ = seeded
    o = ok(c.get("/api/overview"))
    assert {b["id"] for b in o["books"]} == {"namqqq", "vwapspy", "rsiiwm"}
    assert o["totals"]["capital"] == 100000.0
    assert abs(o["totals"]["equity"] - sum(b["equity"] for b in o["books"])) < 0.05
    assert o["account"] is not None and o["totals"]["open_positions"] == 1
    assert set(o["market"]) == {"session_date", "is_open"}
    assert len(o["alerts"]) <= 20 and o["heartbeats"][0]["age_s"] is not None
    for b in o["books"]:
        assert abs(b["cash"] + b["position_value"] - b["equity"]) < 0.02
        assert 0 < len(b["spark"]) <= 120
        assert all(isinstance(p[0], int) for p in b["spark"])
        assert isinstance(b["symbols"], list)
    held = [p for b in o["books"] for p in b["positions"] if p["qty"]]
    assert held and {"last_price", "market_value", "unrealized_pnl"} <= set(held[0])
    assert len(ok(c.get("/api/books"))) == 3
    assert ok(c.get("/api/books?status=closed")) == []


def test_book_detail_and_equity(seeded):
    c, _, _ = seeded
    b = ok(c.get("/api/books/vwapspy"))
    assert isinstance(b["params"], dict) and b["strategy"]["id"] == "vwap_trend"
    st = b["stats"]
    assert st["trades"] >= 1 and st["open_trades"] == 1 and st["max_drawdown_pct"] <= 0
    assert set(st) >= {"wins", "losses", "win_rate", "avg_pnl", "avg_return_bps", "best_pnl", "worst_pnl",
                       "profit_factor", "avg_slippage_bps", "fees"}
    assert c.get("/api/books/nope").status_code == 404
    pts = ok(c.get("/api/books/namqqq/equity"))["points"]
    ts = [p["t"] for p in pts]
    assert ts == sorted(set(ts)) and len(ts) > 300
    day = ok(c.get("/api/books/ACCOUNT/equity?every=day"))["points"]
    assert len(day) == 3 and day[-1]["ts"] == pts[-1]["ts"]
    assert c.get("/api/books/namqqq/equity?every=week").status_code == 422
    some = ok(c.get(f"/api/books/namqqq/equity?start={pts[10]['ts']}&end={pts[20]['ts']}"))["points"]
    assert len(some) == 11


# ---------------------------------------------------------------- lists

def test_lists(seeded):
    c, _, info = seeded
    o = ok(c.get("/api/orders?limit=5"))
    assert len(o["rows"]) == 5 and o["total"] >= 5
    assert o["rows"][0]["created_at"] >= o["rows"][-1]["created_at"]
    bl = ok(c.get("/api/orders?status=blocked"))
    assert bl["total"] == 1 and bl["rows"][0]["reason"]
    d = ok(c.get(f"/api/orders/{bl['rows'][0]['id']}"))
    assert d["decision"] is not None and isinstance(d["decision"]["inputs"], dict) and d["fills"] == []
    assert [e["event"] for e in d["events"]] == ["blocked"]
    filled = ok(c.get("/api/orders?status=filled&limit=1"))["rows"][0]
    d = ok(c.get(f"/api/orders/{filled['id']}"))
    assert len(d["fills"]) == 1 and [e["event"] for e in d["events"]] == ["created", "submitted", "fill"]
    assert c.get("/api/orders/nope").status_code == 404
    f = ok(c.get("/api/fills?book=namqqq"))
    assert f["total"] == len(f["rows"]) and all(r["book_id"] == "namqqq" for r in f["rows"])
    assert ok(c.get(f"/api/fills?day={info['days'][-1]}"))["total"] > 0
    assert ok(c.get("/api/fills?day=2001-01-01"))["total"] == 0
    assert ok(c.get("/api/trades?open=1"))["total"] == 1
    assert ok(c.get("/api/trades?open=0"))["total"] == info["trades"] - 1
    dec = ok(c.get("/api/decisions?book=rsiiwm&limit=3"))
    assert isinstance(dec["rows"][0]["inputs"], dict)
    assert ok(c.get("/api/alerts?level=warning"))["total"] >= 1
    p = ok(c.get("/api/positions"))
    assert p["total"] == 3 and "last_price" in p["rows"][0]
    assert ok(c.get("/api/positions?open=1"))["total"] == 1
    assert ok(c.get("/api/controls"))["total"] >= 2
    assert c.get("/api/fills?limit=5000").status_code == 422
    r = c.get("/api/fills?start=notadate")
    assert r.status_code == 400 and isinstance(r.json()["detail"], str)
    assert ok(c.get("/api/fills?offset=100000"))["rows"] == []


def test_empty_database(empty):
    c = empty
    o = ok(c.get("/api/overview"))
    assert o["books"] == [] and o["account"] is None and o["alerts"] == [] and o["totals"]["equity"] == 0
    assert ok(c.get("/api/books")) == []
    assert ok(c.get("/api/books/ACCOUNT/equity"))["points"] == []
    for u in ("/api/orders", "/api/fills", "/api/trades", "/api/decisions", "/api/alerts", "/api/positions",
              "/api/controls"):
        assert ok(c.get(u)) == {"rows": [], "total": 0}
    e = ok(c.get("/api/execution"))
    assert e["summary"]["fills"] == 0 and e["fills"] == []
    assert ok(c.get("/api/version"))["stamp"]
    h = ok(c.get("/api/data-health"))
    assert {t["name"] for t in h["tables"]} >= {"order_", "fill"} and h["reconciliation"] == []
    b = ok(c.get("/api/bars?symbol=QQQ&tf=5Min&book=*"))
    assert b["bars"] and b["markers"]["fills"] == [] and b["lines"] == {}
    assert ok(c.get("/api/sql/saved")) == []
    r = ok(c.post("/api/sql", json={"sql": "SELECT COUNT(*) AS n FROM live.fill", "target": "duckdb"}))
    assert r["rows"] == [[0]]


# ---------------------------------------------------------------- market data

@pytest.mark.parametrize("tf,step", [("1Min", 60), ("5Min", 300), ("15Min", 900), ("1H", 3600)])
def test_bars_intraday(seeded, tf, step):
    c, _, _ = seeded
    b = ok(c.get(f"/api/bars?symbol=qqq&tf={tf}"))
    assert b["symbol"] == "QQQ" and b["tf"] == tf
    ts = [x["t"] for x in b["bars"]]
    assert ts == sorted(set(ts))
    days = {pd.Timestamp(t, unit="s", tz="UTC").tz_convert("America/New_York").date() for t in ts}
    assert len(days) == 2                                   # default: last 2 sessions
    mins = {pd.Timestamp(t, unit="s", tz="UTC").tz_convert("America/New_York").strftime("%H:%M") for t in ts}
    assert min(mins) == ("09:30" if tf != "1H" else "09:30") and max(mins) < "16:00"
    assert all(t % step == 0 for t in ts) if tf != "1H" else all((t - 1800) % 3600 == 0 for t in ts)
    if tf == "1Min":
        assert len(ts) == 780
        ext = ok(c.get("/api/bars?symbol=QQQ&tf=1Min&ext=1"))["bars"]
        assert len(ext) > len(ts)


def test_bars_markers_lines_and_daily(seeded):
    c, _, info = seeded
    b = ok(c.get(f"/api/bars?symbol=SPY&tf=5Min&book=vwapspy&start={info['days'][0]}&end={info['days'][-1]}"))
    ts = set(x["t"] for x in b["bars"])
    m = b["markers"]
    assert m["fills"] and m["decisions"] and m["trades"]
    assert all(x["t"] in ts for x in m["fills"] + m["decisions"])
    assert {"vwap", "price"} <= set(b["lines"])
    assert all(p["t"] in ts for p in b["lines"]["vwap"])
    no = ok(c.get("/api/bars?symbol=SPY&tf=5Min"))
    assert no["markers"]["fills"] == [] and no["lines"] == {}
    d = ok(c.get("/api/bars?symbol=SPY&tf=1D"))
    assert len(d["bars"]) == 20 and d["actions"] and d["actions"][0]["type"] == "cash_dividends"
    assert ok(c.get("/api/bars?symbol=SPY&tf=1D"))["bars"] == d["bars"]          # from the per-symbol cache
    assert len(ok(c.get("/api/bars?symbol=QQQ&tf=1D&limit=5"))["bars"]) == 5
    q = ok(c.get("/api/bars?symbol=QQQ&tf=1D"))
    assert q["spikes"] and q["spikes"][0]["t"] in {x["t"] for x in q["bars"]}
    assert ok(c.get("/api/bars?symbol=ZZZZ&tf=1Min"))["bars"] == []
    assert c.get("/api/bars?symbol=../etc&tf=1Min").status_code == 400
    assert c.get("/api/bars?symbol=SPY&tf=2Min").status_code == 422


def test_symbols_and_spikes(seeded):
    c, _, _ = seeded
    s = ok(c.get("/api/symbols?q=qq"))
    assert s[0]["symbol"] == "QQQ" and s[0]["in_books"] and s[0]["has_1min"]
    assert any(x["symbol"] == "QQQM" for x in s)
    assert ok(c.get("/api/symbols?q=russell"))[0]["symbol"] == "IWM"
    sp = ok(c.get("/api/spikes?sort=ret_1d"))
    assert sp["total"] == 3 and sp["rows"][0]["symbol"] == "SPY"
    assert ok(c.get("/api/spikes?symbol=IWM"))["total"] == 1
    assert ok(c.get("/api/spikes?min_ret=0.25"))["total"] == 1


# ---------------------------------------------------------------- research, execution, health

def test_research(seeded, dirs):
    c, _, _ = seeded
    r = ok(c.get("/api/research"))
    assert r["comparison"].startswith("# Comparison")
    kinds = {x["path"]: x["kind"] for x in r["reports"]}
    assert kinds["intraday/SUMMARY.md"] == "summary" and kinds["intraday/trials.md"] == "trials"
    assert r["images"] == [{"path": "intraday/equity.png", "dir": "intraday"}]
    f = c.get("/api/research/file?path=intraday/SUMMARY.md")
    assert f.status_code == 200 and f.headers["content-type"].startswith("text/markdown")
    assert c.get("/api/research/file?path=intraday/equity.png").headers["content-type"] == "image/png"
    for bad in ("../secret.txt", "intraday/../../secret.txt", str(dirs[0] / "secret.txt"), "%2e%2e/secret.txt"):
        assert c.get("/api/research/file", params={"path": bad}).status_code in (403, 404)
    assert c.get("/api/research/file?path=missing.md").status_code == 404


def test_execution(seeded):
    c, _, _ = seeded
    e = ok(c.get("/api/execution"))
    assert e["summary"]["fills"] == len(e["fills"]) > 0
    assert {b["book_id"] for b in e["by_book"]} == {"namqqq", "vwapspy", "rsiiwm"}
    assert all(9 <= h["hour_ny"] <= 16 for h in e["by_hour"])
    assert {s["side"] for s in e["by_side"]} == {"buy", "sell"}
    assert ok(c.get("/api/execution?book=namqqq"))["by_book"][0]["book_id"] == "namqqq"


def test_data_health(seeded):
    c, _, _ = seeded
    h = ok(c.get("/api/data-health"))
    names = {d["path"]: d for d in h["datasets"]}
    assert names["bars/1Min/raw"]["files"] > 0
    assert {(x["symbol"], x["tf"]) for x in h["last_bars"]} >= {("QQQ", "1Min"), ("SPY", "1Day")}
    assert all(x["last_ts"] for x in h["last_bars"])
    assert len(h["tables"]) == 15 and len(h["reconciliation"]) <= 20 and h["heartbeats"]
    assert h["disk"]["data_gb"] is not None


# ---------------------------------------------------------------- writes and token

def test_control_and_token(seeded, monkeypatch):
    c, _, _ = seeded
    monkeypatch.delenv("TRADING_LAB_API_TOKEN", raising=False)
    row = ok(c.post("/api/control", json={"action": "flatten", "book_id": "namqqq", "note": "test"}))
    assert row["status"] == "pending" and row["action"] == "flatten" and row["id"]
    assert ok(c.post("/api/control", json={"action": "kill", "book_id": None}))["book_id"] is None
    assert c.post("/api/control", json={"action": "kill", "book_id": "namqqq"}).status_code == 400
    assert c.post("/api/control", json={"action": "explode"}).status_code == 400
    assert c.post("/api/control", json={"action": "pause", "book_id": "nope"}).status_code == 404
    monkeypatch.setenv("TRADING_LAB_API_TOKEN", "s3cret")
    assert c.post("/api/control", json={"action": "pause"}).status_code == 401
    assert c.post("/api/control", json={"action": "pause"}, headers={"X-Token": "bad"}).status_code == 401
    assert c.post("/api/sql/saved", json={"name": "x", "sql": "SELECT 1"}).status_code == 401
    assert c.delete("/api/sql/saved/1").status_code == 401
    ok(c.post("/api/control", json={"action": "resume"}, headers={"X-Token": "s3cret"}))
    # reads and the SQL console need no token
    ok(c.get("/api/overview"))
    ok(c.post("/api/sql", json={"sql": "SELECT 1", "target": "duckdb"}))


def test_saved_queries(seeded, monkeypatch):
    c, _, _ = seeded
    monkeypatch.setenv("TRADING_LAB_API_TOKEN", "k")
    h = {"X-Token": "k"}
    n0 = len(ok(c.get("/api/sql/saved")))
    row = ok(c.post("/api/sql/saved", json={"name": "mine", "sql": "SELECT 2", "note": "n"}, headers=h))
    assert row["id"] and row["created_at"]
    up = ok(c.put(f"/api/sql/saved/{row['id']}", json={"sql": "SELECT 3"}, headers=h))
    assert up["sql"] == "SELECT 3" and up["name"] == "mine"
    assert len(ok(c.get("/api/sql/saved"))) == n0 + 1
    ok(c.delete(f"/api/sql/saved/{row['id']}", headers=h))
    assert c.delete(f"/api/sql/saved/{row['id']}", headers=h).status_code == 404
    assert c.put("/api/sql/saved/99999", json={"sql": "x"}, headers=h).status_code == 404
    assert c.post("/api/sql/saved", json={"name": " ", "sql": "x"}, headers=h).status_code == 400


# ---------------------------------------------------------------- SQL workbench

def test_sql_targets_and_schema(seeded):
    c, _, _ = seeded
    t = ok(c.get("/api/sql/targets"))
    assert [x["id"] for x in t] == ["duckdb", "mssql"] and t[1]["dialect"] == "sqlite" and t[1]["available"]
    s = ok(c.get("/api/sql/schema?target=duckdb"))
    names = {(x["schema"], x["name"]) for x in s["tables"]}
    assert {("main", "bars_1min"), ("main", "bars_1day"), ("main", "securities"), ("main", "spikes"),
            ("main", "corporate_actions"), ("main", "daily_etf"), ("main", "daily_sp500"),
            ("main", "live_bars_1min"), ("live", "fill"), ("live", "order_")} <= names
    assert len([n for n in names if n[0] == "live"]) == 15
    fill = next(x for x in s["tables"] if x["name"] == "fill" and x["schema"] == "live")
    assert fill["rows"] > 0 and {"name": "price", "type": "DOUBLE"} in fill["columns"]
    m = ok(c.get("/api/sql/schema?target=mssql"))
    assert m["target"] == "sqlite" and len(m["tables"]) == 15
    assert c.get("/api/sql/schema?target=oracle").status_code == 400


def test_sql_examples_all_run(seeded):
    c, _, _ = seeded
    ex = ok(c.get("/api/sql/examples"))
    assert 15 <= len(ex) <= 20 and len({e["id"] for e in ex}) == len(ex)
    assert [e["level"] for e in ex if e["target"] == "duckdb"] == sorted(e["level"] for e in ex
                                                                           if e["target"] == "duckdb")
    assert 4 <= sum(e["target"] == "mssql" for e in ex) <= 5
    for e in EXAMPLES:
        if e["target"] == "duckdb":
            r = c.post("/api/sql", json={"sql": e["sql"], "target": "duckdb"})
            assert r.status_code == 200, (e["id"], r.text)
            assert r.json()["columns"], e["id"]
        else:
            sqlbench.check_sql(e["sql"], "mssql")     # T-SQL: runs on SQL Server only (checked there)
    asof = next(e for e in EXAMPLES if e["id"] == "asof-fills")
    r = ok(c.post("/api/sql", json={"sql": asof["sql"], "target": "duckdb"}))
    assert r["row_count"] > 0 and all(row[7] is not None for row in r["rows"])


def test_sql_results_and_types(seeded):
    c, _, _ = seeded
    r = ok(c.post("/api/sql", json={"sql": "SELECT 1 AS a, 'x' AS b, CAST('nan' AS DOUBLE) AS n, "
                                           "TIMESTAMPTZ '2026-12-08 14:31:00+00' AS t, 1.5::DECIMAL(5,2) AS d, "
                                           "DATE '2026-12-08' AS day;", "target": "duckdb"}))
    assert r["rows"] == [[1, "x", None, "2026-12-08T14:31:00Z", 1.5, "2026-12-08"]]
    assert [x["name"] for x in r["columns"]] == ["a", "b", "n", "t", "d", "day"]
    assert r["target"] == "duckdb" and r["elapsed_ms"] >= 0 and r["truncated"] is False
    big = ok(c.post("/api/sql", json={"sql": "SELECT range AS i FROM range(10000)", "target": "duckdb"}))
    assert big["row_count"] == 5000 and big["truncated"] is True
    small = ok(c.post("/api/sql", json={"sql": "SELECT range AS i FROM range(100)", "target": "duckdb", "limit": 10}))
    assert small["row_count"] == 10 and small["truncated"]
    lv = ok(c.post("/api/sql", json={"sql": "SELECT id, inputs FROM decision ORDER BY id LIMIT 2",
                                     "target": "mssql"}))
    assert lv["target"] == "sqlite" and lv["row_count"] == 2
    big = ok(c.post("/api/sql", json={"sql": "WITH RECURSIVE r(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM r "
                                             "WHERE i < 6000) SELECT i FROM r", "target": "mssql"}))
    assert big["row_count"] == 5000 and big["truncated"]
    r = c.post("/api/sql", json={"sql": "SELECT * FROM no_such_table", "target": "duckdb"})
    assert r.status_code == 400 and "no_such_table" in r.json()["detail"]
    r = c.post("/api/sql", json={"sql": "SELECT * FROM no_such_table", "target": "mssql"})
    assert r.status_code == 400 and "no_such_table" in r.json()["detail"]


@pytest.mark.parametrize("sql", [
    "DELETE FROM live.fill", "DROP TABLE live.fill", "INSERT INTO live.alert VALUES (1)", "UPDATE live.book SET x=1",
    "CREATE TABLE t AS SELECT 1", "ATTACH 'x.db' AS x", "COPY (SELECT 1) TO 'x.csv'", "INSTALL httpfs",
    "LOAD httpfs", "PRAGMA version", "SET threads=8", "EXPORT DATABASE 'x'", "CALL pragma_version()",
    "SELECT 1; SELECT 2", "SELECT 1; DROP TABLE live.fill", "WITH a AS (SELECT 1) DELETE FROM live.fill",
    "SELECT * INTO newtab FROM live.fill", "", "   ;  ", "/* unclosed", "SELECT 'unclosed",
    "SELECT * FROM query('DROP TABLE x')", "ALTER TABLE live.fill ADD c INT", "VACUUM", "DETACH x",
])
def test_sql_guard_rejects(seeded, sql):
    c, _, _ = seeded
    r = c.post("/api/sql", json={"sql": sql, "target": "duckdb"})
    assert r.status_code == 400, (sql, r.text)
    assert isinstance(r.json()["detail"], str)


@pytest.mark.parametrize("sql", ["EXEC sp_who", "SELECT 1; SELECT 2", "UPDATE book SET status='x'",
                                 "DESCRIBE fill", "SHOW TABLES", "DECLARE @x INT", "WAITFOR DELAY '00:00:01'"])
def test_sql_guard_rejects_live(seeded, sql):
    c, _, _ = seeded
    assert c.post("/api/sql", json={"sql": sql, "target": "mssql"}).status_code == 400


def test_sql_guard_allows_keywords_in_strings_and_comments(seeded):
    c, _, _ = seeded
    r = ok(c.post("/api/sql", json={"sql": "-- delete everything\nSELECT 'DROP TABLE; DELETE' AS s, "
                                           "\"update\" FROM (SELECT 1 AS \"update\") /* insert */;",
                                    "target": "duckdb"}))
    assert r["rows"] == [["DROP TABLE; DELETE", 1]]
    ok(c.post("/api/sql", json={"sql": "DESCRIBE live.fill", "target": "duckdb"}))
    ok(c.post("/api/sql", json={"sql": "EXPLAIN SELECT * FROM live.fill", "target": "duckdb"}))
    ok(c.post("/api/sql", json={"sql": "FROM live.book SELECT id", "target": "duckdb"}))


def test_duckdb_lockdown(seeded, dirs):
    c, _, _ = seeded
    r = c.post("/api/sql", json={"sql": f"SELECT * FROM read_csv('{dirs[0] / 'secret.txt'}')", "target": "duckdb"})
    assert r.status_code == 400
    r = c.post("/api/sql", json={"sql": "SELECT * FROM read_text('/etc/hostname')", "target": "duckdb"})
    assert r.status_code == 400
    # files under the data folder stay readable
    p = dirs[1] / "events" / "spikes.parquet"
    assert ok(c.post("/api/sql", json={"sql": f"SELECT COUNT(*) FROM read_parquet('{p}')",
                                       "target": "duckdb"}))["rows"] == [[3]]
    s = ok(c.post("/api/sql", json={"sql": "SELECT current_setting('enable_external_access') AS e, "
                                           "current_setting('lock_configuration') AS l, "
                                           "current_setting('memory_limit') AS m, current_setting('threads') AS t",
                                    "target": "duckdb"}))["rows"][0]
    assert s[0] is False and s[1] is True and s[3] == 4


def test_sql_timeouts(seeded, monkeypatch):
    c, _, _ = seeded
    monkeypatch.setattr(sqlbench, "TIMEOUT_S", 0.5)
    r = c.post("/api/sql", json={"sql": "SELECT SUM(a.range * b.range) FROM range(100000) a, range(1000000) b",
                                 "target": "duckdb"})
    assert r.status_code == 400 and "stopped" in r.json()["detail"]
    r = c.post("/api/sql", json={"sql": "WITH RECURSIVE r(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM r) "
                                        "SELECT MAX(i) FROM r", "target": "mssql"})
    assert r.status_code == 400 and "stopped" in r.json()["detail"]
    # the connections still work afterwards
    ok(c.post("/api/sql", json={"sql": "SELECT 1", "target": "duckdb"}))
    ok(c.post("/api/sql", json={"sql": "SELECT 1", "target": "mssql"}))


def test_sql_live_is_read_only(seeded):
    c, eng, _ = seeded
    from sqlalchemy import text
    with eng.connect() as conn:
        n = conn.execute(text("SELECT COUNT(*) FROM fill")).scalar()
    # the guard stops it first; query_only would stop it next
    assert c.post("/api/sql", json={"sql": "DELETE FROM fill", "target": "mssql"}).status_code == 400
    with eng.connect() as conn:
        assert conn.execute(text("SELECT COUNT(*) FROM fill")).scalar() == n
    # writes through the API engine still work after a console query (query_only was reset)
    assert c.post("/api/control", json={"action": "pause"},
                  headers={"X-Token": "x"}).status_code in (200, 401)


def test_mirror_follows_live_tables(seeded, monkeypatch):
    c, _, _ = seeded
    monkeypatch.delenv("TRADING_LAB_API_TOKEN", raising=False)
    monkeypatch.setattr(sqlbench, "MIRROR_MAX_AGE", 0.0)
    q = {"sql": "SELECT COUNT(*) FROM live.control", "target": "duckdb"}
    n0 = ok(c.post("/api/sql", json=q))["rows"][0][0]
    ok(c.post("/api/control", json={"action": "pause"}))
    assert ok(c.post("/api/sql", json=q))["rows"][0][0] == n0 + 1
    d = ok(c.post("/api/sql", json={"sql": "SELECT inputs FROM live.decision LIMIT 1", "target": "duckdb"}))
    assert json.loads(d["rows"][0][0])


# ---------------------------------------------------------------- the app

def test_spa_serving(seeded, dirs, tmp_path):
    _, eng, _ = seeded
    c = TestClient(create_app(eng, data_dir=dirs[1], results_dir=dirs[2], web_dist=tmp_path / "none"))
    r = c.get("/")
    assert r.status_code == 200 and "not built" in r.text
    dist = tmp_path / "dist"
    (dist / "assets").mkdir(parents=True)
    (dist / "index.html").write_text("<html>app</html>")
    (dist / "assets" / "a.js").write_text("console.log(1)")
    c = TestClient(create_app(eng, data_dir=dirs[1], results_dir=dirs[2], web_dist=dist))
    assert c.get("/").text == "<html>app</html>"
    assert c.get("/book/namqqq").text == "<html>app</html>"
    assert c.get("/assets/a.js").text == "console.log(1)"
    assert c.get("/assets/missing.js").status_code == 404
    assert c.get("/../../etc/passwd").text in ("<html>app</html>",) or c.get("/../../etc/passwd").status_code == 404
    assert c.get("/api/health").json()["db"]["ok"]


@pytest.mark.parametrize("tf", ["1Min", "5Min", "15Min", "1H", "1D"])
def test_bar_times_are_unix_seconds_in_range(seeded, tf):
    c, _, info = seeded
    start, end = info["days"][0], info["days"][-1]
    b = ok(c.get(f"/api/bars?symbol=SPY&tf={tf}&start={start}&end={end}&book=*"))
    lo = pd.Timestamp(start, tz="America/New_York").timestamp()
    hi = (pd.Timestamp(end, tz="America/New_York") + pd.Timedelta(days=1)).timestamp()
    assert b["bars"]
    for x in b["bars"]:
        assert lo <= x["t"] < hi, (tf, x["t"])
    for m in b["markers"]["fills"] + b["markers"]["decisions"]:
        assert lo <= m["t"] < hi


def test_bars_lines_from_the_traders_input_files(seeded, dirs):
    """Per-evaluation inputs (data/live/inputs/<book>/<day>.jsonl) become chart lines; bad lines are skipped."""
    import json as _json
    from datetime import datetime, timezone
    from zoneinfo import ZoneInfo
    c, _, _ = seeded
    _, data, _ = dirs
    bars = c.get("/api/bars", params={"symbol": "QQQ", "tf": "1Min"}).json()["bars"]
    t0, t1 = bars[-3]["t"], bars[-2]["t"]
    iso = lambda t: datetime.fromtimestamp(t, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    day = datetime.fromtimestamp(t0, timezone.utc).astimezone(ZoneInfo("America/New_York")).date().isoformat()
    folder = data / "live" / "inputs" / "namqqq"
    folder.mkdir(parents=True, exist_ok=True)
    rows = [{"ts": iso(t0 + 65), "bar_ts": iso(t0), "symbol": "QQQ", "exposure": 1.0, "reason": "r", "zz_ub": 501.5,
             "check": "10:00"},
            {"ts": iso(t1 + 65), "bar_ts": iso(t1), "symbol": "QQQ", "exposure": 0.0, "reason": "r", "zz_ub": 502.5},
            {"ts": iso(t1 + 65), "bar_ts": iso(t1), "symbol": "SPY", "exposure": 0.0, "zz_ub": 9.0}]
    (folder / f"{day}.jsonl").write_text("\n".join(_json.dumps(r) for r in rows) + '\n{"ts": "2026-')
    try:
        d = c.get("/api/bars", params={"symbol": "QQQ", "tf": "1Min", "book": "namqqq"}).json()
        assert d["lines"]["zz_ub"] == [{"t": t0, "v": 501.5}, {"t": t1, "v": 502.5}]
        assert "exposure" not in d["lines"] and "check" not in d["lines"]
        assert "zz_ub" in c.get("/api/bars", params={"symbol": "QQQ", "tf": "1Min", "book": "*"}).json()["lines"]
        assert "zz_ub" not in c.get("/api/bars", params={"symbol": "QQQ", "tf": "1Min", "book": "../namqqq"}).json()["lines"]
    finally:
        (folder / f"{day}.jsonl").unlink()
