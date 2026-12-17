"""Extension of the daily universe (append-only bookkeeping) and the security table's endings."""

from pathlib import Path

import numpy as np
import pandas as pd
import pytest

from trading_lab import market, reference

# --- extension bookkeeping -------------------------------------------------------------------

BARS_FOR = {"OLDA": 3, "DEAD": 2, "OTCA": 1, "LATE": 2}  # symbols the fake API has bars for


@pytest.fixture
def lab(tmp_path, monkeypatch):
    root = tmp_path / "bars" / "1Day" / "raw"
    root.mkdir(parents=True)
    (root / "universe.txt").write_text("AAA\nBBB\n")
    ca = pd.DataFrame({"type": ["cash_mergers", "name_changes", "worthless_removals"],
                       "id": ["1", "2", "3"], "process_date": ["2020-01-02"] * 3,
                       "acquiree_symbol": ["DEAD", None, None], "acquirer_symbol": ["AAA", None, None],
                       "old_symbol": [None, "OLDA", None], "new_symbol": [None, "BBB", None],
                       "symbol": [None, None, "123CVR456"]})
    (tmp_path / "corporate_actions").mkdir()
    ca.to_parquet(tmp_path / "corporate_actions" / "2020.parquet")
    (tmp_path / "alpaca").mkdir()
    pd.DataFrame({"symbol": ["OTCA", "OTCB", "AAA"], "exchange": ["OTC", "OTC", "NYSE"]}).to_parquet(
        tmp_path / "alpaca" / "assets.parquet")
    calls = []

    def fake_fetch(client, symbols, start, end, adjustment, feed):
        calls.append((tuple(symbols), start[:4]))
        rows = []
        for s in symbols:
            for k in range(BARS_FOR.get(s, 0)):
                rows.append({"symbol": s, "t": f"{start[:4]}-03-0{k + 1}T05:00:00Z", "o": 1.0, "h": 1.0, "l": 1.0,
                             "c": 1.0, "v": 100.0, "n": 1, "vw": 1.0})
        return rows

    monkeypatch.setattr(market, "_fetch_daily_batch", fake_fetch)
    return tmp_path, root, calls


def test_extension_is_append_only_and_remembers_empty(lab):
    data, root, calls = lab
    assert market.extension_candidates(data) == ["AAA", "BBB", "DEAD", "OLDA", "OTCA", "OTCB"]
    part = root / "year=2020" / "part-0000.parquet"
    market.write_atomic(market.pa.Table.from_pandas(pd.DataFrame(
        {"symbol": ["AAA"], "timestamp": [pd.Timestamp("2020-03-02", tz="UTC")], "open": [1.0], "high": [1.0],
         "low": [1.0], "close": [1.0], "volume": [5.0], "trade_count": [1], "vwap": [1.0]}),
        schema=market.DAILY_SCHEMA, preserve_index=False), part)
    part_bytes = part.read_bytes()

    assert market.extend_daily(None, data, 2020, 2021, batch_size=2) == 0
    ext1 = (root / "universe-ext01.txt").read_text()
    assert market.read_symbol_file(root / "universe-ext01.txt") == ["DEAD", "OLDA", "OTCA", "OTCB"]
    assert (root / "universe.txt").read_text() == "AAA\nBBB\n"
    assert part.read_bytes() == part_bytes
    assert sorted(p.name for p in (root / "year=2020").glob("ext01-*")) == ["ext01-0000.parquet", "ext01-0001.parquet"]
    assert (root / "no_bars.txt").read_text().split() == ["OTCB"]
    assert len(calls) == 4  # 2 batches x 2 years

    # Rerun: nothing new, the complete years are not asked again, the empty symbol not either.
    calls.clear()
    assert market.extend_daily(None, data, 2020, 2021, batch_size=2) == 0
    assert calls == []
    assert not (root / "universe-ext02.txt").exists()

    # A new candidate becomes a second extension; the first stays as it was.
    calls.clear()
    assert market.extend_daily(None, data, 2020, 2021, candidates=["DEAD", "LATE", "OTCB"]) == 0
    assert market.read_symbol_file(root / "universe-ext02.txt") == ["LATE"]
    assert (root / "universe-ext01.txt").read_text() == ext1
    assert {c[0] for c in calls} == {("LATE",)}

    df = market.load_daily(data)
    assert set(df["symbol"]) == {"AAA", "DEAD", "OLDA", "OTCA", "LATE"}
    assert not df.duplicated(["symbol", "timestamp"]).any()
    assert [p for p, _, _ in market.symbol_sets(data)] == ["part", "ext01", "ext02"]


