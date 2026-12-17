"""Historical stock bars: download to Parquet, one file per symbol and month, and check them.

Layout under the data folder:
    bars/<timeframe>/<adjustment>/<SYMBOL>/<YYYY-MM>.parquet

Months are New York calendar months, so a trading day (extended hours included)
never straddles two files. A file whose month had fully passed when it was
fetched is marked complete in its Parquet metadata and is never fetched again;
the current month is refetched on every run.
"""

from __future__ import annotations

import json
import logging
import os
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass
from datetime import date, datetime, timedelta, timezone
from pathlib import Path
from zoneinfo import ZoneInfo

import pandas as pd
import pyarrow as pa
import pyarrow.parquet as pq

from .alpaca import AlpacaClient

log = logging.getLogger(__name__)

NY = ZoneInfo("America/New_York")
META_KEY = b"trading_lab"
# The free plan refuses SIP data newer than 15 minutes.
RECENT_EMBARGO = timedelta(minutes=16)

SCHEMA = pa.schema(
    [
        ("timestamp", pa.timestamp("ns", tz="UTC")),
        ("open", pa.float64()),
        ("high", pa.float64()),
        ("low", pa.float64()),
        ("close", pa.float64()),
        ("volume", pa.float64()),
        ("trade_count", pa.int64()),
        ("vwap", pa.float64()),
    ]
)
_RENAME = {"t": "timestamp", "o": "open", "h": "high", "l": "low", "c": "close", "v": "volume", "n": "trade_count", "vw": "vwap"}


def parse_month(s: str) -> date:
    return datetime.strptime(s, "%Y-%m").date()


def month_range(first: date, last: date) -> list[date]:
    out, m = [], date(first.year, first.month, 1)
    while m <= last:
        out.append(m)
        m = date(m.year + (m.month == 12), m.month % 12 + 1, 1)
    return out


def month_window(month: date) -> tuple[datetime, datetime]:
    """[start, end) of a New York calendar month, in UTC."""
    nxt = date(month.year + (month.month == 12), month.month % 12 + 1, 1)
    start = datetime(month.year, month.month, 1, tzinfo=NY).astimezone(timezone.utc)
    end = datetime(nxt.year, nxt.month, 1, tzinfo=NY).astimezone(timezone.utc)
    return start, end


def bar_path(data_dir: Path, timeframe: str, adjustment: str, symbol: str, month: date) -> Path:
    return data_dir / "bars" / timeframe / adjustment / symbol / f"{month:%Y-%m}.parquet"


def read_meta(path: Path) -> dict | None:
    try:
        md = pq.read_schema(path).metadata or {}
    except (OSError, pa.ArrowInvalid):
        return None
    raw = md.get(META_KEY)
    return json.loads(raw) if raw else None


def bars_to_table(raw: list[dict], meta: dict) -> pa.Table:
    if raw:
        df = pd.DataFrame(raw).rename(columns=_RENAME)
        df["timestamp"] = pd.to_datetime(df["timestamp"], utc=True)
        df = df.drop_duplicates("timestamp").sort_values("timestamp")
        df = df.reindex(columns=SCHEMA.names)
        table = pa.Table.from_pandas(df, schema=SCHEMA, preserve_index=False)
    else:
        table = SCHEMA.empty_table()
    return table.replace_schema_metadata({META_KEY: json.dumps(meta).encode()})


