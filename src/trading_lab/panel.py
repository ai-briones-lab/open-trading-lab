"""Adjusted daily panel of S&P 500 members (past and present) and of ETFs, built from RAW daily bars
and our own corporate actions.

Files (under `<data>/derived/daily/`):
    sp500.parquet   every company that was an S&P 500 member at any time since 2016-01-01, all its bars
    etf.parquet     the ETFs in `ETFS`
    endings.csv     how each sid whose bars stop early was judged (delist_ret), for review
    mapping.csv     membership ticker spell -> sid, with coverage (how the members were found)
    _src/raw.parquet, _src/all.parquet   Alpaca daily bars as fetched (raw / adjustment=all), one request
                                         per symbol; `_src/<adj>.none.txt` lists symbols Alpaca has nothing for

Schema, one row per (sid, date), sorted by sid then date:
    date (New York session date), sid, symbol, open high low close volume (raw),
    adj_open adj_high adj_low adj_close (splits + cash dividends, back-adjusted: last row == raw),
    ret (adj close-to-close, NaN on a sid's first row), dollar_volume (raw close * volume),
    in_index (S&P 500 member that day), delist_ret (NaN except the last row of a sid that stops early).

Rebuild: `fetch_sources(client, data_dir)` (Alpaca, a few minutes, only symbols not yet fetched), then
`build_sp500(data_dir)` and `build_etf(data_dir)` (seconds, offline). Read with `load(data_dir, "sp500")`.
Check against Alpaca's own adjustment with `compare_with_alpaca(data_dir, "sp500")`.
"""

from __future__ import annotations

import logging
import re
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from pathlib import Path

import numpy as np
import pandas as pd

from .alpaca import AlpacaClient
from .bars import NY, RECENT_EMBARGO, _RENAME
from .market import load_corporate_actions, load_daily

log = logging.getLogger(__name__)

START = "2016-01-01"

ETFS = ("SPY QQQ IWM DIA TLT IEF SHY BIL AGG LQD HYG TIP GLD SLV DBC USO EFA EEM VEA VWO VNQ VTI VT "
        "XLK XLF XLE XLV XLI XLY XLP XLU XLB XLRE XLC MTUM VLUE QUAL USMV SPLV UUP").split()

# A ticker whose bars have a gap longer than this many sessions is treated as two listings
# (a reused ticker: Q, SN, DOW, EXE...), unless it is in SAME_LISTING_GAPS.
GAP_SESSIONS = 40
# Same company across the gap: SMCI was delisted from Nasdaq 2018-08 and relisted 2020-01.
SAME_LISTING_GAPS = {"SMCI"}

# Membership tickers that, before a date, named a company Alpaca keeps under another ticker or
# entity (the membership file uses the later ticker). Member days of TICKER before DATE are taken
# from request SYMBOL as of ASOF. Found from spells the automatic mapping covered poorly.
MANUAL_BEFORE = {
    "AABA": ("2017-06-19", "YHOO", "2017-01-03"),  # Yahoo -> Altaba
    "CCEP": ("2016-05-31", "CCE", "2016-01-04"),   # Coca-Cola Enterprises (acquired by CCEP)
    "KDP": ("2018-07-10", "DPS", "2018-01-02"),    # Dr Pepper Snapple -> Keurig Dr Pepper
    "WYND": ("2018-06-01", "WYN", "2018-01-02"),   # Wyndham Worldwide -> Wyndham Destinations
    "APTV": ("2017-12-05", "DLPH", "2017-06-01"),  # Delphi Automotive -> Aptiv
    "ARNC": ("2016-11-01", "AA", "2016-06-01"),    # Alcoa Inc -> Arconic
    "BHGE": ("2017-07-05", "BHI", "2017-01-03"),   # Baker Hughes Inc -> BHGE
    "FTI": ("2017-01-17", "FTI", "2016-06-01"),    # FMC Technologies -> TechnipFMC
    "IR": ("2020-03-02", "IR", "2016-06-01"),      # Ingersoll-Rand plc (now TT) until Gardner Denver took IR
    "XL": ("2016-07-26", "XL", "2016-03-01"),      # XL Group Ltd -> XL Group plc
    "UAA": ("2016-04-08", "UA", "2016-01-04"),     # Under Armour before the class C split
}

# Distributions missing from Alpaca's corporate actions (or booked under a ticker the listing's
# timeline does not show), added by hand: (ticker or listing name, ex_date, kind, value, why).
MANUAL_EVENTS = [
    # XLF holders received XLRE shares; the value is the price drop not explained by the market
    # (SPY flat that day) less the 0.139 cash dividend recorded for the same day. Approximate.
    ("XLF", "2016-09-19", "cash", 4.18, "manual: XLRE distribution"),
    ("KDP", "2018-07-10", "cash", 103.75, "manual: special dividend of the Keurig merger"),
    ("GEN", "2020-02-03", "cash", 12.00, "manual: NortonLifeLock special dividend"),
    # Under Armour class C (UA) was paid as a share dividend: the UA series, which carries the
    # pre-split history, halves that day.
    ("UA", "2016-04-08", "split", 2.0, "manual: class C share dividend"),
]
# Spin-off days with no usable record (raw price drop not adjusted): (listing name, date, why).
# They get the fallback return described above.
MANUAL_FALLBACK = [
    ("APTV", "2017-12-05", "manual: Delphi Technologies spin-off, not in the corporate actions"),
    ("FTI", "2021-02-16", "manual: Technip Energies spin-off, not in the corporate actions"),
]
# Endings decided by hand: sid -> (delist_ret, reason).
MANUAL_DELIST = {
    "CHK": (-1.0, "manual: Chesapeake chapter 11 (2020-06), old shares cancelled; the new shares are listing EXE"),
    "SBNY": (-1.0, "manual: bank seized by the FDIC on 2023-03-12, shareholders wiped out"),
    "AABA": (0.0, "manual: liquidating fund, holders were paid out in cash (first $51.50 on 2019-10-04)"),
}
# A split record is believed only if the raw price moved at least 3/4 of the way (in logs) to what the
# split implies; Alpaca books many spin-offs as "splits" (ARNC 1:4 on 2020-04-01, UTX 1:2 on
# 2020-04-03, AIV 9.295:1 on 2020-12-15). Such a day, and a spin-off whose value would make the
# adjusted return exceed FALLBACK_LIMIT, gets the return of Alpaca's adjusted bars if that is within
# the limit, else SPY's return that day; each is listed in fixes_<panel>.parquet.
FALLBACK_LIMIT = 0.25

PANEL_COLUMNS = ["date", "sid", "symbol", "open", "high", "low", "close", "volume",
                 "adj_open", "adj_high", "adj_low", "adj_close", "ret", "dollar_volume", "in_index", "delist_ret"]


def daily_dir(data_dir: Path) -> Path:
    return Path(data_dir) / "derived" / "daily"


def _src_path(data_dir: Path, adjustment: str) -> Path:
    return daily_dir(data_dir) / "_src" / f"{adjustment}.parquet"


