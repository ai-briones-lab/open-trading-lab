"""Known-answer tests for the cross-sectional intraday portfolio simulator."""

import numpy as np
import pandas as pd

from trading_lab.backtest import xs_intraday as xs


def _book(P=400, N=100, seed=0, vol=0.01):
    rng = np.random.default_rng(seed)
    r = rng.normal(0, vol, (P, N))
    entry = np.full((P, N), 100.0)
    exit_ = entry * (1 + r)
    return r, entry, exit_


def test_score_knowing_the_future_earns_it_and_lagged_earns_nothing():
    P, N = 2000, 100
    r, entry, exit_ = _book(P, N)
    U = np.ones((P, N), bool)
    day = np.arange(P)
    res = xs.simulate(r, entry, exit_, U, np.zeros(P, bool), day)
    srt = np.sort(r, axis=1)
    expect = srt[:, -10:].mean(1) - srt[:, :10].mean(1)
    np.testing.assert_allclose(res.ls, expect, rtol=1e-12)
    np.testing.assert_allclose(res.turnover, 4.0)
    # the same score dated correctly: decided on the previous period's return
    lagged = np.vstack([np.full((1, N), np.nan), r[:-1]])
    res2 = xs.simulate(lagged, entry, exit_, U, np.zeros(P, bool), day)
    x = res2.ls[1:]
    assert abs(x.mean()) < 3 * x.std() / np.sqrt(len(x))
    assert res2.n_long[0] == 0 and res2.ls[0] == 0


def test_costs_equal_turnover_times_cost():
    P, N = 300, 60
    r, entry, exit_ = _book(P, N, seed=1)
    rng = np.random.default_rng(2)
    score = rng.normal(size=(P, N))
    U = np.ones((P, N), bool)
    dates = pd.bdate_range("2017-01-02", periods=P)
    res = xs.simulate(score, entry, exit_, U, np.zeros(P, bool), np.arange(P))
    st = xs.stats(res, dates, "2017-01-01")
    np.testing.assert_allclose(st["turnover"], 4.0)
    d0 = xs.daily_series(res, dates, 0.0)
    d2 = xs.daily_series(res, dates, 2.0)
    np.testing.assert_allclose(d0 - d2, 4 * 2e-4)
    np.testing.assert_allclose(st["annual_2"], st["annual_0"] - 252 * 4 * 2e-4)
    np.testing.assert_allclose(st["breakeven_bp"], st["gross_bp"] / 4)


def test_netting_a_constant_portfolio_trades_once_in_and_once_out():
    P, N = 10, 50
    r, entry, exit_ = _book(P, N, seed=3)
    score = np.tile(np.arange(N, dtype=float), (P, 1))
    U = np.ones((P, N), bool)
    contig = np.ones(P, bool)
    res = xs.simulate(score, entry, exit_, U, contig, np.zeros(P, int))
    expect = np.zeros(P)
    expect[0] = 2.0      # buy the long leg, sell short the short leg
    expect[-1] = 2.0     # unwind both at the end
    np.testing.assert_allclose(res.turnover, expect)
    # a held stock earns from the previous exit, so the book compounds price to price
    price = np.cumprod(1 + r, axis=0) * 100
    entry2 = np.full((P, N), 99.0)  # entry prices that differ from the previous exit
    exit2 = price
    res2 = xs.simulate(score, entry2, exit2, U, contig, np.zeros(P, int))
    held = exit2[1:] / exit2[:-1] - 1
    np.testing.assert_allclose(res2.long[1:], held[:, -5:].mean(1))
    np.testing.assert_allclose(res2.ls_clean[1:], (exit2[1:] / 99 - 1)[:, -5:].mean(1)
                               - (exit2[1:] / 99 - 1)[:, :5].mean(1))


