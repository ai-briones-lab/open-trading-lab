"""Strategy explanations: indicator series equal the rule functions, target equals the live rule (parity)."""

from __future__ import annotations

import json
from datetime import date
from pathlib import Path

import numpy as np
import pandas as pd
import pytest
from fastapi.testclient import TestClient

from trading_lab.backtest import intraday as ib
from trading_lab.live import explain as EX
from trading_lab.live import feed
from trading_lab.live import schema as S
from trading_lab.live.api import create_app
from trading_lab.live.strategies import REGISTRY, closed_bar
from trading_lab.strategies import noise_area_momentum as nam
from trading_lab.strategies import rsi_scalp as rsi

NY = "America/New_York"
SYMS = {"QQQ": 500.0, "SPY": 600.0, "IWM": 220.0}
DAYS = [d.date() for d in pd.bdate_range("2026-10-01", periods=24)]
LIVE_DAY = DAYS[-1]
LIVE_BARS = 100                      # the live file of the last day ends at 11:10 New York
BOOKS = [("namqqq", "noise_area_momentum", "QQQ", {"variant": "vwap", "leverage": 1.0}),
         ("vwapspy", "vwap_trend", "SPY", {"variant": "1min"}),
         ("rsiiwm", "rsi_scalp", "IWM", {"variant": "5min"}),
         ("oddbk", "mystery", "SPY", {})]


def _bars(rng, d, price, n=390):
    start = pd.Timestamp(f"{d} 09:30", tz=NY).tz_convert("UTC")
    ts = pd.date_range(start - pd.Timedelta(minutes=20), periods=n + 20, freq="1min")
    ret = rng.normal(0, 0.0008, len(ts)) + 0.0004 * np.sin(np.arange(len(ts)) / 20)
    close = price * np.cumprod(1 + ret)
    open_ = np.r_[price, close[:-1]]
    high, low = np.maximum(open_, close) * 1.0003, np.minimum(open_, close) * 0.9997
    vol = rng.integers(1000, 50000, len(ts)).astype(float)
    df = pd.DataFrame({"timestamp": ts.astype("datetime64[ns, UTC]"), "open": open_, "high": high, "low": low,
                       "close": close, "volume": vol, "trade_count": (vol / 10).astype("int64"),
                       "vwap": (high + low + close) / 3})
    gaps = [k for k in (45, 46, 200) if k < len(df) - 1]   # a few minutes without trades
    return df.drop(index=gaps).reset_index(drop=True), close[-1]


@pytest.fixture(scope="module")
def env(tmp_path_factory):
    root = tmp_path_factory.mktemp("explain")
    rng = np.random.default_rng(11)
    for sym, p0 in SYMS.items():
        rows, price = [], p0
        for d in DAYS[:-1]:
            df, price = _bars(rng, d, price)
            rows.append(df)
        raw = pd.concat(rows, ignore_index=True)
        folder = root / "bars" / "1Min" / "raw" / sym
        folder.mkdir(parents=True)
        for month, g in raw.groupby(raw["timestamp"].dt.strftime("%Y-%m")):
            g.to_parquet(folder / f"{month}.parquet", index=False)
        live, _ = _bars(rng, LIVE_DAY, price, LIVE_BARS)
        feed.write_day(root / "live" / "bars" / "1Min" / sym / f"{LIVE_DAY}.parquet",
                       live.set_index("timestamp"), {"symbol": sym})
    eng = S.engine(f"sqlite:///{root / 'live.db'}")
    S.create_all(eng)
    T = S.metadata.tables
    with eng.begin() as c:
        for _, sid, _, _ in BOOKS:
            c.execute(T["strategy"].insert().values(id=sid, title=sid, description=f"{sid} rule",
                                                    module=f"trading_lab.strategies.{sid}", research_ref=f"x/{sid}"))
        for bid, sid, sym, params in BOOKS:
            c.execute(T["book"].insert().values(id=bid, strategy_id=sid, title=bid, symbols=json.dumps([sym]),
                                                params=json.dumps(params), mode="paper", status="active",
                                                capital=30000.0, created_at="2026-09-01T00:00:00Z"))
        a = pd.Timestamp(f"{LIVE_DAY} 09:45", tz=NY).tz_convert("UTC")
        c.execute(T["decision"].insert().values(book_id="vwapspy", ts=(a + pd.Timedelta(seconds=65)).strftime(EX.ISO),
                                                bar_ts=a.strftime(EX.ISO), symbol="SPY", target_exposure=1.0,
                                                target_qty=40, price=600.0, reason="close above VWAP -> long",
                                                inputs=json.dumps({"price": 600.0, "vwap": 599.5, "dist_bp": 8.3})))
        c.execute(T["order_"].insert().values(id="vwapspy-1", book_id="vwapspy", symbol="SPY", side="buy", qty=40,
                                              type="market", tif="day", status="filled",
                                              created_at=a.strftime(EX.ISO)))
        c.execute(T["fill"].insert().values(order_id="vwapspy-1", book_id="vwapspy",
                                            ts=(a + pd.Timedelta(seconds=70)).strftime("%Y-%m-%dT%H:%M:%S.123456Z"),
                                            symbol="SPY", side="buy", qty=40, price=600.0))
        c.execute(T["equity_snapshot"].insert().values(book_id="vwapspy", ts=a.strftime(EX.ISO), cash=30000.0,
                                                       position_value=0.0, equity=30000.0))
    inp = root / "live" / "inputs" / "vwapspy"
    inp.mkdir(parents=True)
    (inp / f"{LIVE_DAY}.jsonl").write_text(
        json.dumps({"ts": "x", "bar_ts": a.strftime(EX.ISO), "symbol": "SPY", "exposure": 1.0, "reason": "r",
                    "price": 600.0, "vwap": 599.5}) + "\n{half a line")
    return root, eng


