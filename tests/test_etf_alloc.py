"""No look-ahead in the monthly ETF allocation strategies: weights dated <= t do not change when
prices after t change."""

import numpy as np
import pandas as pd
import pytest

from trading_lab.strategies import etf_alloc, gtaa, sixty_forty

DATES = pd.bdate_range("2016-01-04", "2024-06-28")
SIDS = sorted(set(["SPY", "AGG", "IEF", "BIL", "EFA", "EEM", "VNQ", "DBC", "TLT", "GLD"]))


def panel(shock_after=None):
    rows = []
    rng = np.random.default_rng(0)
    for k, sid in enumerate(SIDS):
        d = DATES[DATES >= pd.Timestamp("2018-06-19")] if sid == "XLC" else DATES
        r = rng.normal(0.0003 * (k % 5 - 1), 0.01 * (1 + k % 4), len(d))
        c = 100 * np.cumprod(1 + r)
        o = c * (1 + rng.normal(0, 0.003, len(d)))
        if shock_after is not None:
            later = d > shock_after
            path = np.cumprod(1 + np.random.default_rng(99 + k).normal(0.01 * (-1) ** k, 0.05, later.sum()))
            c, o = c.copy(), o.copy()
            c[later] *= path * 0.6
            o[later] *= path * 1.4
        rows.append(pd.DataFrame({"date": d, "sid": sid, "adj_open": o, "adj_close": c, "delist_ret": np.nan}))
    return pd.concat(rows, ignore_index=True)


CASES = [
    (sixty_forty.weights, {}),
    (gtaa.weights, {}),
    (gtaa.weights, {"cash": None}),
]


@pytest.mark.parametrize("fn,params", CASES)
@pytest.mark.parametrize("t", ["2017-06-30", "2020-03-31", "2023-05-15"])
def test_weights_do_not_see_the_future(fn, params, t):
    t = pd.Timestamp(t)
    a = fn(panel(), **params)
    b = fn(panel(shock_after=t), **params)
    a, b = a[a.index <= t], b[b.index <= t]
    assert len(a) > 0
    pd.testing.assert_frame_equal(a, b)
    # and the shock does change later rows for signal-driven rules (the test can fail)


def test_shock_changes_later_rows():
    t = pd.Timestamp("2020-03-31")
    a = gtaa.weights(panel())
    b = gtaa.weights(panel(shock_after=t))
    assert not a[a.index > t].equals(b[b.index > t])


def test_signals_basic():
    p = panel()
    m = etf_alloc.monthly(p)
    mom = etf_alloc.momentum(p, 12)
    d = m.index[20]
    assert mom.loc[d, "SPY"] == pytest.approx(m.loc[d, "SPY"] / m["SPY"].iloc[8] - 1)
    sig = etf_alloc.above_sma(p, 10)
    assert sig.loc[d, "SPY"] == float(m.loc[d, "SPY"] > m["SPY"].iloc[11:21].mean())
