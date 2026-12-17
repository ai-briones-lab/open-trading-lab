"""Tests for the fast-rule engine and the six fast ETF strategies."""

import numpy as np
import pandas as pd
import pytest

from trading_lab.backtest import fast as F
from trading_lab.backtest import intraday as ib
from trading_lab.strategies import rsi_scalp, vwap_trend

NY = "America/New_York"


def frame(days: dict, wiggle: float = 0.0, seed: int = 0) -> pd.DataFrame:
    rng = np.random.default_rng(seed)
    parts = []
    for day, px in days.items():
        px = np.asarray(px, float)
        idx = pd.date_range(f"{day} 09:30", periods=len(px), freq="1min", tz=NY)
        w = np.abs(rng.normal(0, wiggle, len(px)))
        parts.append(pd.DataFrame({"open": px, "high": px * (1 + w), "low": px * (1 - w), "close": px,
                                   "volume": 1.0}, index=idx))
    return pd.concat(parts)


def random_walk_session(k=60, seed=0, drop=0.02):
    rng = np.random.default_rng(seed)
    days = {}
    for d in pd.bdate_range("2021-01-04", periods=k):
        days[d.date().isoformat()] = 100 * np.exp(np.cumsum(rng.normal(0, 5e-4, 390)))
    df = frame(days, wiggle=3e-4, seed=seed)
    df["open"] = df["close"].shift(1).fillna(df["open"])
    df["high"] = np.maximum(df["high"], df[["open", "close"]].max(axis=1))
    df["low"] = np.minimum(df["low"], df[["open", "close"]].min(axis=1))
    df = df.drop(index=df.index[rng.random(len(df)) < drop])
    return ib.session_from_bars(df, early={pd.Timestamp("2021-01-15")})


def same(a: pd.DataFrame, b: pd.DataFrame):
    cols = ["date", "size", "entry_bar", "exit_bar", "reason"]
    a = a.sort_values(["date", "entry_bar"]).reset_index(drop=True)
    b = b.sort_values(["date", "entry_bar"]).reset_index(drop=True)
    assert len(a) == len(b)
    pd.testing.assert_frame_equal(a[cols], b[cols], check_dtype=False)
    assert np.allclose(a["gross"], b["gross"])


@pytest.mark.parametrize("seed", [0, 1, 2])
def test_engine_matches_intraday_simulator(seed):
    s = random_walk_session(seed=seed)
    rng = np.random.default_rng(seed + 10)
    D = len(s.dates)
    tgt = np.full((D, ib.NBARS), np.nan)
    m = rng.random((D, ib.NBARS)) < 0.03
    tgt[m] = rng.choice([-1.0, 0.0, 1.0], m.sum())
    stop = s.day_open * (1 - rng.choice([-1, 1], D) * 0.004)
    take = s.day_open * (1 + rng.choice([-1, 1], D) * 0.004)
    same(F.run(s, F.from_target(tgt)), ib.simulate(s, tgt))
    same(F.run(s, F.from_target(tgt, stop, take)), ib.simulate(s, tgt, stop, take))


def test_engine_take_in_r_multiples_from_fill_and_stop_first():
    px = np.full(390, 100.0)
    df = frame({"2021-01-04": px, "2021-01-05": px})
    df.iloc[20, :4] = [100.0, 102.5, 100.0, 101.0]      # day 1: reaches 2R (entry 100, stop 99 -> take 102)
    df.iloc[390 + 20, :4] = [100.0, 102.5, 98.5, 101.0]  # day 2: touches both: stop first
    s = ib.session_from_bars(df)

    def decide(i, want):
        if i != 5:
            return None
        return np.ones(2), np.full(2, 99.0), None, np.full(2, 2.0)
    tr = F.run(s, decide)
    assert list(tr["reason"]) == ["take", "stop"]
    assert tr["exit_price"].tolist() == [102.0, 99.0]
    assert list(tr["entry_bar"]) == [6, 6]


def test_engine_strategy_sees_stop_out_and_peek_earns_nothing():
    # price jumps at bar 100; a decision on bar 99's close fills after the jump
    px = np.where(np.arange(390) < 100, 100.0, 101.0)
    s = ib.session_from_bars(frame({"2021-01-04": px}))
    tr = F.run(s, F.from_target(np.where(np.arange(390) == 99, 1.0, np.nan)[None, :]))
    assert tr["entry_bar"].iloc[0] == 100 and tr["gross"].iloc[0] == 0.0
    seen = []

    def decide(i, want):
        seen.append(want[0])
        tgt = np.array([1.0 if i == 10 else np.nan])
        return tgt, np.array([100.5]), None, None
    s2 = ib.session_from_bars(frame({"2021-01-04": np.where(np.arange(390) < 50, 101.0, 100.0)}))
    tr = F.run(s2, decide)
    assert tr["reason"].iloc[0] == "stop" and tr["exit_bar"].iloc[0] == 50
    assert seen[49] == 1.0 and seen[50] == 0.0   # the strategy sees the stop-out on bar 50's close


def test_bars5_and_continuous():
    s = random_walk_session(k=3, drop=0.0)
    o, h, l, c = F.bars5(s)
    assert np.allclose(c[:, 0], s.close[:, 4])
    assert np.allclose(h[:, 1], s.high[:, 5:10].max(axis=1))
    assert np.allclose(o[:, 2], s.open[:, 10])
    v = F.valid_mask(s)
    e = F.continuous(s.price, v, F.ema(9))
    flat = s.price[v]
    assert e[v][-1] == pytest.approx(pd.Series(flat).ewm(span=9, adjust=False).mean().iloc[-1])


def test_vwap_trend_follows_side_of_vwap():
    px = np.r_[np.full(10, 100.0), np.full(380, 101.0)]   # above VWAP from bar 10 on
    s = ib.session_from_bars(frame({"2021-01-04": px}))
    tr = F.run(s, vwap_trend.rule(s))
    assert len(tr) == 1 and tr["size"].iloc[0] == 1.0 and tr["entry_bar"].iloc[0] == 11
    assert tr["reason"].iloc[0] == "close"


def test_rsi_scalp_enters_oversold_and_exits_at_50():
    px = np.r_[np.full(20, 100.0) + np.tile([0.01, -0.01], 10), np.linspace(100, 99, 20), np.linspace(99, 100, 350)]
    s = ib.session_from_bars(frame({"2021-01-04": px}))
    tr = F.run(s, rsi_scalp.rule(1)(s))
    first = tr.iloc[0]
    assert first["size"] == 1.0 and first["reason"] == "signal"
    r = rsi_scalp.rsi_minutes(s, 1)[0]
    assert r[first["entry_bar"] - 1] < 30 and r[first["exit_bar"] - 1] >= 50
    assert (r[first["entry_bar"]:first["exit_bar"] - 1] < 50).all()