# --- security table --------------------------------------------------------------------------

SESSIONS = pd.bdate_range("2020-01-01", periods=400)


def _bars(symbol, first, last, close=10.0, volume=1000.0):
    d = SESSIONS[first:last + 1]
    c = np.full(len(d), close) if np.isscalar(close) else close
    return pd.DataFrame({"symbol": symbol, "date": d, "close": c, "volume": volume})


def _ca(rows):
    return pd.DataFrame(rows).astype(object)


def test_security_endings_and_reused_tickers():
    end = len(SESSIONS) - 1
    rng = np.random.default_rng(0)
    shared = rng.uniform(5, 6, 101)
    bars = pd.concat([
        _bars("LIVE", 0, end),
        _bars("CASH", 0, 100),
        _bars("STK", 0, 120),
        _bars("OLDN", 0, 150),
        _bars("NEWN", 151, end),
        _bars("GONE", 0, 50),                          # worthless, found by CUSIP
        _bars("LOST", 0, 60, close=7.0),               # nothing known
        _bars("REUS", 0, 80), _bars("REUS", 300, end),  # gap of 219 sessions: new company
        _bars("MRGD", 0, 100), _bars("MRGD", 160, end),  # gap of 59 sessions after a merger
        _bars("HALT", 0, 100), _bars("HALT", 160, end),  # gap of 59 sessions, no evidence: one listing
        _bars("FILL", 0, 100), _bars("FILL", 101, 299, volume=0.0), _bars("FILL", 300, end),  # zero-volume filler
        _bars("ALIA", 0, 100, close=shared),           # same bars as CURR: renamed without a corporate action
        _bars("CURR", 0, 100, close=shared), _bars("CURR", 101, end),
    ], ignore_index=True)
    d = lambda i: SESSIONS[i].strftime("%Y-%m-%d")  # noqa: E731
    ca = _ca([
        {"type": "cash_mergers", "id": "c1", "effective_date": d(101), "acquiree_symbol": "CASH",
         "acquiree_cusip": "111111111", "acquirer_symbol": "LIVE", "rate": 12.5},
        {"type": "stock_and_cash_mergers", "id": "s1", "effective_date": d(121), "acquiree_symbol": "STK",
         "acquiree_rate": 1.0, "acquirer_symbol": "LIVE", "acquirer_rate": 0.5, "cash_rate": 2.0},
        {"type": "name_changes", "id": "n1", "process_date": d(151), "old_symbol": "OLDN", "new_symbol": "NEWN",
         "old_cusip": "222222222", "new_cusip": "222222222"},
        {"type": "cash_dividends", "id": "x1", "ex_date": d(10), "symbol": "GONE", "cusip": "333333333"},
        {"type": "worthless_removals", "id": "w1", "process_date": d(200), "symbol": "333CVR999",
         "cusip": "333333333"},
        {"type": "stock_mergers", "id": "s2", "effective_date": d(102), "acquiree_symbol": "MRGD",
         "acquiree_rate": 2.0, "acquirer_symbol": "LIVE", "acquirer_rate": 1.0},
    ])
    assets = pd.DataFrame({"symbol": ["LIVE", "REUS", "REUS_DELISTED"], "name": ["Live Inc", "New Co", "Old Co"],
                           "exchange": ["NYSE", "NASDAQ", "NASDAQ"], "status": ["active", "active", "inactive"]})
    sec = reference.build_securities(Path("/nonexistent"), bars=bars, ca=ca, assets=assets).set_index("sid")

    assert sec.loc["LIVE", "ending"] == "listed"
    assert sec.loc["LIVE", "names"] == "Live Inc"
    assert sec.loc["CASH", ["ending", "rate", "successor", "end_action_id"]].tolist() == ["cash_merger", 12.5, "LIVE", "c1"]
    assert sec.loc["STK", ["ending", "rate", "cash_rate"]].tolist() == ["stock_merger", 0.5, 2.0]
    assert sec.loc["OLDN", ["ending", "successor"]].tolist() == ["renamed", "NEWN"]
    assert sec.loc["OLDN", "cusips"] == "222222222"
    assert sec.loc["NEWN", "ending"] == "listed"
    assert sec.loc["GONE", "ending"] == "worthless"
    assert sec.loc["LOST", "ending"] == "to_otc_or_unknown"
    assert sec.loc["ALIA", ["ending", "end_action_type", "successor"]].tolist() == ["renamed", "same_bars", "CURR"]
    # Reused tickers: one sid per listing, named by the year of its first bar.
    assert {"REUS@2020", "REUS@2021", "MRGD@2020-01", "MRGD@2020-08"} <= set(sec.index)
    assert sec.loc["REUS@2020", "names"] == "Old Co" and sec.loc["REUS@2021", "names"] == "New Co"
    assert sec.loc["MRGD@2020-01", ["ending", "rate"]].tolist() == ["stock_merger", 0.5]
    assert sec.loc["HALT", ["n_bars", "ending"]].tolist() == [len(SESSIONS) - 59, "listed"]
    assert sec.loc[[s for s in sec.index if s.startswith("FILL")], "n_bars"].sum() == len(SESSIONS) - 199
    assert len([s for s in sec.index if s.startswith("FILL")]) == 2
    assert set(sec["ending"]) <= set(reference.ENDINGS)

    ev = pd.DataFrame({"symbol": ["REUS", "REUS", "LIVE"], "date": [SESSIONS[10], SESSIONS[350], SESSIONS[5]]})
    assert reference.sid_of(ev, sec.reset_index()).tolist() == ["REUS@2020", "REUS@2021", "LIVE"]


