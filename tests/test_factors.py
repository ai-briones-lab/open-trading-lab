"""No look-ahead in the factor strategies: weights on day t do not change when prices after t change."""

import numpy as np
import pandas as pd
import pytest

from trading_lab.strategies import _factors as fx
from trading_lab.strategies import momentum_12_1

DATES = pd.bdate_range("2016-01-04", periods=650)
SIDS = [f"S{k:02d}" for k in range(40)]


def panel(shock_after=None, seed=0):
    rng = np.random.default_rng(seed)
    rows = []
    for k, sid in enumerate(SIDS):
        r = rng.normal(0.0003, 0.01 * (1 + k / 10), len(DATES))
        c = 50 * np.cumprod(1 + r)
        o = c * (1 + rng.normal(0, 0.003, len(DATES)))
        member = np.ones(len(DATES), bool)
        if k % 7 == 0:
            member[: 300 + k] = False          # joins the index later
        if shock_after is not None:
            later = DATES > shock_after
            path = np.cumprod(1 + np.random.default_rng(100 + k).normal(0.02 * (-1) ** k, 0.06, later.sum()))
            c = c.copy(); o = o.copy()
            c[later] *= path
            o[later] *= path * 1.2
            member = member.copy()
            member[later] = (k % 3 == 0)       # membership after t changes too
        rows.append(pd.DataFrame({"date": DATES, "sid": sid, "adj_open": o, "adj_close": c, "in_index": member,
                                  "delist_ret": np.nan}))
    return pd.concat(rows, ignore_index=True)


def market(shock_after=None):
    m = pd.Series(np.random.default_rng(7).normal(0.0004, 0.01, len(DATES)), index=DATES)
    if shock_after is not None:
        m[m.index > shock_after] = 0.05
    return m


CASES = [
    (lambda p, m: momentum_12_1.weights(p, "long_q"), "mom q"),
    (lambda p, m: momentum_12_1.weights(p, "long_d"), "mom d"),
    (lambda p, m: momentum_12_1.weights(p, "ls_q"), "mom ls"),
]


@pytest.mark.parametrize("fn,label", CASES)
@pytest.mark.parametrize("t_pos", [290, 420, 560])
def test_weights_do_not_see_the_future(fn, label, t_pos):
    t = DATES[t_pos]
    a = fn(panel(), market())
    b = fn(panel(shock_after=t), market(shock_after=t))
    a, b = a[a.index <= t], b[b.index <= t]
    assert len(a) > 0
    assert (a.abs().sum(axis=1) > 0).all()
    pd.testing.assert_frame_equal(a, b)


def test_quantile_long_counts_and_mask():
    s = pd.DataFrame([np.arange(10.0)], index=[DATES[0]], columns=list("abcdefghij"))
    mask = s.notna()
    mask["j"] = False
    w = fx.quantile_long(s, 0.2, mask)
    assert w.iloc[0].to_dict() == {**{c: 0.0 for c in "abcdefghj"}, "i": 1.0}   # 9 eligible -> floor(1.8) = 1
    w = fx.quantile_long(s, 0.2)
    assert w.iloc[0][["i", "j"]].tolist() == [0.5, 0.5] and w.iloc[0].sum() == 1.0
    w = fx.quantile_long(s, 0.2, highest=False)
    assert w.iloc[0][["a", "b"]].tolist() == [0.5, 0.5]


def test_rolling_vol_and_beta():
    idx = pd.bdate_range("2020-01-01", periods=300)
    rng = np.random.default_rng(1)
    m = pd.Series(rng.normal(0, 0.01, 300), index=idx)
    ret = pd.DataFrame({"x": 2 * m + rng.normal(0, 0.001, 300), "y": rng.normal(0, 0.02, 300)}, index=idx)
    v = fx.rolling_at(ret, idx[[-1]], 252, 200)
    assert v.iloc[0]["y"] == pytest.approx(ret["y"].iloc[-252:].std() * np.sqrt(252))
    b = fx.rolling_at(ret, idx[[-1]], 252, 200, market=m)
    assert b.iloc[0]["x"] == pytest.approx(2, abs=0.05)
    assert fx.rolling_at(ret, idx[[150]], 252, 200).isna().all(axis=None)
