"""BarFeed merge logic with a mocked client: SIP before the 16-minute cut, IEX after, no open minute."""

from __future__ import annotations

import pandas as pd
import pyarrow.parquet as pq

from trading_lab import bars as B
from trading_lab.live import feed as F

NY = "America/New_York"
DAY = pd.Timestamp("2026-12-08")


def ts(hhmm: str, day=DAY) -> pd.Timestamp:
    return pd.Timestamp(f"{day.date()} {hhmm}", tz=NY).tz_convert("UTC")


class MockClient:
    """SIP: price 100 + minute index, volume 1000. IEX: price + 0.01, volume 20, no bar at 10:20.
    Refuses SIP newer than 15 minutes, like the free plan."""

    def __init__(self, now):
        self.now = now
        self.requests = []

    def calendar(self, start, end):
        days = pd.bdate_range(start, end)
        return [{"date": d.date().isoformat(), "open": "09:30", "close": "16:00"} for d in days]

    def stock_bars(self, symbol, timeframe, start, end, adjustment="raw", feed="sip"):
        a, b = pd.Timestamp(start), pd.Timestamp(end)
        self.requests.append((feed, a, b))
        if feed == "sip":
            assert b <= self.now - pd.Timedelta(minutes=15), "SIP inside the embargo"
        t = a.ceil("min")
        while t <= b:
            ny = t.tz_convert(NY)
            m = ny.hour * 60 + ny.minute - 570
            if 0 <= m < 390 and not (feed == "iex" and (ny.hour, ny.minute) == (10, 20)):
                px = 100.0 + m + (0.01 if feed == "iex" else 0.0)
                yield {"t": t.isoformat(), "o": px, "h": px + 0.05, "l": px - 0.05, "c": px,
                       "v": 20.0 if feed == "iex" else 1000.0, "n": 3, "vw": px}
            t += pd.Timedelta(minutes=1)


def make_feed(tmp_path, now):
    client = MockClient(now)
    return client, F.BarFeed(client, ["SPY"], tmp_path / "data", lookback_days=5, out_dir=tmp_path / "out")


def test_merge_sip_then_iex(tmp_path):
    now = ts("10:30:04")
    client, feed = make_feed(tmp_path, now)
    df = feed.update(now)["SPY"]
    cut = ts("10:14")
    assert feed.sip_until["SPY"] == cut
    # every minute before the cut from SIP, after it from IEX (+0.01), and no bar for the open 10:30 minute
    sip_part = df[df.index < cut]
    iex_part = df[df.index >= cut]
    assert len(sip_part) == 44 and (sip_part["close"] % 1 == 0).all()
    assert ((iex_part["close"] * 100).round() % 100 == 1).all()
    assert iex_part.index.max() == ts("10:29")
    assert ts("10:20") not in df.index            # no IEX trade -> no bar (the engine carries the price)
    # IEX volume scaled by the SIP/IEX ratio on the minutes both have (50x)
    assert feed.ratio["SPY"] == 50.0
    assert (iex_part["volume"] == 1000.0).all()
    # history: the previous sessions are there, and the session grid carries 10:20
    s = feed.session("SPY")
    assert s.dates[-1] == DAY and len(s.dates) == 6
    i = 50  # 10:20 bar
    assert not s.exists[-1, i] and s.price[-1, i] == s.close[-1, i - 1]
    # written for the dashboard, readable in the bars.load format
    out = pq.read_table(tmp_path / "out" / "SPY" / "2026-12-08.parquet").to_pandas()
    assert list(out.columns) == B.SCHEMA.names and len(out) == len(df)


def test_incremental_updates(tmp_path):
    now = ts("10:30:04")
    client, feed = make_feed(tmp_path, now)
    feed.update(now)
    client.requests.clear()
    now2 = ts("10:31:04")
    client.now = now2
    df = feed.update(now2)["SPY"]
    sip = [r for r in client.requests if r[0] == "sip"]
    assert len(sip) == 1 and sip[0][1] == ts("10:14")   # only the new SIP minute
    assert feed.sip_until["SPY"] == ts("10:15")
    assert df.loc[ts("10:14"), "close"] == 100.0 + 44     # 10:14 now from SIP
    assert df.index.max() == ts("10:30")
    assert not df.index.duplicated().any() and df.index.is_monotonic_increasing


def test_merge_bars_unit():
    idx = pd.date_range("2026-12-08 15:00", periods=6, freq="1min", tz="UTC", name="timestamp")
    sip = pd.DataFrame({"open": 1.0, "high": 1.0, "low": 1.0, "close": 1.0, "volume": 100.0,
                        "trade_count": 1, "vwap": 1.0}, index=idx[:4])
    iex = pd.DataFrame({"open": 2.0, "high": 2.0, "low": 2.0, "close": 2.0, "volume": 2.0,
                        "trade_count": 1, "vwap": 2.0}, index=idx)
    out = F.merge_bars(sip, iex, idx[3], now=idx[5] + pd.Timedelta(seconds=30), ratio=10.0)
    assert list(out["close"]) == [1, 1, 1, 2, 2]          # 15:05 is still open: dropped
    assert list(out["volume"]) == [100, 100, 100, 20, 20]
    r, n = F.volume_ratio(sip, iex)   # 15:00 UTC = 10:00 New York in December: regular minutes
    assert (r, n) == (50.0, 4)