# --- hourly bars -------------------------------------------------------------------------------

def test_hourly_fetches_symbols_with_daily_bars_once(tmp_path, monkeypatch):
    daily = tmp_path / "bars" / "1Day" / "raw" / "year=2020"
    daily.mkdir(parents=True)
    pd.DataFrame({"symbol": ["AAA", "BBB"]}).to_parquet(daily / "part-0000.parquet")
    calls = []

    def fake_fetch(client, symbols, start, end, adjustment, feed, timeframe="1Day"):
        calls.append((tuple(symbols), start[:4], timeframe))
        return [{"symbol": s, "t": f"{start[:4]}-03-02T{h}:00:00Z", "o": 1.0, "h": 1.0, "l": 1.0, "c": 1.0, "v": 100.0,
                 "n": 1, "vw": 1.0} for s in symbols for h in ("09", "14")]

    monkeypatch.setattr(market, "_fetch_daily_batch", fake_fetch)
    assert market.download_hourly(None, tmp_path, 2020, 2021, workers=1) == 0
    assert sorted(calls) == [(("AAA", "BBB"), "2020", "1Hour"), (("AAA", "BBB"), "2021", "1Hour")]
    root = tmp_path / "bars" / "1Hour" / "raw"
    assert market.read_symbol_file(root / "universe.txt") == ["AAA", "BBB"]
    df = pd.read_parquet(root / "year=2020" / "part-0000.parquet")
    assert len(df) == 4 and list(df["symbol"].unique()) == ["AAA", "BBB"]
    assert market.download_hourly(None, tmp_path, 2020, 2021, workers=1) == 0
    assert len(calls) == 2  # both years are past: complete, not fetched again


# --- whole-market minute bars ------------------------------------------------------------------

class _FakeMinuteAPI:
    """Serves 1-minute bars symbol-major in pages of `page` bars, as Alpaca does."""

    def __init__(self, bars_by_symbol, page=3):
        self.settings = type("S", (), {"data_url": "http://x"})()
        self.bars, self.page, self.calls = bars_by_symbol, page, []

    def get(self, url, params):
        self.calls.append(dict(params))
        syms = params["symbols"].split(",")
        flat = [(s, b) for s in syms for b in self.bars.get(s, []) if params["start"] <= b["t"] <= params["end"]]
        k = int(params.get("page_token", 0))
        chunk = flat[k:k + self.page]
        out = {}
        for s, b in chunk:
            out.setdefault(s, []).append(b)
        out = dict(sorted(out.items(), reverse=True))  # page keys not in stream order, as the API does
        nxt = k + self.page
        return {"bars": out, "next_page_token": str(nxt) if nxt < len(flat) else None}


