"""No look-ahead in the timing strategies: weights (or leg returns) on day t do not change when
prices after t change."""

import numpy as np
import pandas as pd
import pytest

from trading_lab.strategies import sma200, timing

DATES = pd.bdate_range("2021-01-04", periods=700)   # dev span to 2022-12-30, holdout after


def panel(seed=0, shock_after=None):
    rows = []
    rng = np.random.default_rng(seed)
    for k, sid in enumerate(timing.SYMBOLS):
        r = rng.normal(0.0004, 0.012 * (1 + k / 4), len(DATES))
        c = 100 * np.cumprod(1 + r)
        o = c * (1 + rng.normal(0, 0.003, len(DATES)))
        if shock_after is not None:
            later = DATES > shock_after
            path = np.cumprod(1 + np.random.default_rng(99 + k).normal(-0.01, 0.05, later.sum()))
            c = c.copy(); o = o.copy()
            c[later] *= path * 0.7
            o[later] *= path * 1.3
        rows.append(pd.DataFrame({"date": DATES, "sid": sid, "adj_open": o, "adj_close": c, "delist_ret": np.nan}))
    return pd.concat(rows, ignore_index=True)


def upto(w, t):
    return w[w.index <= t]


CASES = [
    (sma200.weights, {"check": "monthly"}),
    (sma200.weights, {"check": "daily"}),
]


@pytest.mark.parametrize("fn,params", CASES)
@pytest.mark.parametrize("t_pos", [260, 400, 600])
def test_weights_do_not_see_the_future(fn, params, t_pos):
    t = DATES[t_pos]
    base, shocked = panel(), panel(shock_after=t)
    for sym in timing.SYMBOLS:
        a = upto(fn(base, symbol=sym, **params), t)
        b = upto(fn(shocked, symbol=sym, **params), t)
        pd.testing.assert_frame_equal(a, b)
        assert len(a) > 0
