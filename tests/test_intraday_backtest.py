"""Known-answer tests for the intraday simulator."""

import numpy as np
import pandas as pd
import pytest

from trading_lab.backtest import intraday as ib

NY = "America/New_York"


def frame(days: dict[str, np.ndarray], n: int = 390, extra_after: int = 0) -> pd.DataFrame:
    """Flat bars: each value is used as open=high=low=close of a bar; bars start 09:30 NY."""
    parts = []
    for day, px in days.items():
        px = np.asarray(px, float)
        m = len(px)
        idx = pd.date_range(f"{day} 09:30", periods=m, freq="1min", tz=NY)
        parts.append(pd.DataFrame({"open": px, "high": px, "low": px, "close": px, "volume": 1.0}, index=idx))
    return pd.concat(parts)


def empty_target(s):
    return np.full((len(s.dates), ib.NBARS), np.nan)


def jump_days(k=50, jump_bar=100, seed=0):
    rng = np.random.default_rng(seed)
    days, jumps = {}, []
    for d in pd.bdate_range("2021-01-04", periods=k):
        j = rng.choice([-1, 1]) * rng.uniform(0.001, 0.01)
        px = np.where(np.arange(390) < jump_bar, 100.0, 100.0 * (1 + j))
        days[d.date().isoformat()] = px
        jumps.append(j)
    return frame(days), np.array(jumps)


def test_bar_indices():
    assert ib.bar_end("10:00") == 29
    assert ib.bar_start("09:30") == 0
    assert ib.bar_start("15:30") == 360
    assert ib.bar_label(389) == "15:59"


def test_peeking_signal_earns_nothing_when_fills_are_delayed():
    df, jumps = jump_days()
    s = ib.session_from_bars(df)
    # the jump happens between the close of bar 99 and the open of bar 100;
    # a decision on bar 99's close fills at bar 100's open: after the jump
    tgt = empty_target(s)
    tgt[:, 99] = np.sign(jumps)
    tr = ib.simulate(s, tgt)
    assert len(tr) == len(jumps)
    assert (tr["entry_bar"] == 100).all()
    assert np.allclose(tr["gross"], 0.0)


def test_signal_known_one_bar_early_earns_exactly_the_jump():
    df, jumps = jump_days()
    s = ib.session_from_bars(df)
    tgt = empty_target(s)
    tgt[:, 98] = np.sign(jumps)
    tr = ib.simulate(s, tgt)
    assert (tr["entry_bar"] == 99).all()
    assert np.allclose(tr["gross"].to_numpy(), np.abs(jumps))
    # costs: 1 bp per side
    d = ib.daily_returns(tr, s.dates, 1.0)
    assert np.allclose(d.to_numpy(), np.abs(jumps) - 2e-4)


def test_random_entries_lose_about_the_costs():
    rng = np.random.default_rng(1)
    days = {}
    for d in pd.bdate_range("2016-01-04", periods=3000):
        days[d.date().isoformat()] = 100 * np.exp(np.cumsum(rng.normal(0, 1e-4, 390)))
    s = ib.session_from_bars(frame(days))
    tgt = empty_target(s)
    tgt[np.arange(len(s.dates)), rng.integers(0, 300, len(s.dates))] = rng.choice([-1.0, 1.0], len(s.dates))
    tr = ib.simulate(s, tgt)
    net = ib.net_trades(tr, 1.0)
    se = net["gross"].std() / np.sqrt(len(net))
    assert abs(net["gross"].mean()) < 3 * se
    assert net["net"].mean() == pytest.approx(net["gross"].mean() - 2e-4)
    assert abs(net["net"].mean() + 2e-4) < 3 * se


def test_early_close_exits_at_13():
    px = np.linspace(100, 101, 390)  # bars keep coming after 13:00 (extended hours)
    df = frame({"2021-11-26": px, "2021-11-29": px})
    s = ib.session_from_bars(df, early={pd.Timestamp("2021-11-26")})
    assert list(s.n_bars) == [210, 390]
    tgt = empty_target(s)
    tgt[:, ib.bar_end("10:00")] = 1.0
    tr = ib.simulate(s, tgt)
    assert list(tr["exit_bar"]) == [209, 389]
    assert tr["exit_price"].iloc[0] == pytest.approx(px[209])  # close of the 12:59 bar
    assert tr["exit_price"].iloc[1] == pytest.approx(px[389])
    # a decision after the early close is dropped
    tgt2 = empty_target(s)
    tgt2[0, 300] = 1.0
    assert ib.simulate(s, tgt2).empty