def _bar(t):
    return {"t": t, "o": 1.0, "h": 1.0, "l": 1.0, "c": 1.0, "v": 10.0, "n": 1, "vw": 1.0}


def test_minute_download_cuts_months_and_skips_held(tmp_path):
    from datetime import date
    from trading_lab import bars as bars_mod
    daily = tmp_path / "bars" / "1Day" / "raw" / "year=2020"
    daily.mkdir(parents=True)
    pd.DataFrame({"symbol": ["AAA", "BBB", "CCC"]}).to_parquet(daily / "part-0000.parquet")
    times = ["2020-01-02T14:30:00Z", "2020-01-31T23:59:00Z", "2020-02-03T09:00:00Z", "2020-03-02T14:00:00Z",
             "2020-12-31T20:00:00Z"]
    # 2020-01-31T23:59Z is 18:59 in New York: January. 2021-01-01T00:30Z is 19:30 on Dec 31 in New York.
    api = _FakeMinuteAPI({"AAA": [_bar(t) for t in times], "BBB": [_bar(t) for t in times + ["2021-01-01T00:30:00Z"]],
                          "CCC": [_bar(t) for t in times]})
    # CCC holds a complete February: it misses January, so it stays in the batch request and February is
    # not rewritten. DDD holds a complete January: it gets a request of its own from February on.
    api.bars["DDD"] = [_bar(t) for t in times]
    pd.DataFrame({"symbol": ["AAA", "BBB", "CCC", "DDD"]}).to_parquet(daily / "part-0000.parquet")
    feb = bars_mod.bar_path(tmp_path, "1Min", "raw", "CCC", date(2020, 2, 1))
    bars_mod.write_atomic(bars_mod.bars_to_table([_bar("2020-02-03T09:00:00Z")] * 1,
                                                 {"complete": True, "rows": 1, "mark": "old"}), feb)
    jan_d = bars_mod.bar_path(tmp_path, "1Min", "raw", "DDD", date(2020, 1, 1))
    bars_mod.write_atomic(bars_mod.bars_to_table([_bar("2020-01-02T14:30:00Z")],
                                                 {"complete": True, "rows": 1, "mark": "old"}), jan_d)
    assert market.download_minute(api, tmp_path, 2020, 2020, workers=1, batch_size=50) == 0
    batch_calls = [c for c in api.calls if c["symbols"] == "AAA,BBB,CCC"]
    assert batch_calls and all("DDD" not in c["symbols"] for c in batch_calls)
    ddd = [c for c in api.calls if "DDD" in c["symbols"]]
    assert ddd[0]["symbols"] == "DDD" and ddd[0]["start"].startswith("2020-02-01")
    assert bars_mod.read_meta(jan_d)["mark"] == "old"
    for sym in ("AAA", "BBB", "CCC", "DDD"):
        files = sorted(p.name for p in (tmp_path / "bars/1Min/raw" / sym).glob("*.parquet"))
        assert files == ["2020-01.parquet", "2020-02.parquet", "2020-03.parquet", "2020-12.parquet"], (sym, files)
    jan = pd.read_parquet(bars_mod.bar_path(tmp_path, "1Min", "raw", "AAA", date(2020, 1, 1)))
    assert len(jan) == 2
    dec = pd.read_parquet(bars_mod.bar_path(tmp_path, "1Min", "raw", "BBB", date(2020, 12, 1)))
    assert len(dec) == 2  # the 00:30Z bar of Jan 1 is still Dec 31 in New York
    assert bars_mod.read_meta(feb)["mark"] == "old"
    assert bars_mod.read_meta(bars_mod.bar_path(tmp_path, "1Min", "raw", "AAA", date(2020, 3, 1)))["complete"]
    assert (tmp_path / "bars/1Min/market/done-2020.txt").read_text().split() == ["0"]
    n = len(api.calls)
    assert market.download_minute(api, tmp_path, 2020, 2020, workers=1) == 0
    assert len(api.calls) == n  # the batch-year is done: nothing asked again


