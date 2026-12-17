"""Known-answer tests of the backtester on small synthetic panels."""

import numpy as np
import pandas as pd
import pytest

from trading_lab import backtest as bt

DATES = pd.bdate_range("2021-01-04", periods=300)


def make_panel(close: dict, open_: dict | None = None, dates=DATES, delist: dict | None = None) -> pd.DataFrame:
    rows = []
    for sid, c in close.items():
        c = pd.Series(np.asarray(c, float), index=dates)
        o = pd.Series(np.asarray(open_[sid], float), index=dates) if open_ and sid in open_ else c.shift(1).fillna(c)
        d = pd.DataFrame({"date": dates, "sid": sid, "symbol": sid, "adj_open": o.values, "adj_close": c.values})
        d = d[d["adj_close"].notna()].copy()
        for k in ("open", "high", "low", "close"):
            d[k] = d["adj_close"] if k != "open" else d["adj_open"]
        d["adj_high"], d["adj_low"] = d["adj_close"], d["adj_close"]
        d["volume"] = 1e6
        d["ret"] = d["adj_close"].pct_change()
        d["dollar_volume"] = d["close"] * d["volume"]
        d["in_index"] = True
        d["delist_ret"] = np.nan
        if delist and sid in delist:
            d.loc[d.index[-1], "delist_ret"] = delist[sid]
        rows.append(d)
    return pd.concat(rows).sort_values(["sid", "date"]).reset_index(drop=True)


def walk(seed, n=len(DATES), vol=0.02):
    r = np.random.default_rng(seed).normal(0.0003, vol, n)
    return 100 * np.cumprod(1 + r)


RUN = dict(cost_bps=0, borrow_bps=0, interest=False, benchmark=None)


def test_buy_and_hold_equals_total_return():
    c = walk(1)
    o = c * (1 + np.random.default_rng(2).normal(0, 0.005, len(c)))
    p = make_panel({"A": c}, {"A": o})
    w = pd.DataFrame({"A": [1.0]}, index=[DATES[0]])
    assert bt.run(w, p, execution="close", **RUN).equity.iloc[-1] == pytest.approx(c[-1] / c[0], rel=1e-12)
    assert bt.run(w, p, execution="next_open", **RUN).equity.iloc[-1] == pytest.approx(c[-1] / o[1], rel=1e-12)
    assert bt.run(w, p, execution="next_close", **RUN).equity.iloc[-1] == pytest.approx(c[-1] / c[1], rel=1e-12)
    # 5 bps to buy, paid from cash: equity = growth - cost
    res = bt.run(w, p, execution="next_open", cost_bps=5, borrow_bps=0, interest=False, benchmark=None)
    assert res.equity.iloc[-1] == pytest.approx(c[-1] / o[1] - 5e-4, rel=1e-12)
    assert res.optimistic is False and bt.run(w, p, execution="close", **RUN).optimistic is True


def test_constant_mix_daily_rebalance():
    a, b = walk(3), walk(4)
    p = make_panel({"A": a, "B": b})
    w = pd.DataFrame(0.5, index=DATES, columns=["A", "B"])
    res = bt.run(w, p, execution="close", **RUN)
    ra, rb = a[1:] / a[:-1] - 1, b[1:] / b[:-1] - 1
    expect = np.prod(1 + 0.5 * ra + 0.5 * rb)
    assert res.equity.iloc[-1] == pytest.approx(expect, rel=1e-12)
    assert np.allclose(res.positions.iloc[0].to_numpy(), 0.5)


def test_costs_equal_turnover_times_rate():
    a, b = walk(5), walk(6)
    p = make_panel({"A": a, "B": b})
    rng = np.random.default_rng(7)
    w = pd.DataFrame(rng.uniform(0, 0.5, (len(DATES), 2)), index=DATES, columns=["A", "B"])
    res = bt.run(w, p, execution="close", cost_bps=10, borrow_bps=0, interest=False, benchmark=None)
    tc = res.costs["trading"]
    pre_trade_value = res.equity + tc  # with close execution the trade is the day's last event
    assert np.allclose(tc, 10e-4 * res.turnover * pre_trade_value, rtol=1e-12, atol=0)
    assert res.turnover.iloc[0] == pytest.approx(w.iloc[0].sum())