def test_stop_gapped_through_fills_at_open_and_touched_stop_at_stop():
    px = np.full(390, 100.0)
    df = frame({"2021-01-04": px, "2021-01-05": px})
    # day 1: bar 51 opens at 98, below a stop at 99 -> exit at 98
    df.iloc[51, :4] = [98.0, 98.5, 97.5, 98.2]
    # day 2: bar 51 opens at 100 and trades down to 98 -> exit at the stop, 99
    df.iloc[390 + 51, :4] = [100.0, 100.2, 98.0, 98.4]
    s = ib.session_from_bars(df)
    tgt = empty_target(s)
    tgt[:, 9] = 1.0
    tr = ib.simulate(s, tgt, stop=np.array([99.0, 99.0]))
    assert list(tr["reason"]) == ["stop", "stop"]
    assert list(tr["exit_bar"]) == [51, 51]
    assert tr["exit_price"].tolist() == [98.0, 99.0]
    # short side: a gap up through the stop fills at the open
    df2 = frame({"2021-01-04": px})
    df2.iloc[60, :4] = [103.0, 103.5, 102.5, 103.0]
    s2 = ib.session_from_bars(df2)
    tgt = empty_target(s2)
    tgt[0, 9] = -1.0
    tr = ib.simulate(s2, tgt, stop=np.array([101.0]), take=np.array([90.0]))
    assert tr["exit_price"].iloc[0] == 103.0 and tr["reason"].iloc[0] == "stop"


def test_take_profit_and_stop_in_same_bar_assumes_stop():
    px = np.full(390, 100.0)
    df = frame({"2021-01-04": px})
    df.iloc[40, :4] = [100.0, 103.0, 98.0, 100.0]
    s = ib.session_from_bars(df)
    tgt = empty_target(s)
    tgt[0, 5] = 1.0
    tr = ib.simulate(s, tgt, stop=np.array([99.0]), take=np.array([102.0]))
    assert tr["reason"].iloc[0] == "stop" and tr["exit_price"].iloc[0] == 99.0


def test_missing_bar_is_not_filled_and_price_carries_forward():
    px = np.linspace(100, 110, 390)
    df = frame({"2021-01-04": px}).drop(index=pd.Timestamp("2021-01-04 10:00", tz=NY))  # bar 30
    s = ib.session_from_bars(df)
    assert not s.exists[0, 30]
    assert s.price[0, 30] == pytest.approx(px[29])  # last close carried, not a zero
    tgt = empty_target(s)
    tgt[0, 29] = 1.0  # would fill at bar 30, which does not exist
    tr = ib.simulate(s, tgt)
    assert tr["entry_bar"].iloc[0] == 31 and tr["entry_price"].iloc[0] == pytest.approx(px[31])


def test_utc_bars_map_to_new_york_session_across_dst():
    winter = pd.date_range("2021-01-04 14:30", periods=390, freq="1min", tz="UTC")
    summer = pd.date_range("2021-07-06 13:30", periods=390, freq="1min", tz="UTC")
    idx = winter.append(summer)
    px = np.arange(780, dtype=float) + 1
    df = pd.DataFrame({"open": px, "high": px, "low": px, "close": px, "volume": 1.0}, index=idx.tz_convert(NY))
    s = ib.session_from_bars(df)
    assert s.exists.all()
    assert list(s.day_open) == [1.0, 391.0]
    assert list(s.day_close) == [390.0, 780.0]


def test_dividend_enters_overnight_return():
    px = np.full(390, 100.0)
    df = frame({"2021-01-04": px, "2021-01-05": px - 1})
    s = ib.session_from_bars(df, dividends=pd.Series({pd.Timestamp("2021-01-05"): 1.0}))
    assert s.overnight_return[1] == pytest.approx(0.0)
    assert s.close_to_close().iloc[1] == pytest.approx(0.0)


def test_metrics_basic():
    idx = pd.bdate_range("2016-01-04", periods=504)
    r = pd.Series(0.001, index=idx)
    r.iloc[::2] = -0.0005
    m = ib.metrics(r)
    assert m["CAGR"] == pytest.approx((1.001 * 0.9995) ** 126 - 1, rel=1e-9)
    assert m["max_dd"] == pytest.approx(-0.0005)