def test_minute_writer_refuses_a_stream_that_is_not_symbol_major(tmp_path):
    from datetime import datetime, timezone
    w = market._MonthWriter(tmp_path, 2020, datetime(2030, 1, 1, tzinfo=timezone.utc), {}, "sip")
    # keys of one page in any order; a symbol continued on the next page stays open
    w.add_page({"BBB": [_bar("2020-01-02T14:30:00Z")], "AAA": [_bar("2020-01-02T14:30:00Z")]})
    w.add_page({"BBB": [_bar("2020-02-03T14:30:00Z")], "CCC": [_bar("2020-01-02T14:30:00Z")]})
    with pytest.raises(RuntimeError):   # AAA was closed when a page came without it
        w.add_page({"AAA": [_bar("2020-01-03T14:30:00Z")]})


# --- nightly update (layer 3) ------------------------------------------------------------------

def test_minute_window_rewrites_open_months_keeps_complete_ones(tmp_path):
    from datetime import date, datetime, timezone
    from trading_lab import bars as bars_mod
    p = lambda s, m: bars_mod.bar_path(tmp_path, "1Min", "raw", s, m)
    bars_mod.write_atomic(bars_mod.bars_to_table([_bar("2020-01-02T14:30:00Z")], {"complete": True, "mark": "old"}),
                          p("AAA", date(2020, 1, 1)))
    bars_mod.write_atomic(bars_mod.bars_to_table([_bar("2020-02-03T14:30:00Z")], {"complete": False, "mark": "old"}),
                          p("AAA", date(2020, 2, 1)))
    times = ["2019-12-30T15:00:00Z", "2020-01-02T14:30:00Z", "2020-01-03T14:30:00Z", "2020-02-03T14:30:00Z",
             "2020-02-04T14:30:00Z", "2020-02-20T14:30:00Z"]
    api = _FakeMinuteAPI({"AAA": [_bar(t) for t in times], "BBB": [_bar(t) for t in times]})
    stop = datetime(2020, 2, 15, tzinfo=timezone.utc)
    start = market.month_window(date(2019, 12, 1))[0]
    assert market.fetch_minute_window(api, tmp_path, ["AAA", "BBB"], start, stop, workers=1) == 0
    assert {c["start"][:4] for c in api.calls} == {"2019", "2020"}       # one stream per year
    assert bars_mod.read_meta(p("AAA", date(2020, 1, 1)))["mark"] == "old"  # complete: kept
    feb = pd.read_parquet(p("AAA", date(2020, 2, 1)))
    assert len(feb) == 2 and "mark" not in bars_mod.read_meta(p("AAA", date(2020, 2, 1)))  # open: rewritten to stop
    assert not bars_mod.read_meta(p("BBB", date(2020, 2, 1)))["complete"]
    assert bars_mod.read_meta(p("BBB", date(2020, 1, 1)))["complete"]
    assert bars_mod.read_meta(p("BBB", date(2019, 12, 1)))["complete"]


def test_minute_window_merges_from_inside_a_month_and_finishes_ended_months(tmp_path):
    from datetime import date, datetime, timezone
    from trading_lab import bars as bars_mod
    p = lambda s, m: bars_mod.bar_path(tmp_path, "1Min", "raw", s, m)
    # last night's files: AAA January up to Jan 30 (open), BBB January (open, no bar after that)
    bars_mod.write_atomic(bars_mod.bars_to_table([_bar("2020-01-02T14:30:00Z"), _bar("2020-01-30T14:30:00Z")],
                                                 {"complete": False}), p("AAA", date(2020, 1, 1)))
    bars_mod.write_atomic(bars_mod.bars_to_table([_bar("2020-01-02T14:30:00Z")], {"complete": False}),
                          p("BBB", date(2020, 1, 1)))
    api = _FakeMinuteAPI({"AAA": [_bar(t) for t in ["2020-01-02T14:30:00Z", "2020-01-30T14:30:00Z",
                                                     "2020-01-31T14:30:00Z", "2020-02-03T14:30:00Z"]],
                          "BBB": [_bar("2020-01-02T14:30:00Z")]})
    since = datetime(2020, 1, 31, 2, 0, tzinfo=timezone.utc)
    stop = datetime(2020, 2, 4, 2, 0, tzinfo=timezone.utc)
    assert market.fetch_minute_window(api, tmp_path, ["AAA", "BBB"], since, stop, workers=1, merge=True) == 0
    assert all(c["start"] == "2020-01-31T02:00:00Z" for c in api.calls)    # only what is missing is asked
    jan = pd.read_parquet(p("AAA", date(2020, 1, 1)))
    assert len(jan) == 3                                                    # two kept + one new
    m = bars_mod.read_meta(p("AAA", date(2020, 1, 1)))
    assert m["complete"] and m["rows"] == 3
    assert len(pd.read_parquet(p("AAA", date(2020, 2, 1)))) == 1
    assert not bars_mod.read_meta(p("AAA", date(2020, 2, 1)))["complete"]
    assert bars_mod.read_meta(p("BBB", date(2020, 1, 1)))["complete"]      # ended, no new bar: marked complete
    with pytest.raises(ValueError):
        market.fetch_minute_window(api, tmp_path, ["AAA"], since, stop, workers=1)   # mid-month needs merge