def write_atomic(table: pa.Table, path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    # A leading dot keeps a half-written file out of pyarrow dataset discovery (load_daily).
    tmp = path.parent / f".{path.name}.tmp{os.getpid()}"
    pq.write_table(table, tmp, compression="zstd")
    os.replace(tmp, path)


@dataclass
class Job:
    symbol: str
    month: date


def plan(data_dir: Path, symbols: list[str], timeframe: str, adjustment: str, first: date, last: date) -> list[Job]:
    jobs = []
    for sym in symbols:
        for m in month_range(first, last):
            meta = read_meta(bar_path(data_dir, timeframe, adjustment, sym, m))
            if meta and meta.get("complete"):
                continue
            jobs.append(Job(sym, m))
    return jobs


def fetch_one(client: AlpacaClient, data_dir: Path, job: Job, timeframe: str, adjustment: str, feed: str) -> int:
    start, end = month_window(job.month)
    now = datetime.now(timezone.utc)
    cutoff = now - RECENT_EMBARGO
    if start >= cutoff:
        return 0
    stop = min(end, cutoff)
    raw = list(
        client.stock_bars(
            job.symbol,
            timeframe,
            start.isoformat().replace("+00:00", "Z"),
            (stop - timedelta(seconds=1)).isoformat().replace("+00:00", "Z"),
            adjustment=adjustment,
            feed=feed,
        )
    )
    meta = {
        "symbol": job.symbol,
        "month": f"{job.month:%Y-%m}",
        "timeframe": timeframe,
        "adjustment": adjustment,
        "feed": feed,
        "fetched_at": now.isoformat(),
        "complete": end <= cutoff,
        "rows": len(raw),
    }
    write_atomic(bars_to_table(raw, meta), bar_path(data_dir, timeframe, adjustment, job.symbol, job.month))
    return len(raw)


def download(
    client: AlpacaClient,
    data_dir: Path,
    symbols: list[str],
    timeframe: str,
    adjustment: str,
    first: date,
    last: date,
    feed: str = "sip",
    workers: int = 4,
) -> int:
    """Fetch what is missing; return the number of symbol-months that failed."""
    jobs = plan(data_dir, symbols, timeframe, adjustment, first, last)
    total = len(symbols) * len(month_range(first, last))
    log.info("%d of %d symbol-months to fetch (%d already complete)", len(jobs), total, total - len(jobs))
    return run_jobs(client, data_dir, jobs, timeframe, adjustment, feed, workers)


def run_jobs(client: AlpacaClient, data_dir: Path, jobs: list[Job], timeframe: str, adjustment: str,
             feed: str = "sip", workers: int = 4) -> int:
    """Fetch the given symbol-months; return how many failed."""
    if not jobs:
        return 0
    t0, done, rows, failed = time.monotonic(), 0, 0, []
    with ThreadPoolExecutor(max_workers=workers) as pool:
        futures = {pool.submit(fetch_one, client, data_dir, j, timeframe, adjustment, feed): j for j in jobs}
        for fut in as_completed(futures):
            job = futures[fut]
            done += 1
            try:
                rows += fut.result()
            except Exception as e:  # keep going; a rerun retries what failed
                failed.append(job)
                log.error("%s %s: %s", job.symbol, f"{job.month:%Y-%m}", e)
            if done % 25 == 0 or done == len(jobs):
                el = time.monotonic() - t0
                eta = el / done * (len(jobs) - done)
                log.info("%d/%d months, %s bars, %.0fs elapsed, ~%.0f min left", done, len(jobs), f"{rows:,}", el, eta / 60)
    if failed:
        log.error("%d symbol-months failed; run the same command again to retry them", len(failed))
    return len(failed)


# --- reading -----------------------------------------------------------------

def load(data_dir: Path, symbol: str, timeframe: str = "1Min", adjustment: str = "all",
         start: str | None = None, end: str | None = None) -> pd.DataFrame:
    """All stored bars for one symbol, indexed by UTC timestamp."""
    folder = data_dir / "bars" / timeframe / adjustment / symbol
    files = sorted(folder.glob("*.parquet"))
    if start:
        files = [f for f in files if f.stem >= start[:7]]
    if end:
        files = [f for f in files if f.stem <= end[:7]]
    if not files:
        return pd.DataFrame(columns=SCHEMA.names[1:], index=pd.DatetimeIndex([], tz="UTC", name="timestamp"))
    df = pa.concat_tables([pq.read_table(f) for f in files]).to_pandas().set_index("timestamp")
    if start:
        df = df[df.index >= pd.Timestamp(start, tz=NY)]
    if end:
        df = df[df.index < pd.Timestamp(end, tz=NY) + pd.Timedelta(days=1)]
    return df


# --- checking ----------------------------------------------------------------

def trading_calendar(client: AlpacaClient, first: date, last: date) -> pd.DataFrame:
    rows = client.calendar(first.isoformat(), last.isoformat())
    cal = pd.DataFrame(rows)
    cal["date"] = pd.to_datetime(cal["date"]).dt.date
    cal["open_ts"] = [pd.Timestamp(f"{d} {o}", tz=NY) for d, o in zip(cal["date"], cal["open"])]
    cal["close_ts"] = [pd.Timestamp(f"{d} {c}", tz=NY) for d, c in zip(cal["date"], cal["close"])]
    return cal[["date", "open_ts", "close_ts"]]


def check_symbol(df: pd.DataFrame, cal: pd.DataFrame, timeframe: str) -> dict:
    out: dict = {"bars": len(df)}
    if df.empty:
        return out
    idx = df.index
    out["first"] = idx.min().tz_convert(NY).date().isoformat()
    out["last"] = idx.max().tz_convert(NY).date().isoformat()
    out["duplicates"] = int(idx.duplicated().sum())
    out["unsorted"] = bool(not idx.is_monotonic_increasing)
    bad = (df["low"] > df[["open", "close"]].min(axis=1)) | (df["high"] < df[["open", "close"]].max(axis=1)) | (df["low"] <= 0)
    out["bad_ohlc"] = int(bad.sum())
    days_with_bars = set(idx.tz_convert(NY).date)
    first, last = idx.min().tz_convert(NY).date(), idx.max().tz_convert(NY).date()
    span = cal[(cal["date"] >= first) & (cal["date"] <= last)]
    missing = sorted(set(span["date"]) - days_with_bars)
    out["trading_days"] = len(span)
    out["missing_days"] = len(missing)
    out["missing_sample"] = ",".join(d.isoformat() for d in missing[:5])
    if timeframe == "1Min" and len(span):
        # Share of regular-session minutes that have a bar (a minute without trades has none).
        ts = pd.Series(idx.tz_convert(NY))
        sess = span.set_index("date")
        day = ts.dt.date
        o = day.map(sess["open_ts"])
        c = day.map(sess["close_ts"])
        in_session = (ts >= o) & (ts < c)
        expected = ((span["close_ts"] - span["open_ts"]).dt.total_seconds() // 60).sum()
        out["rth_coverage"] = round(float(in_session.sum()) / float(expected), 4)
    return out
