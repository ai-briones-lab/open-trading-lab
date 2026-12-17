import numpy as np
import pandas as pd
import pytest

from trading_lab import panel


def _bars(closes, start="2024-01-02"):
    dates = pd.bdate_range(start, periods=len(closes))
    c = np.asarray(closes, dtype=float)
    return pd.DataFrame({"date": dates, "open": c, "high": c * 1.01, "low": c * 0.99, "close": c})


def _ev(*rows):
    return pd.DataFrame(rows, columns=["ex_date", "kind", "value"])


def test_forward_split_4_to_1():
    b = _bars([400, 404, 101, 102])  # 4:1 split effective on the third bar
    out, applied = panel.adjust(b, _ev((b["date"][2], "split", 4.0)))
    assert out["adj_close"].tolist() == pytest.approx([100, 101, 101, 102])
    assert out["ret"].iloc[2] == pytest.approx(0.0)
    assert out["adj_close"].iloc[-1] == out["close"].iloc[-1]
    assert out["adj_high"].iloc[0] == pytest.approx(101.0)
    assert len(applied) == 1


def test_reverse_split_1_to_8():
    b = _bars([1.0, 1.1, 8.8, 9.0])
    out, _ = panel.adjust(b, _ev((b["date"][2], "split", 0.125)))
    assert out["adj_close"].tolist() == pytest.approx([8.0, 8.8, 8.8, 9.0])
    assert out["ret"].iloc[2] == pytest.approx(0.0)


def test_cash_dividend_is_total_return():
    b = _bars([100, 100, 98, 99])  # $2 dividend, ex on the third bar: price drop is not a loss
    out, _ = panel.adjust(b, _ev((b["date"][2], "cash", 2.0)))
    assert out["ret"].iloc[2] == pytest.approx(0.0)
    assert out["adj_close"].iloc[0] == pytest.approx(98.0)
    assert out["ret"].iloc[3] == pytest.approx(99 / 98 - 1)
    assert np.isnan(out["ret"].iloc[0])


def test_ex_date_on_a_holiday_applies_to_next_bar_and_outside_events_are_ignored():
    b = _bars([100, 100, 50, 50])
    holiday = b["date"][1] + pd.Timedelta(hours=12)
    out, applied = panel.adjust(b, _ev((holiday, "split", 2.0), (b["date"][0] - pd.Timedelta(days=5), "split", 3.0),
                                       (b["date"][3] + pd.Timedelta(days=5), "cash", 1.0)))
    assert out["adj_close"].tolist() == pytest.approx([50, 50, 50, 50])
    assert len(applied) == 1


def test_reused_ticker_gets_two_sids():
    cal = pd.bdate_range("2016-01-01", "2026-01-01")
    raw = pd.DataFrame({"symbol": ["Q"] * 40 + ["Q"] * 30 + ["AAA"] * 10,
                        "date": list(cal[:40]) + list(cal[2000:2030]) + list(cal[:10])})
    raw = raw.sort_values(["symbol", "date"], ignore_index=True)
    sid = panel.assign_sids(raw, cal)
    assert set(sid[raw["symbol"] == "AAA"]) == {"AAA"}
    q = sid[raw["symbol"] == "Q"]
    assert q.iloc[0] == "Q@2016" and q.iloc[-1] == f"Q@{cal[2000].year}" and q.nunique() == 2
    # a short gap (halt) does not split; a listed exception does not split either
    raw2 = pd.DataFrame({"symbol": "X", "date": list(cal[:10]) + list(cal[30:40])})
    assert set(panel.assign_sids(raw2, cal)) == {"X"}
    raw3 = pd.DataFrame({"symbol": "SMCI", "date": list(cal[:10]) + list(cal[500:510])})
    assert set(panel.assign_sids(raw3, cal)) == {"SMCI"}


def _ca(rows):
    cols = ["type", "symbol", "ex_date", "effective_date", "process_date", "acquiree_symbol",
            "acquirer_symbol", "old_symbol", "new_symbol"]
    return pd.DataFrame([{**dict.fromkeys(cols), **r} for r in rows], columns=cols)