def test_daily_update_merges_the_missing_days_into_year_files(tmp_path, monkeypatch):
    from datetime import datetime, timezone
    from trading_lab import bars as bars_mod
    root = tmp_path / "bars" / "1Day" / "raw"
    (root / "year=2020").mkdir(parents=True)
    (root / "universe.txt").write_text("AAA\nBBB\nDEAD\n")
    d = lambda day, sym, c: {"symbol": sym, "timestamp": pd.Timestamp(f"2020-03-{day:02d}T05:00:00Z"), "open": c,
                             "high": c, "low": c, "close": c, "volume": 1.0, "trade_count": 1, "vwap": c}
    old = pd.DataFrame([d(2, "AAA", 1.0), d(3, "AAA", 1.5), d(2, "BBB", 2.0), d(2, "DEAD", 9.0)])
    t = pa_table = __import__("pyarrow").Table.from_pandas(old, schema=market.DAILY_SCHEMA, preserve_index=False)
    bars_mod.write_atomic(t.replace_schema_metadata({bars_mod.META_KEY: b'{"complete": false}'}),
                          root / "year=2020" / "part-0000.parquet")
    calls = []

    def fake_fetch(client, symbols, start, end, adjustment, feed, timeframe="1Day"):
        calls.append((tuple(symbols), start))
        return [{"symbol": s, "t": f"2020-03-0{k}T05:00:00Z", "o": 3.0, "h": 3.0, "l": 3.0, "c": 3.0, "v": 5.0,
                 "n": 1, "vw": 3.0} for s in symbols for k in (3, 4)]
    monkeypatch.setattr(market, "_fetch_daily_batch", fake_fetch)
    since = datetime(2020, 3, 4, 2, 0, tzinfo=timezone.utc)    # evening of Mar 3 in New York
    stop = datetime(2020, 3, 5, 2, 0, tzinfo=timezone.utc)
    assert market.update_daily(None, tmp_path, ["AAA", "BBB", "NEWX"], since, stop, workers=1) == 0
    assert calls == [(("AAA", "BBB"), "2020-03-03T05:00:00Z")]             # from the New York day of `since`
    df = pd.read_parquet(root / "year=2020" / "part-0000.parquet")
    got = {(r.symbol, r.timestamp.day): r.close for r in df.itertuples()}
    assert got == {("AAA", 2): 1.0, ("AAA", 3): 3.0, ("AAA", 4): 3.0, ("BBB", 2): 2.0, ("BBB", 3): 3.0,
                   ("BBB", 4): 3.0, ("DEAD", 2): 9.0}
    assert bars_mod.read_meta(root / "year=2020" / "part-0000.parquet")["through"] == stop.isoformat()