def _built(root, sym, lookback, today=LIVE_DAY, day=LIVE_DAY):
    return EX.build_session(Path(root), sym, day, lookback, today)


def _truncated(root, sym, i, lookback):
    """The session the live trader holds a few seconds after bar ``i`` of the live day closed."""
    df = EX.load_frame(Path(root), sym, LIVE_DAY, lookback)
    ny = df.set_index(pd.DatetimeIndex(df["timestamp"]).tz_convert(NY))
    cut = pd.Timestamp(f"{LIVE_DAY} 09:30", tz=NY) + pd.Timedelta(minutes=i + 1)
    ny = ny[ny.index < cut]
    div, split = EX.actions(Path(root), sym)
    return ib.session_from_bars(ny[["open", "high", "low", "close", "volume", "vwap"]], sym, frozenset(), div, split)


def _now(i):
    return (pd.Timestamp(f"{LIVE_DAY} 09:30", tz=NY) + pd.Timedelta(minutes=i + 1, seconds=4)).tz_convert("UTC")


# ---------------------------------------------------------------- shapes and API

def test_api_shapes(env):
    root, eng = env
    client = TestClient(create_app(eng, data_dir=root, results_dir=root, web_dist=root / "nodist"))
    for bid, sid, sym, _ in BOOKS[:3]:
        r = client.get(f"/api/books/{bid}/explain").json()
        assert r["day"] == str(LIVE_DAY) and r["symbol"] == sym and r["strategy_id"] == sid
        assert r["days"]["prev"] == str(DAYS[-2]) and r["days"]["next"] is None
        g = r["guide"]
        assert g["title"] and g["summary"] and len(g["rule"]) >= 4 and g["source"]["research"] == f"results/x/{sid}"
        assert all({"key", "label", "pane", "meaning", "formula"} <= set(x) for x in g["indicators"])
        for k, pts in r["series"].items():
            ts = [p["t"] for p in pts]
            assert ts == sorted(set(ts)), k
        assert len(r["target"]) == len(r["actual"]) == LIVE_BARS
        assert r["now"]["sentence"]
    r = client.get(f"/api/books/vwapspy/explain?day={DAYS[-2]}").json()
    assert r["day"] == str(DAYS[-2]) and len(r["series"]["vwap"]) == 390 and r["days"]["next"] == str(LIVE_DAY)
    assert r["target"][-1]["v"] == 0.0 and "Session over" in r["now"]["sentence"]


def test_decisions_evaluations_actual(env):
    root, eng = env
    r = EX.explain(eng, root, "vwapspy", today=LIVE_DAY)
    assert len(r["decisions"]) == 1 and r["decisions"][0]["inputs"]["dist_bp"] == 8.3
    assert r["decisions"][0]["t"] == int(pd.Timestamp(f"{LIVE_DAY} 09:45", tz=NY).timestamp())
    assert len(r["evaluations"]) == 1 and r["evaluations"][0]["inputs"] == {"price": 600.0, "vwap": 599.5}
    act = {p["t"]: p["v"] for p in r["actual"]}
    t_fill = int(pd.Timestamp(f"{LIVE_DAY} 09:46", tz=NY).timestamp())
    assert act[t_fill - 60] == 0.0
    px = {p["t"]: p["v"] for p in r["series"]["price"]}
    assert act[t_fill] == pytest.approx(40 * px[t_fill] / 30000.0, abs=1e-4)
    assert r["now"]["position_qty"] == 40
    assert not r["now"]["complete"] and any("Next decision" in x for x in r["now"]["triggers"])