def test_look_ahead_signal_earns_nothing():
    rng = np.random.default_rng(8)
    n = 2000
    dates = pd.bdate_range("2010-01-04", periods=n)
    c = 100 * np.cumprod(1 + rng.normal(0, 0.01, n))
    p = make_panel({"A": c}, dates=dates)  # open = previous close: all of the move is intraday
    ret = pd.Series(c, index=dates).pct_change()
    honest = np.sign(ret).fillna(0).to_frame("A")            # known at the close of t
    cheat = np.sign(ret.shift(-1)).fillna(0).to_frame("A")   # uses t+1: the bug to avoid
    r_honest = bt.run(honest, p, **RUN).returns
    r_close = bt.run(honest, p, execution="close", **RUN).returns
    r_cheat = bt.run(cheat, p, execution="close", **RUN).returns
    t = lambda r: r.mean() / r.std() * np.sqrt(len(r))
    assert abs(t(r_honest)) < 3 and abs(t(r_close)) < 3
    assert t(r_cheat) > 30


def test_future_prices_cannot_change_the_past():
    a, b = walk(9), walk(10)
    p = make_panel({"A": a, "B": b})
    rng = np.random.default_rng(11)
    w = pd.DataFrame(rng.uniform(-1, 1, (len(DATES), 2)), index=DATES, columns=["A", "B"])
    k = 150
    q = p.copy()
    later = q["date"] > DATES[k]
    q.loc[later, ["adj_open", "adj_close"]] *= rng.uniform(0.5, 1.5, (later.sum(), 1))
    for ex in bt.EXECUTIONS:
        e1 = bt.run(w, p, execution=ex, cost_bps=5, borrow_bps=50, benchmark=None).equity
        e2 = bt.run(w, q, execution=ex, cost_bps=5, borrow_bps=50, benchmark=None).equity
        assert np.array_equal(e1.iloc[: k + 1].to_numpy(), e2.iloc[: k + 1].to_numpy()), ex
        assert not np.allclose(e1.iloc[-1], e2.iloc[-1])


def test_short_loses_when_price_rises_and_pays_borrow():
    c = np.linspace(100, 110, len(DATES))
    p = make_panel({"A": c})
    w = pd.DataFrame({"A": [-1.0]}, index=[DATES[0]])
    no_fee = bt.run(w, p, execution="close", **RUN)
    assert no_fee.equity.iloc[-1] == pytest.approx(1 - 0.10, rel=1e-12)
    res = bt.run(w, p, execution="close", cost_bps=0, borrow_bps=50, interest=False, benchmark=None)
    gaps = np.r_[0, np.diff(DATES.values).astype("timedelta64[D]").astype(float)]
    borrow = (np.r_[0, c[:-1] / c[0]] * gaps * 50e-4 / 365).sum()  # short value at the previous close
    assert res.costs["borrow"].sum() == pytest.approx(borrow, rel=1e-12)
    assert res.equity.iloc[-1] == pytest.approx(0.90 - borrow, rel=1e-12)


def test_delisting():
    a = walk(12)
    dead = a.copy()
    dead[200:] = np.nan
    for dr, left in ((-1.0, 0.5), (0.0, 0.5 + 0.5 * dead[199] / dead[0])):
        p = make_panel({"A": dead, "B": walk(23)}, delist={"A": dr})
        w = pd.DataFrame({"A": [0.5]}, index=[DATES[0]])
        res = bt.run(w, p, execution="close", **RUN)
        assert res.equity.iloc[-1] == pytest.approx(left, rel=1e-12)
        assert res.positions["A"].iloc[-1] == 0
    # a short in a failed stock keeps all its proceeds
    p = make_panel({"A": dead, "B": walk(23)}, delist={"A": -1.0})
    res = bt.run(pd.DataFrame({"A": [-0.5]}, index=[DATES[0]]), p, execution="close", **RUN)
    assert res.equity.iloc[-1] == pytest.approx(1.5, rel=1e-12)


def test_raw_split_changes_nothing():
    a = walk(13)
    p = make_panel({"A": a})
    q = p.copy()
    q.loc[q["date"] >= DATES[100], ["open", "close", "high", "low"]] /= 4  # 4:1 split in raw prices
    q.loc[q["date"] >= DATES[100], "volume"] *= 4
    w = pd.DataFrame({"A": 1.0}, index=bt.month_ends(p))
    e1 = bt.run(w, p, cost_bps=5, benchmark=None).equity
    e2 = bt.run(w, q, cost_bps=5, benchmark=None).equity
    assert np.array_equal(e1.to_numpy(), e2.to_numpy())