def test_nightly_fetches_only_since_its_last_run_and_new_symbols_once(tmp_path, monkeypatch):
    from datetime import date, datetime, timedelta, timezone
    (tmp_path / "alpaca").mkdir()
    assets = pd.DataFrame({"symbol": ["AAA", "NEW"], "status": ["active"] * 2, "exchange": ["NYSE"] * 2})

    def snap(client, data_dir):
        assets.to_parquet(data_dir / "alpaca" / "assets.parquet")
        return assets
    monkeypatch.setattr(market, "snapshot_assets", snap)
    corp = []
    monkeypatch.setattr(market, "download_corporate_actions", lambda c, d, y: corp.append(("all", y)) or 0)
    monkeypatch.setattr(market, "update_corporate_actions", lambda c, d, since: corp.append(("since", since)) or 0)
    monkeypatch.setattr(market, "add_new_listings", lambda *a, **k: 0)
    monkeypatch.setattr(market, "live_symbols", lambda d, a: ["AAA", "NEW"])
    monkeypatch.setattr(market, "minute_symbols", lambda d: ["AAA"])
    daily, minute = [], []
    monkeypatch.setattr(market, "update_daily", lambda c, d, syms, since, stop, *a, **k: daily.append((since, stop)) or 0)
    monkeypatch.setattr(market, "fetch_minute_window",
                        lambda c, d, syms, start, stop, *a, **k: minute.append((tuple(syms), start, stop, k.get("merge", False))) or 0)
    assert market.nightly_update(None, tmp_path) == 0
    (new, h_start, h_stop, h_merge), (rest, start, stop, merge) = minute
    assert new == ("NEW",) and h_start == market.month_window(date(2016, 1, 1))[0] and h_stop == stop and not h_merge
    assert rest == ("AAA",) and merge and start <= datetime.now(timezone.utc) - timedelta(days=28)
    assert (tmp_path / "alpaca" / "assets" / f"{date.today().isoformat()}.parquet").exists()
    assert market.read_symbol_file(tmp_path / "bars/1Min/market/added.txt") == ["NEW"]
    minute.clear(); daily.clear()
    assert market.nightly_update(None, tmp_path) == 0
    assert len(minute) == 1 and minute[0][0] == ("AAA", "NEW") and minute[0][1] == stop   # from the last run's end
    assert daily[0][0] == stop
    assert corp == [("all", date.today().year - 1), ("since", date.today())]
    import json
    st = json.loads((tmp_path / "bars/1Min/market/nightly.json").read_text())
    assert st["covers_from"] == start.isoformat()


def test_minute_download_stops_where_the_nightly_coverage_starts(tmp_path):
    import json
    from datetime import date
    from trading_lab import bars as bars_mod
    daily = tmp_path / "bars" / "1Day" / "raw" / "year=2020"
    daily.mkdir(parents=True)
    pd.DataFrame({"symbol": ["AAA"]}).to_parquet(daily / "part-0000.parquet")
    root = tmp_path / "bars/1Min/market"
    root.mkdir(parents=True)
    covers = market.month_window(date(2020, 11, 1))[0]
    (root / "nightly.json").write_text(json.dumps({"covers_from": covers.isoformat()}))
    api = _FakeMinuteAPI({"AAA": [_bar(t) for t in ["2020-01-02T14:30:00Z", "2020-10-30T14:30:00Z",
                                                     "2020-11-02T14:30:00Z", "2020-12-01T14:30:00Z"]]})
    assert market.download_minute(api, tmp_path, 2020, workers=1) == 0
    assert all(c["end"] < covers.isoformat().replace("+00:00", "Z") for c in api.calls)
    files = sorted(f.name for f in (tmp_path / "bars/1Min/raw/AAA").glob("*.parquet"))
    assert files == ["2020-01.parquet", "2020-10.parquet"]
    assert bars_mod.read_meta(tmp_path / "bars/1Min/raw/AAA/2020-10.parquet")["complete"]
    assert (root / "done-2020.txt").read_text().split() == ["0"]   # the rest is the nightly's
    n = len(api.calls)
    assert market.download_minute(api, tmp_path, 2020, workers=1) == 0 and len(api.calls) == n


def test_corporate_actions_update_asks_from_the_last_run_and_merges_by_id(tmp_path, monkeypatch):
    from datetime import date
    out = tmp_path / "corporate_actions"
    out.mkdir()
    pd.DataFrame({"type": ["cash_dividends"] * 2, "id": ["a", "b"], "rate": [1.0, 2.0]}).to_parquet(out / f"{date.today().year}.parquet")
    asked = []

    def fake(client, start, end):
        asked.append((start, end))
        return pd.DataFrame({"type": ["cash_dividends"] * 2, "id": ["b", "c"], "rate": [2.5, 3.0]})
    monkeypatch.setattr(market, "_fetch_corporate_actions", fake)
    since = date(date.today().year, 6, 20)
    assert market.update_corporate_actions(None, tmp_path, since) == 0
    assert asked == [(date(since.year, 6, 6).isoformat(), f"{since.year}-12-31")]
    df = pd.read_parquet(out / f"{since.year}.parquet").set_index("id")
    assert df["rate"].to_dict() == {"a": 1.0, "b": 2.5, "c": 3.0}