def test_unknown_strategy_and_missing(env):
    root, eng = env
    r = EX.explain(eng, root, "oddbk")
    assert r["guide"] is None and r["target"] == [] and r["now"] is None
    assert EX.explain(eng, root, "nobook") is None
    client = TestClient(create_app(eng, data_dir=root, results_dir=root, web_dist=root / "nodist"))
    assert client.get("/api/books/nobook/explain").status_code == 404
    assert client.get("/api/books/vwapspy/explain?day=bad").status_code == 400
    r = client.get("/api/books/vwapspy/explain?day=2020-01-02").json()      # no bars that day
    assert r["series"] == {} and r["target"] == [] and r["guide"]["title"]


def test_empty_db_and_no_bars(tmp_path):
    eng = S.engine(f"sqlite:///{tmp_path / 'e.db'}")
    S.create_all(eng)
    T = S.metadata.tables
    with eng.begin() as c:
        c.execute(T["strategy"].insert().values(id="vwap_trend", title="v"))
        c.execute(T["book"].insert().values(id="b1", strategy_id="vwap_trend", title="b", symbols='["SPY"]',
                                            params="{}", mode="paper", status="active", capital=1.0,
                                            created_at="2026-01-01T00:00:00Z"))
    r = EX.explain(eng, tmp_path, "b1")
    assert r["day"] is None and r["series"] == {} and r["guide"]["title"]


# ---------------------------------------------------------------- values = the rule functions

def test_series_equal_rule_functions(env):
    root, eng = env
    s, d, last, _ = _built(root, "SPY", 0)
    r = EX.explain(eng, root, "vwapspy", today=LIVE_DAY)
    vw = {p["t"]: p["v"] for p in r["series"]["vwap"]}
    for i in (0, 17, 46, last):
        assert vw[EX._unix(s.dates[d], i)] == pytest.approx(s.session_vwap()[d, i], abs=1e-4)

    s, d, last, _ = _built(root, "IWM", EX.LIVE_LOOKBACK)
    R = rsi.rsi_minutes(s, 5)
    r = EX.explain(eng, root, "rsiiwm", today=LIVE_DAY)
    rs = {p["t"]: p["v"] for p in r["series"]["rsi"]}
    assert len(rs) == (last + 1) // 5 and r["levels"]["rsi"] == [30.0, 50.0, 70.0]
    for i in (4, 29, 74, 99):
        assert rs[EX._unix(s.dates[d], i)] == pytest.approx(R[d, i], abs=1e-3)

    s, d, last, _ = _built(root, "QQQ", EX.LIVE_LOOKBACK)
    idx, p, ub, lb = nam.bands(s)
    r = EX.explain(eng, root, "namqqq", today=LIVE_DAY)
    u = {p_["t"]: p_["v"] for p_ in r["series"]["ub"]}
    seen = [j for j, k in enumerate(idx) if k <= last]
    assert len(u) == len(seen) == 3                  # checks 10:00, 10:30, 11:00
    for j in seen:
        assert u[EX._unix(s.dates[d], idx[j])] == pytest.approx(ub[d, j], abs=1e-4)
    assert np.isfinite(ub[d, 0])


# ---------------------------------------------------------------- parity with the live rules

@pytest.mark.parametrize("bid", ["vwapspy", "namqqq", "rsiiwm"])
def test_target_parity_with_live_rule(env, bid):
    root, eng = env
    _, sid, sym, params = next(b for b in BOOKS if b[0] == bid)
    lookback = 0 if sid == "vwap_trend" else EX.LIVE_LOOKBACK
    s, d, last, complete = _built(root, sym, lookback)
    comp = EX.compute(sid, params, s, d, last, complete)
    raw = comp["extra"]["raw_target"]
    held = {p["t"]: p["v"] for p in comp["target"]}
    strat = REGISTRY[sid]([sym], params)
    minutes = range(0, last + 1) if sid != "vwap_trend" else range(0, last + 1, 7)
    checked = 0
    for i in minutes:
        assert closed_bar(_now(i))[1] == i
        before = held.get(EX._unix(s.dates[d], i - 1), 0.0) if i > 0 else 0.0
        out = strat.on_minute(_now(i), {sym: _truncated(root, sym, i, lookback)}, {sym: before})
        if sid == "noise_area_momentum" and i not in nam.check_bars():
            out = []        # the first call restates the last check: not a decision of this minute
            strat._seen[sym] = s.dates[d]
        if out:
            assert raw.get(i) == pytest.approx(out[0].exposure), (bid, i)
            checked += 1
        else:
            assert i not in raw or sid == "noise_area_momentum" and i not in nam.check_bars(), (bid, i)
    assert checked >= {"noise_area_momentum": 3, "vwap_trend": 5, "rsi_scalp": 1}[sid]
