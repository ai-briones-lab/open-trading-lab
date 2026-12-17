from datetime import date, datetime, timezone

import pandas as pd

from trading_lab import bars


def test_month_window_follows_new_york_time():
    start, end = bars.month_window(date(2024, 1, 1))
    assert start == datetime(2024, 1, 1, 5, tzinfo=timezone.utc)  # EST
    assert end == datetime(2024, 2, 1, 5, tzinfo=timezone.utc)
    start, end = bars.month_window(date(2024, 7, 1))
    assert start == datetime(2024, 7, 1, 4, tzinfo=timezone.utc)  # EDT


def test_month_range_crosses_year():
    assert bars.month_range(date(2023, 11, 1), date(2024, 2, 1)) == [
        date(2023, 11, 1), date(2023, 12, 1), date(2024, 1, 1), date(2024, 2, 1)
    ]


def test_roundtrip_and_resume(tmp_path):
    raw = [
        {"t": "2024-01-02T14:31:00Z", "o": 2, "h": 3, "l": 1, "c": 2.5, "v": 10, "n": 3, "vw": 2.2},
        {"t": "2024-01-02T14:30:00Z", "o": 1, "h": 2, "l": 1, "c": 2, "v": 5, "n": 2, "vw": 1.5},
        {"t": "2024-01-02T14:30:00Z", "o": 1, "h": 2, "l": 1, "c": 2, "v": 5, "n": 2, "vw": 1.5},
    ]
    path = bars.bar_path(tmp_path, "1Min", "all", "XYZ", date(2024, 1, 1))
    bars.write_atomic(bars.bars_to_table(raw, {"complete": True}), path)
    df = bars.load(tmp_path, "XYZ")
    assert list(df.index) == [pd.Timestamp("2024-01-02T14:30Z"), pd.Timestamp("2024-01-02T14:31Z")]
    assert bars.read_meta(path)["complete"] is True
    jobs = bars.plan(tmp_path, ["XYZ"], "1Min", "all", date(2024, 1, 1), date(2024, 2, 1))
    assert [(j.symbol, j.month) for j in jobs] == [("XYZ", date(2024, 2, 1))]


def test_empty_month_is_written(tmp_path):
    path = bars.bar_path(tmp_path, "1Min", "all", "NEW", date(2016, 1, 1))
    bars.write_atomic(bars.bars_to_table([], {"complete": True}), path)
    assert bars.load(tmp_path, "NEW").empty
    assert bars.plan(tmp_path, ["NEW"], "1Min", "all", date(2016, 1, 1), date(2016, 1, 1)) == []


def test_check_symbol_counts_gaps():
    cal = pd.DataFrame({"date": [date(2024, 1, 2), date(2024, 1, 3)]})
    cal["open_ts"] = [pd.Timestamp(f"{d} 09:30", tz=bars.NY) for d in cal["date"]]
    cal["close_ts"] = [pd.Timestamp(f"{d} 16:00", tz=bars.NY) for d in cal["date"]]
    idx = pd.date_range("2024-01-02 09:30", periods=390, freq="min", tz=bars.NY).tz_convert("UTC")
    df = pd.DataFrame({"open": 1.0, "high": 2.0, "low": 1.0, "close": 1.5}, index=idx)
    out = bars.check_symbol(df, cal, "1Min")
    assert out["duplicates"] == 0 and out["bad_ohlc"] == 0
    assert out["missing_days"] == 0  # span ends at the last bar's day
    assert out["rth_coverage"] == 1.0