def test_missing_entry_bar_is_never_traded():
    P, N = 50, 62
    r, entry, exit_ = _book(P, N, seed=4)
    score = np.tile(np.arange(N, dtype=float), (P, 1))  # stock N-1 always best
    entry[:, N - 1] = np.nan
    exit_[:, 0] = np.nan                                # worst has no exit price at all
    res = xs.simulate(score, entry, exit_, np.ones((P, N), bool), np.zeros(P, bool), np.arange(P))
    w = xs.decile_weights(score, np.isfinite(entry) & np.isfinite(exit_))
    assert (w[:, N - 1] == 0).all() and (w[:, 0] == 0).all()
    np.testing.assert_allclose(res.long, r[:, N - 7:N - 1].mean(1))
    np.testing.assert_allclose(res.short, r[:, 1:7].mean(1))


def test_universe_mask_and_minimum_names():
    P, N = 5, 30
    r, entry, exit_ = _book(P, N, seed=5)
    U = np.zeros((P, N), bool)
    U[:, :20] = True
    res = xs.simulate(r, entry, exit_, U, np.zeros(P, bool), np.arange(P), min_names=3)
    assert (res.n_long == 0).all()  # 10% of 20 = 2 names < 3: flat
    res = xs.simulate(r, entry, exit_, U, np.zeros(P, bool), np.arange(P), min_names=2)
    srt = np.sort(r[:, :20], axis=1)
    np.testing.assert_allclose(res.ls, srt[:, -2:].mean(1) - srt[:, :2].mean(1))


def test_derive_prices_missing_bars():
    nan = np.nan
    o = np.array([[1.0, nan, 3.0, nan], [nan, 6.0, nan, nan]])[:, :, None]
    c = np.array([[1.5, nan, 3.5, nan], [nan, 6.5, nan, nan]])[:, :, None]
    o2, x, p = xs.derive_prices(o, c)
    assert np.isnan(o2[0, 1, 0])                       # nothing fills on a missing bar
    np.testing.assert_allclose(x[0, :, 0], [1.5, 3.0, 3.5, 3.5])   # next open, else last close
    np.testing.assert_allclose(p[0, :, 0], [1.5, 1.5, 3.5, 3.5])
    # no fill across days: day 2 starts with no price
    assert np.isnan(p[1, 0, 0])
    np.testing.assert_allclose(x[1, :, 0], [6.0, 6.5, 6.5, 6.5])


def test_daily_maps_resolve_ticker_shared_by_two_companies(tmp_path):
    root = tmp_path / "derived" / "intraday"
    root.mkdir(parents=True)
    dates = pd.DatetimeIndex(["2020-03-03", "2020-03-04"])
    pd.DataFrame({"symbol": ["IR", "IR"], "date": dates, "close": [30.0, 31.0]}).to_parquet(root / "daily_rth.parquet")
    panel = pd.DataFrame({"date": list(dates) * 2, "sid": ["IR", "IR", "TT", "TT"], "symbol": ["IR"] * 4,
                          "close": [30.1, 31.2, 90.0, 92.0], "adj_close": [15.05, 31.2, 90.0, 92.0],
                          "in_index": [True, False, True, True]})
    U, A, res, ok = xs.daily_maps(tmp_path, dates, ["IR"], panel)
    np.testing.assert_array_equal(ok[:, 0], [True, True])
    panel.loc[1, "close"] = 40.0                       # intraday close 31 disagrees by > 10%
    _, _, _, ok = xs.daily_maps(tmp_path, dates, ["IR"], panel)
    np.testing.assert_array_equal(ok[:, 0], [True, False])
    np.testing.assert_array_equal(U[:, 0], [True, False])
    np.testing.assert_allclose(A[:, 0], [0.5, 1.0])
    assert set(res["sid"]) == {"IR"}


def test_spike_days_flags_print_that_comes_straight_back():
    o = np.full((2, 6, 2), 100.0)
    c = np.full((2, 6, 2), 100.0)
    c[0, 2, 0] = 130.0          # one bad print, back next bar
    c[1, 3:, 1] = 130.0         # a real jump that stays
    flag = xs.spike_days(o, c)
    np.testing.assert_array_equal(flag, [[True, False], [False, False]])