def _write(df: pd.DataFrame, path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    if path.suffix == ".csv":
        df.to_csv(tmp, index=False)
    else:
        df.to_parquet(tmp, index=False)
    tmp.replace(path)


# --- fetching -------------------------------------------------------------------------------
#
# Alpaca maps a requested symbol to a company with `asof` (a date at which the symbol named that
# company) and returns the company's whole history, also under its later tickers: FB as of
# 2020-01-01 gives Facebook/Meta 2016->today, Q as of 2017-06-01 gives Quintiles/IQVIA. Without
# `asof` the answer depends on the ticker's later use (FB without asof mixes Facebook with a 2025
# newcomer). So every membership spell is fetched as of a date inside the spell. A request is keyed
# `SYMBOL` (no asof) or `SYMBOL:YYYY-MM-DD`.

def req_key(symbol: str, asof: str | None = None) -> str:
    return symbol if not asof else f"{symbol}:{asof}"


def _to_frame(rows: list[dict]) -> pd.DataFrame:
    cols = ["req", "date", "open", "high", "low", "close", "volume", "trade_count", "vwap"]
    if not rows:
        return pd.DataFrame(columns=cols)
    df = pd.DataFrame(rows).rename(columns=_RENAME)
    ts = pd.to_datetime(df.pop("timestamp"), utc=True)
    # Daily bars are stamped at midnight New York time: the New York date is the session.
    df["date"] = ts.dt.tz_convert(NY).dt.tz_localize(None).dt.normalize().astype("datetime64[ns]")
    return df.reindex(columns=cols)


def _get_bars(client: AlpacaClient, key: str, adjustment: str, end: str) -> pd.DataFrame:
    symbol, _, asof = key.partition(":")
    params = {"symbols": symbol, "timeframe": "1Day", "start": START + "T00:00:00Z", "end": end,
              "adjustment": adjustment, "feed": "sip", "limit": 10000, "sort": "asc"}
    if asof:
        params["asof"] = asof
    url = f"{client.settings.data_url}/v2/stocks/bars"
    rows = []
    while True:
        body = client.get(url, params)
        rows += (body.get("bars") or {}).get(symbol) or []
        if not body.get("next_page_token"):
            break
        params["page_token"] = body["next_page_token"]
    for r in rows:
        r["req"] = key
    return _to_frame(rows)


def load_src(data_dir: Path, adjustment: str = "raw", columns: list[str] | None = None) -> pd.DataFrame:
    path = _src_path(data_dir, adjustment)
    return pd.read_parquet(path, columns=columns) if path.exists() else _to_frame([]).reindex(columns=columns)


def fetch_daily(client: AlpacaClient, data_dir: Path, keys: list[str], adjustment: str = "raw",
                refresh: bool = False, workers: int = 3) -> pd.DataFrame:
    """Daily bars for request keys (see `req_key`) from START to now, into `_src/<adjustment>.parquet`.

    One symbol per request: multi-symbol requests over ten years were seen to drop whole symbols
    (BK, DOW) and the tails of others. Keys already fetched (with or without bars) are skipped unless
    `refresh`; keys without bars are listed in `_src/<adjustment>.none.txt`. Returns the whole file.
    """
    path = _src_path(data_dir, adjustment)
    none_path = path.with_suffix(".none.txt")
    have = load_src(data_dir, adjustment) if not refresh else _to_frame([])
    old_none = set(none_path.read_text().split()) if none_path.exists() and not refresh else set()
    todo = sorted(set(keys) - old_none - set(have["req"]))
    if not todo:
        return have
    end = (datetime.now(timezone.utc) - RECENT_EMBARGO).replace(microsecond=0).isoformat().replace("+00:00", "Z")
    log.info("fetch %s daily: %d requests", adjustment, len(todo))
    with ThreadPoolExecutor(max_workers=workers) as pool:
        new = pd.concat(list(pool.map(lambda k: _get_bars(client, k, adjustment, end), todo)), ignore_index=True)
    empty = set(todo) - set(new["req"])
    have = pd.concat([have, new], ignore_index=True) if len(have) else new
    have = have.drop_duplicates(["req", "date"], keep="last").sort_values(["req", "date"], ignore_index=True)
    _write(have, path)
    none_path.write_text("".join(s + "\n" for s in sorted(old_none | empty)))
    log.info("fetch %s daily: %d rows, %d requests without bars", adjustment, len(new), len(empty))
    return have


def membership(data_dir: Path) -> pd.DataFrame:
    """(date, ticker) snapshots from the last one on or before START: tickers as they were then."""
    m = pd.read_parquet(Path(data_dir) / "external" / "sp500_constituents" / "membership.parquet")
    m["date"] = m["date"].astype("datetime64[ns]")
    snaps = np.sort(m["date"].unique())
    first = snaps[snaps <= np.datetime64(START)].max()
    return m[m["date"] >= first]


def _name_changes(ca: pd.DataFrame) -> pd.DataFrame:
    nc = ca[ca["type"] == "name_changes"][["process_date", "old_symbol", "new_symbol"]].copy()
    nc["date"] = pd.to_datetime(nc["process_date"]).astype("datetime64[ns]")
    return nc.sort_values("date", ignore_index=True)


def member_spells(data_dir: Path, calendar: pd.DatetimeIndex, max_gap: int = 5) -> pd.DataFrame:
    """(ticker, spell, date) for every session a ticker was a member; a spell is a run of membership
    (breaks of more than `max_gap` sessions start a new one). After the last snapshot the last
    membership is carried forward."""
    m = membership(data_dir)
    snaps = np.sort(m["date"].unique())
    sess = calendar[calendar >= pd.Timestamp(START)]
    snap_of = snaps[np.searchsorted(snaps, sess.values, side="right") - 1]
    daily = pd.DataFrame({"date": sess, "snap": snap_of}).merge(m.rename(columns={"date": "snap"}), on="snap")
    daily = daily.drop(columns="snap").sort_values(["ticker", "date"], ignore_index=True)
    daily["asof"] = None
    for t, (until, sym, asof) in MANUAL_BEFORE.items():
        mask = (daily["ticker"] == t) & (daily["date"] < pd.Timestamp(until))
        daily.loc[mask, "ticker"] = sym
        daily.loc[mask, "asof"] = asof
    daily = daily.sort_values(["ticker", "date"], ignore_index=True)
    pos = daily["date"].map(pd.Series(np.arange(len(calendar)), index=calendar))
    brk = ((daily["ticker"] != daily["ticker"].shift()) | (pos.diff() > max_gap)
           | (daily["asof"].fillna("") != daily["asof"].shift().fillna("")))
    daily["spell"] = brk.cumsum()
    return daily


def _calendar(data_dir: Path) -> pd.DatetimeIndex:
    src = load_src(data_dir, "raw", ["req", "date"])
    spy = src.loc[src["req"] == "SPY", "date"]
    if spy.empty:
        spy = load_daily(Path(data_dir), symbols=["SPY"])["timestamp"].dt.tz_convert(NY).dt.tz_localize(None).dt.normalize()
    return pd.DatetimeIndex(sorted(spy.unique()))


def fetch_sources(client: AlpacaClient, data_dir: Path, adjustments: tuple[str, ...] = ("raw", "all")) -> None:
    """Fetch what the panels need, raw (input) and adjustment=all (for the check): ETFs and name
    candidates without asof, each membership spell as of its last and, where that does not cover the
    spell, its first session. A few minutes; only what is not on disk yet."""
    data_dir = Path(data_dir)
    ca = load_corporate_actions(data_dir)
    nc = _name_changes(ca)
    m = membership(data_dir)
    names = set(m["ticker"]) | set(ETFS)
    for _ in range(6):  # later tickers of members: used to name companies
        names |= set(nc.loc[nc["old_symbol"].isin(names), "new_symbol"])
    so = ca[(ca["type"] == "spin_offs") & ca["source_symbol"].isin(names)]
    names |= {str(s).removesuffix(".WI") for s in so["new_symbol"].dropna()}
    names = sorted(s for s in names if re.fullmatch(r"[A-Z]+(\.[A-Z]+)?", s))
    fetch_daily(client, data_dir, names, "raw")
    for adj in adjustments:
        fetch_daily(client, data_dir, list(ETFS), adj)
    spells = member_spells(data_dir, _calendar(data_dir)).groupby("spell").agg(
        ticker=("ticker", "first"), first=("date", "min"), last=("date", "max"), asof=("asof", "first"))
    keys = [req_key(r.ticker, r.asof or f"{r.last:%Y-%m-%d}") for r in spells.itertuples()]
    for adj in adjustments:
        fetch_daily(client, data_dir, keys, adj)
    raw = load_src(data_dir, "raw")
    cov = []
    for r in spells.itertuples():
        d = raw.loc[raw["req"] == req_key(r.ticker, f"{r.last:%Y-%m-%d}"), "date"]
        cov.append(((d >= r.first) & (d <= r.last)).sum())
    spells["n"] = member_spells(data_dir, _calendar(data_dir)).groupby("spell").size()
    poor = spells[(np.asarray(cov) < 0.95 * spells["n"]) & spells["asof"].isna()]
    keys2 = [req_key(r.ticker, f"{r.first:%Y-%m-%d}") for r in poor.itertuples()]
    for adj in adjustments:
        fetch_daily(client, data_dir, keys2, adj)


# --- listings (sids) --------------------------------------------------------------------------

def assign_sids(raw: pd.DataFrame, calendar: pd.DatetimeIndex, gap_sessions: int = GAP_SESSIONS,
                same_listing: set[str] = SAME_LISTING_GAPS) -> pd.Series:
    """sid for each row of `raw` (symbol, date): the symbol, or `SYMBOL@YYYY` (year of the first bar of
    each listing) when the symbol's bars have a gap of more than `gap_sessions` sessions."""
    k = pd.Series(np.arange(len(calendar)), index=calendar)
    pos = raw["date"].map(k).to_numpy()
    sym = raw["symbol"].to_numpy()
    new_sym = np.r_[True, sym[1:] != sym[:-1]]
    gap = np.r_[0, np.diff(pos)]
    brk = new_sym | ((gap > gap_sessions) & ~pd.Series(sym).isin(same_listing).to_numpy())
    seg = np.cumsum(brk)
    seg_first_year = pd.Series(raw["date"].dt.year.to_numpy()).groupby(seg).transform("first").to_numpy()
    nseg = pd.Series(seg).groupby(sym).transform("nunique").to_numpy()
    sid = np.where(nseg > 1, pd.Series(sym).astype(str) + "@" + pd.Series(seg_first_year).astype(str), sym)
    return pd.Series(sid, index=raw.index, name="sid")


# --- adjustment -------------------------------------------------------------------------------

def adjustment_factors(dates, close, events: pd.DataFrame) -> tuple[np.ndarray, list[dict]]:
    """Back-adjustment factor per row (1.0 on the last row) and the events applied.

    `dates`, `close`: one listing's bars in date order (raw close). `events`: columns `ex_date`,
    `kind` ("split", "cash" or "factor") and `value`: for a split the new shares per old share (4.0 for a 4:1
    split, 0.125 for 1:8), for cash the amount per share, for factor the multiplier itself. An event applies at the first bar on or after
    its ex-date; earlier rows are multiplied by 1/value (split) or 1 - cash/previous close (cash).
    Events before the first bar or after the last are ignored, as is cash >= the previous close.
    """
    d = np.asarray(dates, dtype="datetime64[ns]")
    c = np.asarray(close, dtype=float)
    f = np.ones(len(d))
    applied = []
    for ev in events.itertuples(index=False):
        i = int(np.searchsorted(d, np.datetime64(pd.Timestamp(ev.ex_date), "ns"), side="left"))
        if i <= 0 or i >= len(d):
            continue
        if ev.kind == "split":
            if not ev.value > 0:
                continue
            m = 1.0 / ev.value
        elif ev.kind == "factor":  # a multiplier for earlier rows, given directly
            m = ev.value
        else:
            m = 1.0 - ev.value / c[i - 1]
            if not 0.0 < m < 1.0:
                continue
        f[i - 1] *= m
        applied.append({"ex_date": pd.Timestamp(ev.ex_date), "kind": ev.kind, "value": ev.value,
                        "bar_date": pd.Timestamp(d[i]), "factor": m})
    return np.cumprod(f[::-1])[::-1], applied


def corporate_events(ca: pd.DataFrame, prices: pd.DataFrame | None = None) -> pd.DataFrame:
    """Splits and cash payments per symbol: (symbol, ex_date, kind, value, source).

    forward/reverse splits: value new_rate/old_rate. stock dividends: value `rate` (1.05 = 5% more
    shares). cash dividends (regular and special): value `rate`. Spin-offs become cash worth
    new_rate/source_rate shares of the new company at its first close on or after the ex-date, when
    `prices` (symbol, date, close) has that company.
    """
    out = []
    sp = ca[ca["type"].isin(["forward_splits", "reverse_splits"])]
    out.append(pd.DataFrame({"symbol": sp["symbol"], "ex_date": sp["ex_date"], "kind": "split",
                             "value": sp["new_rate"] / sp["old_rate"], "source": sp["type"]}))
    sd = ca[ca["type"] == "stock_dividends"]
    out.append(pd.DataFrame({"symbol": sd["symbol"], "ex_date": sd["ex_date"], "kind": "split",
                             "value": sd["rate"], "source": "stock_dividends"}))
    cd = ca[ca["type"] == "cash_dividends"]
    cd = cd[cd["currency"].fillna("USD") == "USD"]
    out.append(pd.DataFrame({"symbol": cd["symbol"], "ex_date": cd["ex_date"], "kind": "cash",
                             "value": cd["rate"], "source": np.where(cd["special"] == True, "special_dividend",  # noqa: E712
                                                                     "cash_dividends")}))
    so = ca[ca["type"] == "spin_offs"]
    if prices is not None and len(so):
        px = prices[["symbol", "date", "close"]].sort_values(["symbol", "date"])
        vals = []
        for r in so.itertuples(index=False):
            new = str(r.new_symbol).removesuffix(".WI")
            p = px[(px["symbol"] == new) & (px["date"] >= pd.Timestamp(r.ex_date))]
            v = r.new_rate / r.source_rate * p["close"].iloc[0] if len(p) and r.source_rate else np.nan
            vals.append(v)
        so = so.assign(value=vals).dropna(subset=["value"])
        out.append(pd.DataFrame({"symbol": so["source_symbol"], "ex_date": so["ex_date"], "kind": "cash",
                                 "value": so["value"], "source": "spin_offs:" + so["new_symbol"].astype(str)}))
    out.append(pd.DataFrame(MANUAL_EVENTS, columns=["symbol", "ex_date", "kind", "value", "source"]))
    ev = pd.concat(out, ignore_index=True).dropna(subset=["symbol", "ex_date", "value"])
    ev = ev[ev["ex_date"].astype(str).between("1990", "2100")]  # one record says 3026
    ev["ex_date"] = pd.to_datetime(ev["ex_date"]).astype("datetime64[ns]")
    # The same action is sometimes listed twice (e.g. once per CUSIP); keep one.
    return ev.drop_duplicates(["symbol", "ex_date", "kind", "value"]).reset_index(drop=True)


def vet_events(bars: pd.DataFrame, ev: pd.DataFrame, timeline, alpaca_ret: pd.Series | None,
               spy_ret: pd.Series, limit: float = FALLBACK_LIMIT, manual: list | None = None
               ) -> tuple[pd.DataFrame, pd.DataFrame]:
    """Keep the events that fit this listing's bars; replace implausible ones by a one-day factor.

    Cash: only under the listing's ticker of the day (+-5 days). Splits: under any of its tickers,
    if the raw price moved at least 3/4 of the way (in logs) to what the split implies (or within 3%). A split under the
    day's ticker that fails this, or a spin-off that would give |return| > `limit`, is replaced by a
    "factor" event giving that day Alpaca's adjusted return (if within `limit` and Alpaca adjusted
    that day) or else SPY's. Returns (events, fixes)."""
    cols = ["ex_date", "kind", "value", "source", "symbol"]
    if ev.empty and not manual:
        return ev.reindex(columns=cols), pd.DataFrame(columns=FIX_COLUMNS)
    ev = ev.reindex(columns=cols)
    d = bars["date"].to_numpy(dtype="datetime64[ns]")
    c = bars["close"].to_numpy(dtype=float)
    own = np.zeros(len(ev), bool)
    for k in (-5, 0, 5) if len(ev) else ():
        own |= _ticker_on(timeline, pd.to_datetime(ev["ex_date"]) + pd.Timedelta(days=k)) == ev["symbol"].to_numpy()
    own |= ev["source"].astype(str).str.startswith("manual").to_numpy()
    ev = ev.assign(own=own).sort_values("ex_date").drop_duplicates(["ex_date", "kind", "value"])
    keep, fallback = [], {}
    for r in ev.itertuples(index=False):
        i = int(np.searchsorted(d, np.datetime64(r.ex_date, "ns")))
        if i <= 0 or i >= len(d):
            continue
        raw_r = c[i] / c[i - 1]
        if r.kind == "split":
            genuine = r.value > 0 and abs(np.log(raw_r) + np.log(r.value)) < max(0.25 * abs(np.log(r.value)), 0.03)
            if genuine:
                keep.append(r)
            elif r.own and abs(np.log(r.value)) > 0.05:
                fallback[i] = f"{r.source} {r.value:g} does not match the price move"
        elif not r.own:
            continue
        elif str(r.source).startswith("spin_offs"):
            m = 1 - r.value / c[i - 1]
            if m > 0 and abs(raw_r / m - 1) <= limit:
                keep.append(r)
            else:
                fallback[i] = f"{r.source} value {r.value:.2f} gives an implausible return"
        else:
            keep.append(r)
    for nm, day, why in manual or []:
        i = int(np.searchsorted(d, np.datetime64(pd.Timestamp(day), "ns")))
        if 0 < i < len(d) and d[i] == np.datetime64(pd.Timestamp(day), "ns"):
            fallback[i] = why
    out = pd.DataFrame(keep, columns=list(ev.columns)).drop(columns="own").reindex(columns=cols)
    fixes = []
    for i, why in fallback.items():
        raw_ret = c[i] / c[i - 1] - 1
        a = alpaca_ret.get(pd.Timestamp(d[i]), np.nan) if alpaca_ret is not None else np.nan
        if np.isfinite(a) and abs(a) <= limit and abs(a - raw_ret) > 1e-3:
            target, src = a, "alpaca_adjusted"
        else:
            target, src = spy_ret.get(pd.Timestamp(d[i]), 0.0), "spy_return"
        out = out[~((out["ex_date"] > pd.Timestamp(d[i - 1])) & (out["ex_date"] <= pd.Timestamp(d[i])))]
        out = pd.concat([out, pd.DataFrame([{"ex_date": pd.Timestamp(d[i]), "kind": "factor",
                                             "value": (1 + raw_ret) / (1 + target), "source": src,
                                             "symbol": None}])], ignore_index=True)
        fixes.append({"date": pd.Timestamp(d[i]), "field": "ret", "old": raw_ret, "new": target,
                      "source": src, "reason": why})
    return out.sort_values("ex_date", ignore_index=True), pd.DataFrame(fixes, columns=[c for c in FIX_COLUMNS if c != "sid"])


def adjust(bars: pd.DataFrame, events: pd.DataFrame) -> tuple[pd.DataFrame, pd.DataFrame]:
    """Add adj_* and ret to one listing's bars (date order) given its events; returns (bars, applied)."""
    factor, applied = adjustment_factors(bars["date"], bars["close"], events)
    out = bars.copy()
    for c in ("open", "high", "low", "close"):
        out["adj_" + c] = out[c] * factor
    out["ret"] = out["adj_close"] / out["adj_close"].shift() - 1.0
    return out, pd.DataFrame(applied)


# --- endings ----------------------------------------------------------------------------------

def _when(ca: pd.DataFrame) -> pd.Series:
    w = ca["effective_date"].fillna(ca["ex_date"]).fillna(ca["process_date"]).astype(str)
    return pd.to_datetime(w.where(w.between("1990", "2100")), errors="coerce")


def classify_ending(aliases: set[str], last_date: pd.Timestamp, last_closes: np.ndarray,
                    ca: pd.DataFrame, otc_symbols: set[str] = frozenset()) -> tuple[float, str, bool]:
    """(delist_ret, reason, needs_review) for a listing whose bars stop at `last_date`.

    0.0 for a merger or a rename (the last price is a fair exit); -1.0 for a worthless removal, a
    rename to a bankruptcy ticker (...Q), or other evidence of failure. Without any of that: -1.0 if
    the price collapsed (last close under 40% of the close 20 bars earlier, or under $1), else 0.0;
    both flagged for review.
    """
    lo, hi = last_date - pd.Timedelta(days=10), last_date + pd.Timedelta(days=90)
    when = ca["_when"] if "_when" in ca else _when(ca)
    near = ca[(when >= lo) & (when <= hi)]
    wr = near[(near["type"] == "worthless_removals") & near["symbol"].isin(aliases)]
    if len(wr):
        return -1.0, "worthless_removal", False
    mg = near[near["type"].isin(["cash_mergers", "stock_mergers", "stock_and_cash_mergers"])
              & near["acquiree_symbol"].isin(aliases)]
    if len(mg):
        r = mg.iloc[0]
        return 0.0, f"{r['type']} by {r['acquirer_symbol'] if pd.notna(r['acquirer_symbol']) else '?'}", False
    nc = near[(near["type"] == "name_changes") & near["old_symbol"].isin(aliases)]
    for r in nc.itertuples(index=False):
        ns = str(r.new_symbol)
        if ns.endswith("Q") and len(ns) >= 4 and any(ns.startswith(a) for a in aliases):
            return -1.0, f"renamed to bankruptcy ticker {r.new_symbol}", False
    if len(nc):
        return 0.0, f"renamed to {nc.iloc[0]['new_symbol']} (not followed)", True
    q = sorted(a + "Q" for a in aliases if a + "Q" in otc_symbols)
    c = np.asarray(last_closes, dtype=float)
    drop = c[-1] / c[max(0, len(c) - 21)]
    if q:
        return -1.0, f"bankruptcy ticker {q[0]} exists", True
    if drop < 0.4 or c[-1] < 1.0:
        return -1.0, f"no merger found; price collapsed (x{drop:.2f} over 20 bars, last {c[-1]:.2f})", True
    return 0.0, f"no merger or failure found (x{drop:.2f} over 20 bars, last {c[-1]:.2f})", True




# --- membership -> listings -------------------------------------------------------------------

def _segments(dates: np.ndarray, cal_pos: pd.Series, gap_sessions: int) -> np.ndarray:
    """Segment number per bar: a new segment after a gap of more than `gap_sessions` sessions."""
    pos = cal_pos.reindex(dates).to_numpy()
    return np.r_[0, np.cumsum(np.diff(pos) > gap_sessions)]


def _ticker_timeline(start: pd.Timestamp, spells: pd.DataFrame, name: str, nc: pd.DataFrame,
                     end: pd.Timestamp) -> list[tuple[pd.Timestamp, str]]:
    """[(from_date, ticker)] for one listing: name changes among its tickers where Alpaca records
    them, otherwise the membership tickers in spell order, then `name` after the last spell."""
    # only renames between tickers known to be this company's (a rename FI -> XPRO in 2021 is
    # another company's, Fiserv used FI only in 2023-25)
    aliases = set(spells["ticker"]) | {name}
    rec = nc[(nc["date"] > start) & (nc["date"] <= end + pd.Timedelta(days=5))
             & nc["old_symbol"].isin(aliases) & nc["new_symbol"].isin(aliases)]
    points = [(r.date, r.old_symbol, r.new_symbol) for r in rec.itertuples()]
    sp = spells.sort_values("first")
    for r in sp.itertuples():
        if not any(new == r.ticker and abs((d - r.first).days) < 60 for d, _, new in points) \
                and not any(old == r.ticker for d, old, _ in points if d > r.first):
            points.append((r.first, None, r.ticker))
    last_tk = sp["ticker"].iloc[-1]
    if name != last_tk and not any(new == name for _, _, new in points):
        points.append((sp["last"].iloc[-1] + pd.Timedelta(days=1), None, name))
    points.sort(key=lambda p: p[0])
    first_tk = points[0][1] or points[0][2]
    timeline = [(pd.Timestamp.min, first_tk)]
    for d, _, new in points:
        if new != timeline[-1][1]:
            timeline.append((d, new))
    return timeline


def _ticker_on(timeline: list[tuple[pd.Timestamp, str]], dates: pd.Series) -> np.ndarray:
    starts = np.array([np.datetime64(max(d, pd.Timestamp("1900-01-01")), "ns") for d, _ in timeline])
    idx = np.searchsorted(starts, np.asarray(dates, dtype="datetime64[ns]"), side="right") - 1
    return np.array([t for _, t in timeline], dtype=object)[np.clip(idx, 0, None)]


def resolve_sp500(data_dir: Path, raw: pd.DataFrame, ca: pd.DataFrame, calendar: pd.DatetimeIndex,
                  gap_sessions: int = GAP_SESSIONS) -> tuple[pd.DataFrame, dict, pd.DataFrame]:
    """Map every membership spell to a listing.

    Returns (mapping, listings, member_days). mapping: one row per spell. listings: sid -> dict(req,
    start, end, timeline). member_days: (sid, date) of every member session.
    """
    nc = _name_changes(ca)
    days = member_spells(data_dir, calendar)
    spells = days.groupby("spell").agg(ticker=("ticker", "first"), first=("date", "min"),
                                       last=("date", "max"), n=("date", "size"), asof=("asof", "first")).reset_index()
    cal_pos = pd.Series(np.arange(len(calendar)), index=calendar)
    raw = raw.sort_values(["req", "date"])
    # The same company fetched under different requests comes back identical: one entity each.
    # Fingerprint: the first 20 bars and the last date (the last bar's values change between fetches).
    head = raw.groupby("req").head(20)
    fp = pd.DataFrame({"key": (head["date"].astype(str) + head["close"].astype(str) + head["volume"].astype(str))
                       .groupby(head["req"]).agg("|".join)})
    fp["key"] += "|" + raw.groupby("req")["date"].last().astype(str)
    entity_of = fp["key"].to_dict()
    bars = {req: g for req, g in raw.groupby("req")}
    seg_cache: dict[str, np.ndarray] = {}

    def segs(req: str) -> np.ndarray:
        if req not in seg_cache:
            seg_cache[req] = _segments(bars[req]["date"].to_numpy(), cal_pos, gap_sessions)
        return seg_cache[req]

    rows = []
    for sp in spells.itertuples():
        best = None
        for asof in ([sp.asof] if sp.asof else [f"{sp.last:%Y-%m-%d}", f"{sp.first:%Y-%m-%d}"]):
            req = req_key(sp.ticker, asof)
            if req not in bars:
                continue
            b, sg = bars[req], segs(req)
            inside = ((b["date"] >= sp.first) & (b["date"] <= sp.last)).to_numpy()
            if sp.ticker in SAME_LISTING_GAPS:
                sg = np.zeros_like(sg)
            for s in np.unique(sg):
                cov = (inside & (sg == s)).sum() / sp.n
                seg_end = b["date"].to_numpy()[sg == s][-1]
                if best is None or (cov, seg_end) > (best[2], best[3]) and cov > best[2] - 0.02:
                    best = (req, s, cov, seg_end)
        if best is not None and best[2] == 0:
            best = None
        if best is None:
            rows.append({"spell": sp.spell, "ticker": sp.ticker, "first": sp.first, "last": sp.last,
                         "sessions": sp.n, "req": None, "entity": None, "segment": -1, "coverage": 0.0})
        else:
            rows.append({"spell": sp.spell, "ticker": sp.ticker, "first": sp.first, "last": sp.last,
                         "sessions": sp.n, "req": best[0], "entity": entity_of[best[0]], "segment": int(best[1]),
                         "coverage": round(float(best[2]), 4)})
    mapping = pd.DataFrame(rows)
    # One company returned as two entities (Alpaca serves CDAY as of 2024 from 2018 and DAY as of
    # 2026 from 2024 only, with the same bars): listings whose last bar is identical are one
    # listing, the one with the longest history.
    info = {}
    for (ent, seg), g in mapping.dropna(subset=["entity"]).groupby(["entity", "segment"]):
        req = g["req"].iloc[0]
        b = bars[req][segs(req) == seg] if not g["ticker"].isin(SAME_LISTING_GAPS).any() else bars[req]
        lb, b10 = b.iloc[-1], b.iloc[max(0, len(b) - 10)]  # the last bar's volume changes between fetches
        info[(ent, seg)] = ((lb["date"], lb["close"], b10["date"], b10["close"], b10["volume"]), b["date"].iloc[0])
    groups = {}
    for key, (last, start) in info.items():
        groups.setdefault(last, []).append((start, key))
    remap = {}
    for members in groups.values():
        members.sort(key=lambda m: m[0])
        for _, key in members[1:]:
            remap[key] = members[0][1]
    if remap:
        new_keys = [remap.get((e, s), (e, s)) for e, s in zip(mapping["entity"], mapping["segment"])]
        req_of = {k: mapping.loc[(mapping["entity"] == k[0]) & (mapping["segment"] == k[1]), "req"].iloc[0]
                  for k in set(remap.values())}
        moved = [(e, s) in remap for e, s in zip(mapping["entity"], mapping["segment"])]
        mapping["entity"] = [k[0] for k in new_keys]
        mapping["segment"] = [k[1] for k in new_keys]
        mapping.loc[moved, "req"] = [req_of[k] for k, mv in zip(new_keys, moved) if mv]

    # Name each listing: Alpaca's current ticker when a request without asof returns the same bars.
    plain = fp[~fp.index.str.contains(":") & ~fp.index.isin(ETFS)]
    last_bar = raw.groupby("req").tail(1).set_index("req")[["date", "close", "volume"]]
    by_last = {}
    for req in plain.index:
        lb = last_bar.loc[req]
        by_last.setdefault((lb["date"], lb["close"], lb["volume"]), []).append(req)
    listings, names = {}, {}
    for (ent, seg), g in mapping.dropna(subset=["entity"]).groupby(["entity", "segment"]):
        req = g.sort_values("last")["req"].iloc[-1]
        b = bars[req]
        sg = np.zeros(len(b), int) if g["ticker"].isin(SAME_LISTING_GAPS).any() else segs(req)
        b = b[sg == seg]
        is_last = seg == sg.max()
        lb = b.iloc[-1]
        cands = by_last.get((lb["date"], lb["close"], lb["volume"]), []) if is_last else []
        sp_last = g.sort_values("last").iloc[-1]
        if cands:
            name = sp_last["ticker"] if sp_last["ticker"] in cands else sorted(cands)[0]
        else:
            name, t = sp_last["ticker"], sp_last["first"]
            for _ in range(6):  # recorded renames after the last spell, while the bars go on
                nx = nc[(nc["old_symbol"] == name) & (nc["date"] > t) & (nc["date"] <= b["date"].iloc[-1] + pd.Timedelta(days=5))]
                if nx.empty:
                    break
                name, t = nx["new_symbol"].iloc[0], nx["date"].iloc[0]
        key = (ent, seg)
        names[key] = name
        listings[key] = {"req": req, "start": b["date"].iloc[0], "end": b["date"].iloc[-1], "name": name,
                         "timeline": _ticker_timeline(b["date"].iloc[0], g, name, nc, b["date"].iloc[-1])}
    # sid: the name, or name@first-year when two listings share a name
    count = pd.Series(list(names.values())).value_counts()
    out, sid_of = {}, {}
    for key, L in listings.items():
        sid = L["name"] if count[L["name"]] == 1 else f"{L['name']}@{L['start'].year}"
        out[sid], sid_of[key] = L, sid
    mapping["sid"] = [sid_of.get((e, s)) for e, s in zip(mapping["entity"], mapping["segment"])]
    md = days.merge(mapping[["spell", "sid"]], on="spell").dropna(subset=["sid"])[["sid", "date"]].drop_duplicates()
    return mapping.drop(columns=["entity"]), out, md


# --- daily bars checked against 1-minute bars -------------------------------------------------
#
# Alpaca's daily bar sometimes carries a close that is not the closing auction (SPY 2020-03-12:
# daily 255.24, official close 248.11), and its adjustment=all bars carry the same error. Where
# 1-minute raw bars are on disk we take the regular-session open/close from them when the daily
# bar disagrees by more than FIX_TOL; every replaced value is listed in fixes.parquet.

FIX_TOL = 0.0025
# fixes_<panel>.parquet: every value not taken as Alpaca's raw daily bar and our corporate actions give it
FIX_COLUMNS = ["sid", "date", "field", "old", "new", "source", "reason"]
CALENDAR_FILE = "calendar.csv"


def fetch_calendar(client: AlpacaClient, data_dir: Path) -> pd.DataFrame:
    cal = pd.DataFrame(client.calendar(START, f"{datetime.now().year}-12-31"))[["date", "open", "close"]]
    _write(cal, daily_dir(data_dir) / "_src" / CALENDAR_FILE)
    return cal


def minute_session(path: Path, sessions: pd.DataFrame) -> pd.DataFrame:
    """Regular-session prices per date from one symbol's 1-minute raw bars folder.

    m_open: open of the 09:30 bar (else of the first session bar); o_lo/o_hi: range of the 09:30 bar,
    where the opening auction prints. m_close: close of the bar stamped at the closing time (the
    closing auction prints at 16:00:00; that bar's open is sometimes an off-price late report, so its
    close is used), else close of the bar before; c_lo/c_hi: range of those two bars. Days without a
    bar in the last two minutes (e.g. a day fetched before the close) get no close.
    `sessions`: date (datetime64), o_min, c_min (minutes after midnight, New York)."""
    cols = ["date", "m_open", "o_lo", "o_hi", "m_high", "m_low", "m_close", "c_lo", "c_hi"]
    files = sorted(Path(path).glob("*.parquet"))
    if not files:
        return pd.DataFrame(columns=cols)
    m = pd.concat([pd.read_parquet(f, columns=["timestamp", "open", "high", "low", "close"]) for f in files])
    t = m["timestamp"].dt.tz_convert(NY)
    m["date"] = t.dt.tz_localize(None).dt.normalize().astype("datetime64[ns]")
    m["minute"] = (t.dt.hour * 60 + t.dt.minute).astype(int)
    m = m.merge(sessions, on="date")
    m = m[(m["minute"] >= m["o_min"]) & (m["minute"] <= m["c_min"])].sort_values("timestamp")
    g = m.groupby("date")
    out = pd.DataFrame({"m_open": g["open"].first(), "m_high": g["high"].max(), "m_low": g["low"].min()})
    first = m[m["minute"] == m["o_min"]].groupby("date")
    out["o_lo"], out["o_hi"] = first["low"].min(), first["high"].max()
    end = m[m["minute"] >= m["c_min"] - 1].groupby("date")
    out["m_close"], out["c_lo"], out["c_hi"] = end["close"].last(), end["low"].min(), end["high"].max()
    return out.reset_index()[cols]


def _sessions(data_dir: Path) -> pd.DataFrame:
    cal = pd.read_csv(daily_dir(data_dir) / "_src" / CALENDAR_FILE)
    hm = lambda s: s.str[:2].astype(int) * 60 + s.str[3:5].astype(int)  # noqa: E731
    return pd.DataFrame({"date": pd.to_datetime(cal["date"]).astype("datetime64[ns]"),
                         "o_min": hm(cal["open"]), "c_min": hm(cal["close"])})


def _minute_one(args):
    path, sessions = args
    return Path(path).name, minute_session(path, sessions)


def build_minute_sessions(data_dir: Path, symbols: list[str] | None = None, workers: int = 3) -> pd.DataFrame:
    """Session prices from every 1-minute raw folder (or `symbols`) into _src/minute_session.parquet.
    About 10 minutes for 3,000 folders with 3 processes; folders already done are kept."""
    from concurrent.futures import ProcessPoolExecutor
    root = Path(data_dir) / "bars" / "1Min" / "raw"
    out_path = daily_dir(data_dir) / "_src" / "minute_session.parquet"
    have = pd.read_parquet(out_path) if out_path.exists() else pd.DataFrame(columns=["folder"])
    syms = symbols if symbols is not None else sorted(p.name for p in root.iterdir() if p.is_dir())
    todo = [s for s in syms if s not in set(have["folder"]) and (root / s).is_dir()]
    if todo:
        sessions = _sessions(data_dir)
        parts = []
        with ProcessPoolExecutor(max_workers=workers) as pool:
            for name, df in pool.map(_minute_one, [(root / s, sessions) for s in todo], chunksize=4):
                parts.append(df.assign(folder=name))
        have = pd.concat([have] + parts, ignore_index=True) if len(have) else pd.concat(parts, ignore_index=True)
        _write(have, out_path)
    return have


def minute_fixes(df: pd.DataFrame, listings: dict, minute: pd.DataFrame, tol: float = FIX_TOL) -> pd.DataFrame:
    """Check a panel's raw open/close against the 1-minute session; one row per (sid, date) with minute bars.

    A daily close is wrong if it lies outside the range of the last two session minutes (where the
    closing auction prints) by more than `tol`; a daily open, if outside the 09:30 bar's range. The
    folder for a sid is the one among its tickers whose minute closes agree best with the daily
    closes; a day is used only if open or close agree within 1% (same security that day).
    d_close/d_open: daily vs m_close/m_open, the plain comparison."""
    mins = {f: g for f, g in minute.groupby("folder")}
    rows = []
    for sid, g in df.groupby("sid", sort=False):
        L = listings[sid]
        cands = list(dict.fromkeys([L["name"]] + [t for _, t in L["timeline"]]))
        best = None
        for f in cands:
            if f not in mins:
                continue
            j = g[["sid", "date", "open", "close"]].merge(mins[f], on="date")
            if j.empty:
                continue
            ok = ((j["close"] / j["m_close"] - 1).abs() < tol).mean()
            if best is None or ok > best[0]:
                best = (ok, f, j)
        if best is None or best[0] < 0.5:
            continue
        j = best[2].assign(folder=best[1])
        same = ((j["open"] / j["m_open"] - 1).abs() < 0.01) | ((j["close"] / j["m_close"] - 1).abs() < 0.01)
        rows.append(j[same])
    if not rows:
        return pd.DataFrame()
    out = pd.concat(rows, ignore_index=True)
    out["d_close"] = out["close"] / out["m_close"] - 1
    out["d_open"] = out["open"] / out["m_open"] - 1
    out["fix_close"] = (out["close"] > out["c_hi"] * (1 + tol)) | (out["close"] < out["c_lo"] * (1 - tol))
    out["fix_open"] = (out["open"] > out["o_hi"] * (1 + tol)) | (out["open"] < out["o_lo"] * (1 - tol))
    return out


def apply_minute_fixes(df: pd.DataFrame, checks: pd.DataFrame) -> tuple[pd.DataFrame, pd.DataFrame]:
    """Replace raw open/close where the check says so (high/low widened to contain them)."""
    if checks.empty:
        return df, pd.DataFrame(columns=FIX_COLUMNS)
    fx = checks[checks["fix_close"] | checks["fix_open"]]
    df = df.merge(fx[["sid", "date", "m_open", "m_close", "fix_open", "fix_close"]], on=["sid", "date"], how="left")
    fo, fc = df["fix_open"].fillna(False).astype(bool), df["fix_close"].fillna(False).astype(bool)
    df.loc[fo, "open"] = df.loc[fo, "m_open"]
    df.loc[fc, "close"] = df.loc[fc, "m_close"]
    df["high"] = df[["high", "open", "close"]].max(axis=1)
    df["low"] = df[["low", "open", "close"]].min(axis=1)
    log_rows = []
    for field, flag in (("open", "fix_open"), ("close", "fix_close")):
        x = fx[fx[flag]]
        log_rows.append(pd.DataFrame({"sid": x["sid"], "date": x["date"], "field": field, "old": x[field],
                                      "new": x["m_" + field], "source": "1min:" + x["folder"],
                                      "reason": f"daily {field} outside the 1-minute auction bars"}))
    return df.drop(columns=["m_open", "m_close", "fix_open", "fix_close"]), pd.concat(log_rows, ignore_index=True)


# --- build ------------------------------------------------------------------------------------

def _otc_symbols(data_dir: Path) -> set[str]:
    p = Path(data_dir) / "alpaca" / "assets.parquet"
    if not p.exists():
        return set()
    a = pd.read_parquet(p, columns=["symbol", "exchange"])
    return set(a.loc[a["exchange"] == "OTC", "symbol"])


def _load_minute(data_dir: Path) -> pd.DataFrame | None:
    p = daily_dir(data_dir) / "_src" / "minute_session.parquet"
    return pd.read_parquet(p) if p.exists() else None


def _build(data_dir: Path, listings: dict, member_days: pd.DataFrame | None, raw: pd.DataFrame,
           ca: pd.DataFrame, calendar: pd.DatetimeIndex, minute: pd.DataFrame | None = None):
    prices = raw[~raw["req"].str.contains(":")].rename(columns={"req": "symbol"})
    events = corporate_events(ca, prices)
    ev_by_sym = {s: g for s, g in events.groupby("symbol")}
    otc = _otc_symbols(data_dir)
    ca = ca[ca["type"].isin(["worthless_removals", "cash_mergers", "stock_mergers", "stock_and_cash_mergers",
                             "name_changes"])].copy()
    ca["_when"] = _when(ca)
    bars = {req: g for req, g in raw[raw["req"].isin({L["req"] for L in listings.values()})].groupby("req")}
    data_end = calendar[-1]
    frames, applied_all, endings = [], [], []
    rawp = []
    for sid, L in sorted(listings.items()):
        b = bars[L["req"]]
        b = b[(b["date"] >= L["start"]) & (b["date"] <= L["end"])].reset_index(drop=True)
        b = b[["date", "open", "high", "low", "close", "volume"]].copy()
        # stale bars after trading stopped (SBNY repeats 70.00 with no volume for two years)
        traded = np.flatnonzero(b["volume"].to_numpy() > 0)
        if len(traded):
            b = b.iloc[:traded[-1] + 1]
        b.insert(0, "symbol", _ticker_on(L["timeline"], b["date"]))
        b.insert(0, "sid", sid)
        rawp.append(b)
    rawp = pd.concat(rawp, ignore_index=True)
    del bars
    checks = pd.DataFrame()
    if minute is not None:
        checks = minute_fixes(rawp, listings, minute)
        rawp, fixes = apply_minute_fixes(rawp, checks)
    else:
        fixes = pd.DataFrame(columns=FIX_COLUMNS)
    fixes = [fixes]
    al = load_src(data_dir, "all", ["req", "date", "close"])
    req_sid = {L["req"]: sid for sid, L in listings.items()}
    al = al[al["req"].isin(req_sid)].assign(sid=lambda d: d["req"].map(req_sid))
    alpaca_ret = {}
    for sid, g in al.groupby("sid"):
        L = listings[sid]
        g = g[(g["date"] >= L["start"]) & (g["date"] <= L["end"])]
        alpaca_ret[sid] = pd.Series(g["close"].pct_change().to_numpy(), index=g["date"])
    spy = raw[raw["req"] == "SPY"].set_index("date")["close"]
    spy_ret = spy.pct_change()
    for sid, b in rawp.groupby("sid", sort=True):
        L = listings[sid]
        b = b.reset_index(drop=True)
        tks = set(b["symbol"])
        cand = tks | {L["name"]}
        ev = pd.concat([ev_by_sym[t] for t in cand if t in ev_by_sym]) if any(t in ev_by_sym for t in cand) else events.iloc[:0]
        ev = ev[(ev["symbol"].isin(tks)) | ev["source"].astype(str).str.startswith("manual")]
        ev, fx = vet_events(b, ev, L["timeline"], alpaca_ret.get(sid), spy_ret,
                            manual=[m for m in MANUAL_FALLBACK if m[0] == L["name"]])
        fixes.append(fx.assign(sid=sid))
        b, applied = adjust(b, ev)
        if len(applied):
            applied_all.append(applied.assign(sid=sid).merge(ev[["ex_date", "kind", "value", "source", "symbol"]],
                                                             on=["ex_date", "kind", "value"], how="left"))
        b["dollar_volume"] = b["close"] * b["volume"]
        b["delist_ret"] = np.nan
        if b["date"].iloc[-1] < data_end:
            r, why, review = MANUAL_DELIST[sid] + (False,) if sid in MANUAL_DELIST else classify_ending(tks | {L["name"]}, b["date"].iloc[-1], b["close"].to_numpy()[-21:], ca, otc)
            b.loc[b.index[-1], "delist_ret"] = r
            endings.append({"sid": sid, "last_date": b["date"].iloc[-1].date(), "last_close": b["close"].iloc[-1],
                            "delist_ret": r, "reason": why, "review": review})
        frames.append(b)
    df = pd.concat(frames, ignore_index=True)
    if member_days is not None:
        md = member_days.assign(in_index=True)
        df = df.merge(md, on=["sid", "date"], how="left")
        df["in_index"] = df["in_index"].fillna(False).astype(bool)
    else:
        df["in_index"] = False
    df = df[PANEL_COLUMNS].sort_values(["sid", "date"], ignore_index=True)
    df["sid"] = df["sid"].astype(str)
    df["symbol"] = df["symbol"].astype(str)
    applied = pd.concat(applied_all, ignore_index=True) if applied_all else pd.DataFrame()
    fixes = pd.concat([f for f in fixes if len(f)], ignore_index=True)
    return df, pd.DataFrame(endings), applied, checks, fixes


def _listings_frame(listings: dict) -> pd.DataFrame:
    return pd.DataFrame([{"sid": sid, "req": L["req"], "start": L["start"].date(), "end": L["end"].date(),
                          "tickers": " > ".join(t for _, t in L["timeline"])} for sid, L in sorted(listings.items())])


def build_sp500(data_dir: Path) -> pd.DataFrame:
    """Build derived/daily/sp500.parquet (+ mapping.csv, endings.csv, _src/applied_sp500.parquet) from
    the fetched sources. Offline; run `fetch_sources` first."""
    data_dir = Path(data_dir)
    raw = load_src(data_dir, "raw", ["req", "date", "open", "high", "low", "close", "volume"])
    # Bars without volume are stale fill-ins while a stock did not trade on an exchange (Chesapeake
    # and Diamond Offshore in bankruptcy, Dow Chemical inside DowDuPont, IHS Markit after its
    # merger): dropped, so that long stretches of them split a series into separate listings.
    raw = raw[raw["volume"] > 0]
    ca, cal = load_corporate_actions(data_dir), _calendar(data_dir)
    mapping, listings, md = resolve_sp500(data_dir, raw, ca, cal)
    df, endings, applied, checks, fixes = _build(data_dir, listings, md, raw, ca, cal, _load_minute(data_dir))
    out = daily_dir(data_dir)
    _write(fixes.assign(panel="sp500"), out / "fixes_sp500.parquet")
    _write(checks, out / "_src" / "minute_check_sp500.parquet")
    _write(df, out / "sp500.parquet")
    _write(mapping, out / "mapping.csv")
    _write(endings, out / "endings.csv")
    _write(applied, out / "_src" / "applied_sp500.parquet")
    _write(_listings_frame(listings), out / "_src" / "listings_sp500.csv")
    log.info("sp500: %d sids, %d rows; %d spells unmapped", df["sid"].nunique(), len(df), mapping["sid"].isna().sum())
    return df


def build_etf(data_dir: Path) -> pd.DataFrame:
    """Build derived/daily/etf.parquet from the fetched sources (ETFs requested without asof)."""
    data_dir = Path(data_dir)
    raw = load_src(data_dir, "raw", ["req", "date", "open", "high", "low", "close", "volume"])
    # Bars without volume are stale fill-ins while a stock did not trade on an exchange (Chesapeake
    # and Diamond Offshore in bankruptcy, Dow Chemical inside DowDuPont, IHS Markit after its
    # merger): dropped, so that long stretches of them split a series into separate listings.
    raw = raw[raw["volume"] > 0]
    ca, cal = load_corporate_actions(data_dir), _calendar(data_dir)
    have = set(raw["req"])
    listings = {}
    for s in ETFS:
        if s not in have:
            log.warning("etf %s: no bars", s)
            continue
        d = raw.loc[raw["req"] == s, "date"]
        listings[s] = {"req": s, "start": d.min(), "end": d.max(), "name": s, "timeline": [(pd.Timestamp.min, s)]}
    df, endings, applied, checks, fixes = _build(data_dir, listings, None, raw, ca, cal, _load_minute(data_dir))
    _write(df, daily_dir(data_dir) / "etf.parquet")
    _write(fixes.assign(panel="etf"), daily_dir(data_dir) / "fixes_etf.parquet")
    _write(checks, daily_dir(data_dir) / "_src" / "minute_check_etf.parquet")
    _write(applied, daily_dir(data_dir) / "_src" / "applied_etf.parquet")
    _write(_listings_frame(listings), daily_dir(data_dir) / "_src" / "listings_etf.csv")
    log.info("etf: %d sids, %d rows", df["sid"].nunique(), len(df))
    return df


def load(data_dir: Path, name: str = "sp500", columns: list[str] | None = None) -> pd.DataFrame:
    """Read a panel: `name` is "sp500" or "etf"."""
    return pd.read_parquet(daily_dir(data_dir) / f"{name}.parquet", columns=columns)


# --- check against Alpaca's own adjustment ----------------------------------------------------

def compare_with_alpaca(data_dir: Path, name: str = "sp500", tol: float = 1e-4) -> pd.DataFrame:
    """Our daily return next to Alpaca's (adjustment=all, same request), one row per (sid, date).

    Columns: ret, alpaca_ret, raw_ret (unadjusted close ratio), diff, agree (|diff| <= tol) and
    cause for disagreements: "we adjust, Alpaca not", "Alpaca adjusts, we not", "both adjust,
    differently", "raw bars differ" (neither adjusts: Alpaca's adjusted bars are not our raw ones).
    `agree_strict` is |diff| <= tol; `agree` allows for Alpaca's rounding of adjusted prices to cents.
    """
    data_dir = Path(data_dir)
    df = load(data_dir, name, columns=["sid", "date", "close", "ret"])
    lst = pd.read_csv(daily_dir(data_dir) / "_src" / f"listings_{name}.csv", parse_dates=["start", "end"])
    al = load_src(data_dir, "all")
    al = al[al["req"].isin(set(lst["req"]))][["req", "date", "close"]]
    al = al.merge(lst[["sid", "req", "start", "end"]], on="req")
    al = al[(al["date"] >= al["start"]) & (al["date"] <= al["end"])].sort_values(["sid", "date"])
    al["alpaca_ret"] = al.groupby("sid")["close"].pct_change()
    # Alpaca rounds adjusted prices to the cent: on a $5 adjusted price that alone moves the
    # return by up to 2e-3. `round_tol` is that bound.
    prev = al.groupby("sid")["close"].shift()
    al["round_tol"] = 0.005 * (1 / prev.abs() + 1 / al["close"].abs()) * (1 + al["alpaca_ret"].abs())
    out = df.merge(al[["sid", "date", "alpaca_ret", "round_tol"]], on=["sid", "date"], how="left")
    out["raw_ret"] = out.groupby("sid")["close"].pct_change()
    out = out.dropna(subset=["ret", "alpaca_ret"]).drop(columns="close")
    out["diff"] = out["ret"] - out["alpaca_ret"]
    out["agree_strict"] = out["diff"].abs() <= tol
    out["round_tol"] = np.maximum(out["round_tol"], tol)
    out["agree"] = out["diff"].abs() <= out["round_tol"]
    tol = out["round_tol"]
    ours = (out["ret"] - out["raw_ret"]).abs() > tol
    theirs = (out["alpaca_ret"] - out["raw_ret"]).abs() > tol
    out["cause"] = np.select([out["agree"], ours & ~theirs, ~ours & theirs, ours & theirs],
                             ["", "we adjust, Alpaca not", "Alpaca adjusts, we not", "both adjust, differently"],
                             "raw bars differ")
    # days whose bar or return we replaced on purpose (fixes file): the close fix touches two returns
    fp = daily_dir(data_dir) / f"fixes_{name}.parquet"
    if fp.exists():
        fx = pd.read_parquet(fp)
        days = fx[["sid", "date"]]
        nxt = df[["sid", "date"]].assign(prev=df.groupby("sid")["date"].shift())
        nxt = nxt.merge(fx.loc[fx["field"] == "close", ["sid", "date"]].rename(columns={"date": "prev"}),
                        on=["sid", "prev"])[["sid", "date"]]
        mark = pd.concat([days, nxt]).drop_duplicates().assign(fixed=True)
        out = out.merge(mark, on=["sid", "date"], how="left")
        out["fixed"] = out["fixed"].fillna(False).astype(bool)
        out.loc[~out["agree"] & out["fixed"], "cause"] = "fixed here (see fixes file)"
    return out.reset_index(drop=True)