def test_missing_bar_keeps_price_and_skips_trade():
    a, b = walk(14), walk(15)
    gap = b.copy()
    gap[50] = np.nan
    p = make_panel({"A": a, "B": gap})
    w = pd.DataFrame({"A": [0.5, 0.0], "B": [0.5, 1.0]}, index=[DATES[0], DATES[49]])
    res = bt.run(w, p, **RUN)  # executes on DATES[50], when B has no bar
    assert len(res.skipped) == 1 and res.skipped.iloc[0]["sid"] == "B"
    assert res.skipped.iloc[0]["exec_date"] == DATES[50]
    # A was sold, B was not traded: B's shares still those bought on DATES[1]
    sh_b = 0.5 / b[0]  # open of DATES[1] = close of DATES[0]
    assert res.positions.loc[DATES[60], "A"] == 0
    assert res.positions.loc[DATES[60], "B"] * res.equity[DATES[60]] == pytest.approx(sh_b * b[60], rel=1e-12)
    # on the missing day B is valued at its last close
    assert res.positions.loc[DATES[50], "B"] * res.equity[DATES[50]] == pytest.approx(sh_b * b[49], rel=1e-12)


def test_bad_inputs_raise():
    p = make_panel({"A": walk(16)})
    with pytest.raises(ValueError, match="not panel sids"):
        bt.run(pd.DataFrame({"ZZZ": [1.0]}, index=[DATES[0]]), p, **RUN)
    with pytest.raises(ValueError, match="not panel sessions"):
        bt.run(pd.DataFrame({"A": [1.0]}, index=[pd.Timestamp("2021-01-02")]), p, **RUN)
    with pytest.raises(ValueError, match="execution"):
        bt.run(pd.DataFrame({"A": [1.0]}, index=[DATES[0]]), p, execution="open", **RUN)
    # a decision on the last session cannot execute next day: logged
    res = bt.run(pd.DataFrame({"A": [1.0, 0.0]}, index=[DATES[0], DATES[-1]]), p, **RUN)
    assert res.skipped["reason"].tolist() == ["no session after decision"]


def test_helpers():
    p = make_panel({"A": walk(17), "B": walk(18), "C": walk(19), "D": walk(20)})
    me = bt.month_ends(p)
    assert me[0] == pd.Timestamp("2021-01-29") and len(me) == 14
    assert bt.week_ends(p)[0] == pd.Timestamp("2021-01-08")
    scores = pd.DataFrame([[4.0, 3.0, 2.0, np.nan]], index=[DATES[0]], columns=list("ABCD"))
    assert bt.top_n(scores, 2).iloc[0].tolist() == [0.5, 0.5, 0.0, 0.0]
    mask = pd.DataFrame([[False, True, True, True]], index=[DATES[0]], columns=list("ABCD"))
    assert bt.top_n(scores, 2, mask).iloc[0].tolist() == [0.0, 0.5, 0.5, 0.0]
    ls = bt.long_short(scores, quantile=0.34)
    assert ls.iloc[0].tolist() == [1.0, 0.0, -1.0, 0.0]
    assert bt.wide(p, "adj_close").shape == (len(DATES), 4)
    assert bt.universe_mask(p).all().all()


def test_summary_and_report(tmp_path):
    p = make_panel({"A": walk(21, 600), "B": walk(22, 600)}, dates=pd.bdate_range("2021-06-01", periods=600))
    w = pd.DataFrame({"A": [1.0], "B": [-0.5]}, index=[pd.Timestamp("2021-06-01")])
    res = bt.run(w, p, benchmark="A")
    s = bt.summary(res)
    assert list(s["metrics"].columns) == ["all", "dev", "holdout"]
    assert s["metrics"].loc["days", "all"] == 599
    assert s["metrics"].loc["net_exposure", "all"] == pytest.approx(0.5, abs=0.3)
    sw = bt.sweep_costs(w, p, benchmark=None)
    assert sw.loc["cagr", ("0x", "all")] > sw.loc["cagr", ("1x", "all")] > sw.loc["cagr", ("2x", "all")]
    path = bt.report(res, tmp_path, "test")
    assert path.read_text().startswith("# test") and (tmp_path / "equity.png").exists()