def test_failed_company_gets_minus_one():
    last = pd.Timestamp("2023-03-09")
    closes = np.r_[np.full(20, 270.0), 106.0]
    ca = _ca([{"type": "worthless_removals", "symbol": "SIVB", "process_date": "2023-04-20"}])
    assert panel.classify_ending({"SIVB"}, last, closes, ca)[:2] == (-1.0, "worthless_removal")
    # no record at all, but the price collapsed: failure, flagged for review
    r, _, review = panel.classify_ending({"SIVB"}, last, closes, _ca([]))
    assert r == -1.0 and review
    # bankruptcy ticker in the asset list
    r, why, _ = panel.classify_ending({"SBNY"}, last, np.full(21, 70.0), _ca([]), otc_symbols={"SBNYQ"})
    assert r == -1.0 and "SBNYQ" in why


def test_merger_gets_zero():
    last = pd.Timestamp("2023-10-12")
    ca = _ca([{"type": "cash_mergers", "acquiree_symbol": "ATVI", "acquirer_symbol": "MSFT",
               "effective_date": "2023-10-13"}])
    assert panel.classify_ending({"ATVI"}, last, np.full(21, 94.0), ca) == (0.0, "cash_mergers by MSFT", False)
    r, _, review = panel.classify_ending({"XYZ"}, last, np.full(21, 50.0), _ca([]))
    assert r == 0.0 and review


def test_spin_off_booked_as_split_is_not_believed():
    # Alpaca books spin-offs as reverse splits (ARNC 1:4 on 2020-04-01) while the price fell 59%:
    # the day gets the fallback return (here SPY's, +1%) instead of a -90% "adjusted" return.
    b = _bars([100, 100, 41, 42])
    tl = [(pd.Timestamp.min, "ARNC")]
    ev = pd.DataFrame({"ex_date": [b["date"][2]], "kind": ["split"], "value": [0.25],
                       "source": ["reverse_splits"], "symbol": ["ARNC"]})
    spy = pd.Series(0.01, index=b["date"])
    ev2, fixes = panel.vet_events(b, ev, tl, None, spy)
    out, _ = panel.adjust(b, ev2)
    assert out["ret"].iloc[2] == pytest.approx(0.01)
    assert len(fixes) == 1 and fixes["source"].iloc[0] == "spy_return"
    # a genuine split under the day's ticker is kept as is
    b2 = _bars([400, 404, 101, 102])
    ev["value"] = 4.0
    ev2, fixes = panel.vet_events(b2, ev.assign(ex_date=b2["date"][2]), tl, None, spy)
    assert len(fixes) == 0 and ev2["kind"].tolist() == ["split"]


def test_cash_under_another_ticker_is_ignored():
    b = _bars([100, 100, 98, 99])
    tl = [(pd.Timestamp.min, "FISV")]
    ev = pd.DataFrame({"ex_date": [b["date"][2]], "kind": ["cash"], "value": [2.0],
                       "source": ["cash_dividends"], "symbol": ["XPRO"]})
    ev2, _ = panel.vet_events(b, ev, tl, None, pd.Series(dtype=float))
    assert ev2.empty


def test_minute_close_fix_only_outside_the_closing_bars():
    checks = pd.DataFrame({"sid": ["SPY", "SPY"], "date": pd.to_datetime(["2020-03-11", "2020-03-12"]),
                           "open": [280.7, 256.0], "close": [274.36, 255.24],
                           "m_open": [280.7, 256.0], "o_lo": [280, 255], "o_hi": [281, 257],
                           "m_close": [274.37, 248.17], "c_lo": [274.0, 246.83], "c_hi": [274.5, 249.44]})
    tol = panel.FIX_TOL
    checks["fix_close"] = (checks["close"] > checks["c_hi"] * (1 + tol)) | (checks["close"] < checks["c_lo"] * (1 - tol))
    checks["fix_open"] = False
    checks["folder"] = "SPY"
    df = checks[["sid", "date", "open", "close"]].assign(high=[282.0, 266.0], low=[270.0, 247.0])
    out, log = panel.apply_minute_fixes(df, checks)
    assert out["close"].tolist() == [274.36, 248.17]
    assert len(log) == 1 and log["field"].iloc[0] == "close"
