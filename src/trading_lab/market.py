"""Whole-market data from Alpaca: the asset list, daily bars of every listed stock, corporate actions.

Layout under the data folder:
    alpaca/assets.parquet                         latest snapshot of the asset list
    bars/1Day/<adjustment>/universe.txt           symbols, fixed at the first run (defines the batches)
    bars/1Day/<adjustment>/year=YYYY/part-NNNN.parquet   one file per year and batch of symbols
    bars/1Day/<adjustment>/universe-extNN.txt     extensions, append-only: symbols the asset list leaves out
                                                  (delisted, OTC), found in the corporate actions
    bars/1Day/<adjustment>/year=YYYY/extNN-NNNN.parquet  their batches; existing files are never renamed
    bars/1Day/<adjustment>/no_bars.txt            extension symbols Alpaca has no daily bar for
    bars/1Hour/<adjustment>/universe.txt          symbols of the hourly bars, fixed at the first run
    bars/1Hour/<adjustment>/year=YYYY/part-NNNN.parquet  hourly bars, extended hours included
    bars/1Min/raw/<SYMBOL>/<YYYY-MM>.parquet      1-minute bars, extended hours included (also written by
                                                  other downloads); `download_minute` fills them for every symbol
    bars/1Min/market/universe.txt                 symbols of the whole-market minute download, fixed at the first run
    bars/1Min/market/done-YYYY.txt                its finished batches of a past year (one batch number a line)
    bars/1Min/market/nightly.json                 the nightly update's state: `through`, the end of its last full run
    bars/1Min/market/added.txt                    symbols listed after the universe was fixed, whose history the
                                                  nightly update fetched (`SYM  # date`)
    alpaca/assets/YYYY-MM-DD.parquet              the asset list as it was each night (Alpaca drops delisted companies)
    corporate_actions/YYYY.parquet                every corporate action with ex/process date in that year

Read the daily bars with `load_daily(data_dir)` (all sets together, ~30M rows) or filter by symbol / year.
A file whose year had passed when it was fetched is complete and never fetched again.
"""

from __future__ import annotations

import json
import logging
import os
import re
import shutil
import threading
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from datetime import date, datetime, timedelta, timezone
from pathlib import Path
from typing import Iterator
from zoneinfo import ZoneInfo

import pandas as pd
import pyarrow as pa
import pyarrow.compute as pc
import pyarrow.dataset as ds
import pyarrow.parquet as pq

from .alpaca import AlpacaClient, AlpacaError
from .bars import META_KEY, RECENT_EMBARGO, SCHEMA, _RENAME, bar_path, bars_to_table, month_window, read_meta, write_atomic

log = logging.getLogger(__name__)
NY_TZ = ZoneInfo("America/New_York")

# Plain tickers and share classes (BRK.B). Leaves out CUSIP-like codes, CVRs, escrow
# lines and the "<TICKER>_DELISTED" entries Alpaca keeps for tickers reused later.
LISTED_SYMBOL = re.compile(r"[A-Z]+(\.[A-Z]+)?")
DAILY_SCHEMA = pa.schema([("symbol", pa.string())] + list(SCHEMA))


# --- assets --------------------------------------------------------------------------

def snapshot_assets(client: AlpacaClient, data_dir: Path) -> pd.DataFrame:
    rows = client.get(f"{client.settings.trading_url}/v2/assets", {"asset_class": "us_equity"})
    df = pd.DataFrame(rows)
    df["attributes"] = df["attributes"].map(lambda a: ",".join(a or []))
    df["snapshot_date"] = date.today().isoformat()
    out = data_dir / "alpaca" / "assets.parquet"
    out.parent.mkdir(parents=True, exist_ok=True)
    df.to_parquet(out, index=False)
    log.info("assets: %d (%s)", len(df), df.groupby(["status"]).size().to_dict())
    return df


def listed_symbols(assets: pd.DataFrame) -> list[str]:
    """Exchange-listed (not OTC) symbols, active and inactive."""
    keep = (assets["exchange"] != "OTC") & assets["symbol"].map(lambda s: bool(LISTED_SYMBOL.fullmatch(s)))
    return sorted(assets.loc[keep, "symbol"].unique())


# --- daily bars of the whole market ------------------------------------------------------

def _daily_root(data_dir: Path, adjustment: str) -> Path:
    return data_dir / "bars" / "1Day" / adjustment


def _fetch_daily_batch(client: AlpacaClient, symbols: list[str], start: str, end: str,
                       adjustment: str, feed: str, timeframe: str = "1Day") -> list[dict]:
    """Bars for a batch of symbols; a symbol the API rejects is split out and skipped."""
    params = {"symbols": ",".join(symbols), "timeframe": timeframe, "start": start, "end": end,
              "adjustment": adjustment, "feed": feed, "limit": 10000, "sort": "asc"}
    url = f"{client.settings.data_url}/v2/stocks/bars"
    rows: list[dict] = []
    try:
        while True:
            body = client.get(url, params)
            for sym, bars in (body.get("bars") or {}).items():
                for b in bars:
                    b["symbol"] = sym
                rows.extend(bars)
            token = body.get("next_page_token")
            if not token:
                return rows
            params["page_token"] = token
    except AlpacaError as e:
        if "-> 400" not in str(e) and "-> 422" not in str(e):
            raise
        if len(symbols) == 1:
            log.warning("skipping %s: %s", symbols[0], str(e)[-120:])
            return []
        mid = len(symbols) // 2
        return (_fetch_daily_batch(client, symbols[:mid], start, end, adjustment, feed, timeframe)
                + _fetch_daily_batch(client, symbols[mid:], start, end, adjustment, feed, timeframe))


def read_symbol_file(path: Path) -> list[str]:
    """Symbols of a universe file, one per line; `#` starts a comment."""
    out = []
    for line in path.read_text().splitlines():
        line = line.split("#", 1)[0].strip()
        if line:
            out.append(line)
    return out


def _write_text_atomic(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + f".tmp{os.getpid()}")
    tmp.write_text(text)
    os.replace(tmp, path)


def symbol_sets(data_dir: Path, adjustment: str = "raw") -> list[tuple[str, list[str], int]]:
    """(file prefix, symbols, batch size) of every symbol set of the daily bars: the first universe
    (`universe.txt`, files `part-NNNN`) and each extension (`universe-extNN.txt`, files `extNN-NNNN`).
    Every set is fixed once written: its batches name its files."""
    root = _daily_root(data_dir, adjustment)
    out = []
    if (root / "universe.txt").exists():
        out.append(("part", read_symbol_file(root / "universe.txt"), 200))
    exts = [f for f in root.glob("universe-ext*.txt") if re.fullmatch(r"universe-ext\d+\.txt", f.name)]
    for f in sorted(exts, key=lambda f: int(f.stem[len("universe-ext"):])):
        m = re.search(r"batch_size=(\d+)", f.read_text().split("\n", 1)[0])
        out.append((f.stem.removeprefix("universe-"), read_symbol_file(f), int(m.group(1)) if m else 200))
    return out


def download_daily(client: AlpacaClient, data_dir: Path, first_year: int, last_year: int | None = None,
                   adjustment: str = "raw", feed: str = "sip", batch_size: int = 200, workers: int = 4,
                   prefixes: list[str] | None = None) -> int:
    """Fetch the year-batches of every symbol set (or of the sets in `prefixes`) not yet complete."""
    root = _daily_root(data_dir, adjustment)
    uni_file = root / "universe.txt"
    if not uni_file.exists():
        symbols = listed_symbols(snapshot_assets(client, data_dir))
        _write_text_atomic(uni_file, "\n".join(symbols) + "\n")
    now = datetime.now(timezone.utc)
    cutoff = now - RECENT_EMBARGO
    last_year = last_year or cutoff.year

    jobs, n_all, n_sym = [], 0, 0
    for prefix, symbols, bsize in symbol_sets(data_dir, adjustment):
        if prefixes is not None and prefix not in prefixes:
            continue
        if prefix == "part":
            bsize = batch_size
        n_sym += len(symbols)
        batches = [symbols[i:i + bsize] for i in range(0, len(symbols), bsize)]
        for year in range(first_year, last_year + 1):
            for i, batch in enumerate(batches):
                n_all += 1
                path = root / f"year={year}" / f"{prefix}-{i:04d}.parquet"
                meta = read_meta(path)
                if not (meta and meta.get("complete")):
                    jobs.append((year, prefix, i, batch, path))
    log.info("daily: %d symbols; %d of %d year-batches to fetch", n_sym, len(jobs), n_all)

    def run(year: int, prefix: str, i: int, batch: list[str], path: Path) -> int:
        start = f"{year}-01-01T00:00:00Z"
        year_end = datetime(year + 1, 1, 1, tzinfo=timezone.utc)
        stop = min(year_end, cutoff)
        raw = _fetch_daily_batch(client, batch, start, (stop - timedelta(seconds=1)).isoformat().replace("+00:00", "Z"),
                                 adjustment, feed)
        df = pd.DataFrame(raw).rename(columns=_RENAME) if raw else pd.DataFrame(columns=DAILY_SCHEMA.names)
        if raw:
            df["timestamp"] = pd.to_datetime(df["timestamp"], utc=True)
            df = df.drop_duplicates(["symbol", "timestamp"]).sort_values(["symbol", "timestamp"])
        df = df.reindex(columns=DAILY_SCHEMA.names)
        meta = {"year": year, "set": prefix, "batch": i, "symbols": len(batch), "adjustment": adjustment,
                "feed": feed, "fetched_at": now.isoformat(), "complete": year_end <= cutoff, "rows": len(df)}
        table = pa.Table.from_pandas(df, schema=DAILY_SCHEMA, preserve_index=False)
        write_atomic(table.replace_schema_metadata({META_KEY: json.dumps(meta).encode()}), path)
        return len(df)

    t0, done, rows, failed = time.monotonic(), 0, 0, 0
    with ThreadPoolExecutor(max_workers=workers) as pool:
        futs = {pool.submit(run, *j): j for j in jobs}
        for fut in as_completed(futs):
            done += 1
            try:
                rows += fut.result()
            except Exception as e:
                failed += 1
                log.error("daily %d %s batch %d: %s", futs[fut][0], futs[fut][1], futs[fut][2], e)
            if done % 20 == 0 or done == len(jobs):
                el = time.monotonic() - t0
                log.info("daily %d/%d, %s bars, ~%.0f min left", done, len(jobs), f"{rows:,}",
                         el / done * (len(jobs) - done) / 60)
    if failed:
        log.error("daily: %d year-batches failed; rerun to retry", failed)
    return failed


# --- hourly bars of the whole market -----------------------------------------------------

HOURLY_BATCH = 50


def hourly_symbols(data_dir: Path, adjustment: str = "raw") -> list[str]:
    """The symbols of the hourly bars: fixed at the first call as every symbol that has a daily bar."""
    f = data_dir / "bars" / "1Hour" / adjustment / "universe.txt"
    if not f.exists():
        symbols = sorted(symbols_with_bars(data_dir, adjustment))
        if not symbols:
            raise RuntimeError("no daily bars yet: run `market daily` first")
        _write_text_atomic(f, f"# batch_size={HOURLY_BATCH} created={date.today().isoformat()}\n" + "\n".join(symbols) + "\n")
    return read_symbol_file(f)


def download_hourly(client: AlpacaClient, data_dir: Path, first_year: int, last_year: int | None = None,
                    adjustment: str = "raw", feed: str = "sip", workers: int = 4) -> int:
    """Hourly bars (04:00-20:00 New York, as the API cuts them on clock hours) of every symbol with
    daily bars: one file per year and batch of symbols. Complete files are never fetched again; the
    running year is fetched again at each run."""
    root = data_dir / "bars" / "1Hour" / adjustment
    symbols = hourly_symbols(data_dir, adjustment)
    batches = [symbols[i:i + HOURLY_BATCH] for i in range(0, len(symbols), HOURLY_BATCH)]
    now = datetime.now(timezone.utc)
    cutoff = now - RECENT_EMBARGO
    last_year = last_year or cutoff.year
    jobs = []
    for year in range(first_year, last_year + 1):
        for i, batch in enumerate(batches):
            path = root / f"year={year}" / f"part-{i:04d}.parquet"
            meta = read_meta(path)
            if not (meta and meta.get("complete")):
                jobs.append((year, i, batch, path))
    n_all = len(batches) * (last_year - first_year + 1)
    log.info("hourly: %d symbols; %d of %d year-batches to fetch", len(symbols), len(jobs), n_all)

    def run(year: int, i: int, batch: list[str], path: Path) -> int:
        year_end = datetime(year + 1, 1, 1, tzinfo=timezone.utc)
        stop = min(year_end, cutoff)
        raw = _fetch_daily_batch(client, batch, f"{year}-01-01T00:00:00Z",
                                 (stop - timedelta(seconds=1)).isoformat().replace("+00:00", "Z"), adjustment, feed, "1Hour")
        df = pd.DataFrame(raw).rename(columns=_RENAME) if raw else pd.DataFrame(columns=DAILY_SCHEMA.names)
        if raw:
            df["timestamp"] = pd.to_datetime(df["timestamp"], utc=True)
            df = df.drop_duplicates(["symbol", "timestamp"]).sort_values(["symbol", "timestamp"])
        df = df.reindex(columns=DAILY_SCHEMA.names)
        meta = {"year": year, "batch": i, "symbols": len(batch), "timeframe": "1Hour", "adjustment": adjustment,
                "feed": feed, "fetched_at": now.isoformat(), "complete": year_end <= cutoff, "rows": len(df)}
        table = pa.Table.from_pandas(df, schema=DAILY_SCHEMA, preserve_index=False)
        write_atomic(table.replace_schema_metadata({META_KEY: json.dumps(meta).encode()}), path)
        return len(df)

    t0, done, rows, failed = time.monotonic(), 0, 0, 0
    with ThreadPoolExecutor(max_workers=workers) as pool:
        futs = {pool.submit(run, *j): j for j in jobs}
        for fut in as_completed(futs):
            done += 1
            try:
                rows += fut.result()
            except Exception as e:
                failed += 1
                log.error("hourly %d batch %d: %s", futs[fut][0], futs[fut][1], e)
            if done % 20 == 0 or done == len(jobs):
                el = time.monotonic() - t0
                log.info("hourly %d/%d, %s bars, ~%.0f min left", done, len(jobs), f"{rows:,}",
                         el / done * (len(jobs) - done) / 60)
    if failed:
        log.error("hourly: %d year-batches failed; rerun to retry", failed)
    return failed


# --- 1-minute bars of the whole market ----------------------------------------------------
#
# Alpaca cuts a page of bars at about 10,000 underlying 1-minute bars whatever the timeframe (tested
# 2026-12-09: AAPL Q1 2018 takes 5 requests at 1Min, 5Min, 15Min and 1Hour alike), so minute bars cost
# no more requests than hourly ones. A multi-symbol request returns each symbol whole, in time order,
# before the next one: the stream is cut into symbol-months as it comes, with little memory.

MINUTE_BATCH = 50


def _minute_root(data_dir: Path) -> Path:
    return data_dir / "bars" / "1Min" / "market"


def minute_symbols(data_dir: Path) -> list[str]:
    """The symbols of the whole-market minute bars: fixed at the first call as every symbol with a daily bar."""
    f = _minute_root(data_dir) / "universe.txt"
    if not f.exists():
        symbols = sorted(symbols_with_bars(data_dir, "raw"))
        if not symbols:
            raise RuntimeError("no daily bars yet: run `market daily` first")
        _write_text_atomic(f, f"# batch_size={MINUTE_BATCH} created={date.today().isoformat()}\n" + "\n".join(symbols) + "\n")
    return read_symbol_file(f)


def held_minute_months(data_dir: Path, symbol: str, year: int, months: set[int] | None = None) -> set[int]:
    """Months of `year` (or of those in `months`) whose raw 1-minute file for `symbol` is complete (from any download)."""
    d = data_dir / "bars" / "1Min" / "raw" / symbol
    try:
        names = os.listdir(d)
    except FileNotFoundError:
        return set()
    out = set()
    for n in names:
        if (n.startswith(f"{year}-") and n.endswith(".parquet") and len(n) == 15
                and (months is None or int(n[5:7]) in months)):
            meta = read_meta(d / n)
            if meta and meta.get("complete"):
                out.add(int(n[5:7]))
    return out


def _iso(t: datetime) -> str:
    return t.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _minute_pages(client: AlpacaClient, symbols: list[str], start: str, end: str, feed: str) -> Iterator[dict[str, list[dict]]]:
    """Pages of bars ({symbol: bars}) as the API sends them. A batch the API rejects at its first page
    is split; a single rejected symbol is skipped."""
    params = {"symbols": ",".join(symbols), "timeframe": "1Min", "start": start, "end": end,
              "adjustment": "raw", "feed": feed, "limit": 10000, "sort": "asc"}
    url = f"{client.settings.data_url}/v2/stocks/bars"
    first = True
    while True:
        try:
            body = client.get(url, params)
        except AlpacaError as e:
            if not first or ("-> 400" not in str(e) and "-> 422" not in str(e)):
                raise
            if len(symbols) == 1:
                log.warning("skipping %s: %s", symbols[0], str(e)[-120:])
                return
            mid = len(symbols) // 2
            yield from _minute_pages(client, symbols[:mid], start, end, feed)
            yield from _minute_pages(client, symbols[mid:], start, end, feed)
            return
        first = False
        yield body.get("bars") or {}
        token = body.get("next_page_token")
        if not token:
            return
        params["page_token"] = token


class _MonthWriter:
    """Cuts a paged stream into symbol-months (New York calendar months) and writes each one when it is
    finished, except the months in `skip`. The API sends each symbol whole, in time order, before the
    next, but lists the symbols of one page in its own key order (BAC.PRL can come before BAC): so a
    symbol stays open until a page arrives without it, and one that comes back after that is an error.
    With `merge_from` (a fetch that starts inside a month) the bars of a month that began before it are
    added to the bars the file already holds before `merge_from`; every other month is written whole.
    `cutoff` is where the fetch ends: it is kept in each file's meta as `through`."""

    def __init__(self, data_dir: Path, year: int, cutoff: datetime, skip: dict[str, set[int]], feed: str,
                 merge_from: datetime | None = None):
        self.data_dir, self.year, self.cutoff, self.skip, self.feed = data_dir, year, cutoff, skip, feed
        self.merge_from = merge_from
        self.written: set[tuple[str, int]] = set()
        self.windows = [month_window(date(year, m, 1)) for m in range(1, 13)]
        self.bounds = [_iso(w[1]) for w in self.windows]  # ISO strings compare like times
        self.now = datetime.now(timezone.utc)
        self.open: dict[str, list] = {}   # symbol -> [month index, bars of that month]
        self.finished: set[str] = set()
        self.rows = 0

    def add_page(self, page: dict[str, list[dict]]) -> None:
        for sym in [s for s in self.open if s not in page]:
            self._close(sym)
        for sym, bars in page.items():
            if sym in self.finished:
                raise RuntimeError(f"{sym} came back after another symbol: the stream is not symbol-major")
            st = self.open.setdefault(sym, [0, []])
            for b in bars:
                m = st[0]
                while m < 11 and b["t"] >= self.bounds[m]:
                    m += 1
                if m < st[0]:
                    raise RuntimeError(f"{sym}: bars out of time order")
                if m != st[0]:
                    self._write(sym, st[0], st[1])
                    st[0], st[1] = m, []
                st[1].append(b)

    def _write(self, sym: str, m: int, buf: list[dict]) -> None:
        if buf and (m + 1) not in self.skip.get(sym, ()):
            month = date(self.year, m + 1, 1)
            meta = {"symbol": sym, "month": f"{month:%Y-%m}", "timeframe": "1Min", "adjustment": "raw",
                    "feed": self.feed, "fetched_at": self.now.isoformat(), "through": self.cutoff.isoformat(),
                    "complete": self.windows[m][1] <= self.cutoff, "rows": len(buf), "source": "market"}
            path = bar_path(self.data_dir, "1Min", "raw", sym, month)
            table = bars_to_table(buf, meta)
            if self.merge_from is not None and self.windows[m][0] < self.merge_from and path.exists():
                old = pd.read_parquet(path)
                old = old[old["timestamp"] < pd.Timestamp(self.merge_from)]
                df = pd.concat([old, table.to_pandas()], ignore_index=True)
                df = df.drop_duplicates("timestamp", keep="last").sort_values("timestamp")
                meta["rows"] = len(df)
                table = pa.Table.from_pandas(df, schema=SCHEMA, preserve_index=False).replace_schema_metadata(
                    {META_KEY: json.dumps(meta).encode()})
            write_atomic(table, path)
            self.written.add((sym, m))
            self.rows += len(buf)

    def finish_months(self, symbols: list[str], months: set[int]) -> None:
        """Mark complete the files of `months` (1-12) that ended by `cutoff` and got no new bar in this fetch
        (a month that ended after the last bar was fetched). Only for a merging fetch of symbols that every
        earlier fetch asked for, so that the file holds the month whole."""
        for sym in symbols:
            for mo in months:
                m = mo - 1
                if (sym, m) in self.written or self.windows[m][1] > self.cutoff:
                    continue
                path = bar_path(self.data_dir, "1Min", "raw", sym, date(self.year, mo, 1))
                meta = read_meta(path)
                if meta is None or meta.get("complete"):
                    continue
                meta.update(complete=True, through=self.cutoff.isoformat())
                t = pq.read_table(path)
                write_atomic(t.replace_schema_metadata({META_KEY: json.dumps(meta).encode()}), path)

    def _close(self, sym: str) -> None:
        m, buf = self.open.pop(sym)
        self._write(sym, m, buf)
        self.finished.add(sym)

    def close(self) -> None:
        for sym in list(self.open):
            self._close(sym)


def download_minute(client: AlpacaClient, data_dir: Path, first_year: int, last_year: int | None = None,
                    feed: str = "sip", workers: int = 4, batch_size: int = MINUTE_BATCH) -> int:
    """Raw 1-minute bars (extended hours) of every symbol with daily bars, into bars/1Min/raw/<SYM>/<YYYY-MM>.
    Work goes by year and batch of symbols; symbol-months already held complete are not fetched again:
    a symbol with none held that year goes in the batch request, one with some gets a request of its own
    for the span of its missing months, one with all held is left out. A finished batch of a past year is
    recorded in done-YYYY.txt and skipped by later runs. Returns the number of batch-years that failed.
    Once the nightly update runs (`covers_from` in nightly.json), bars from there on are its own: this
    download stops at that time, and a batch-year that ends there is done.
    A symbol that misses January goes in the batch request even if it holds later months (the writer
    skips those): one request per such symbol would cost more than the bars thrown away."""
    symbols = minute_symbols(data_dir)
    batches = [symbols[i:i + batch_size] for i in range(0, len(symbols), batch_size)]
    root = _minute_root(data_dir)
    cutoff = datetime.now(timezone.utc) - RECENT_EMBARGO
    state_file = root / "nightly.json"
    covers = json.loads(state_file.read_text()).get("covers_from") if state_file.exists() else None
    if covers:
        cutoff = min(cutoff, datetime.fromisoformat(covers))
    last_year = last_year or (cutoff - timedelta(seconds=1)).astimezone(NY_TZ).year
    lock = threading.Lock()
    jobs = []
    for year in range(first_year, last_year + 1):
        done_file = root / f"done-{year}.txt"
        done = set(int(x) for x in done_file.read_text().split()) if done_file.exists() else set()
        jobs += [(year, i) for i in range(len(batches)) if i not in done]
    log.info("minute: %d symbols in %d batches; %d of %d batch-years to fetch",
             len(symbols), len(batches), len(jobs), len(batches) * (last_year - first_year + 1))

    def run(year: int, i: int) -> int:
        start = month_window(date(year, 1, 1))[0]
        stop = min(month_window(date(year, 12, 1))[1], cutoff)
        if start >= stop:
            return 0
        last_month = 12 if stop >= month_window(date(year, 12, 1))[1] else ((stop - timedelta(seconds=1)).astimezone(NY_TZ).month)
        need = set(range(1, last_month + 1))
        held = {s: held_minute_months(data_dir, s, year) & need for s in batches[i]}
        whole = [s for s in batches[i] if 1 not in held[s]]
        partial = [s for s in batches[i] if 1 in held[s] and held[s] != need]
        w = _MonthWriter(data_dir, year, cutoff, held, feed)
        if whole:
            for page in _minute_pages(client, whole, _iso(start), _iso(stop - timedelta(seconds=1)), feed):
                w.add_page(page)
            w.close()
        for s in partial:
            missing = sorted(need - held[s])
            a = month_window(date(year, missing[0], 1))[0]
            b = min(month_window(date(year, missing[-1], 1))[1], stop)
            for page in _minute_pages(client, [s], _iso(a), _iso(b - timedelta(seconds=1)), feed):
                w.add_page(page)
            w.close()
        if month_window(date(year, 12, 1))[1] <= cutoff or covers:  # the rest of the year is the nightly's
            with lock:
                root.mkdir(parents=True, exist_ok=True)
                with open(root / f"done-{year}.txt", "a") as f:
                    f.write(f"{i}\n")
        return w.rows

    t0, n, rows, failed = time.monotonic(), 0, 0, 0
    with ThreadPoolExecutor(max_workers=workers) as pool:
        futs = {pool.submit(run, *j): j for j in jobs}
        for fut in as_completed(futs):
            n += 1
            try:
                rows += fut.result()
            except Exception as e:
                failed += 1
                log.error("minute %d batch %d: %s", futs[fut][0], futs[fut][1], e)
            if n % 10 == 0 or n == len(jobs):
                el = time.monotonic() - t0
                log.info("minute %d/%d batch-years, %s bars, ~%.0f min left", n, len(jobs), f"{rows:,}",
                         el / n * (len(jobs) - n) / 60)
    if failed:
        log.error("minute: %d batch-years failed; rerun to retry", failed)
    return failed


def fetch_minute_window(client: AlpacaClient, data_dir: Path, symbols: list[str], start: datetime,
                        stop: datetime, feed: str = "sip", workers: int = 4, batch_size: int = MINUTE_BATCH,
                        label: str = "minute window", merge: bool = False) -> int:
    """Raw 1-minute bars of `symbols` from `start` to `stop`, in batches of symbols, one request stream per
    batch and year, written as symbol-months; months already held complete are skipped. Without `merge`,
    `start` must be a month start and every month is written whole. With `merge` (the nightly update),
    the bars of the month `start` falls in are added to those its file holds before `start`, and months
    that ended by `stop` are marked complete. Returns the number of batches that failed."""
    batches = [symbols[i:i + batch_size] for i in range(0, len(symbols), batch_size)]
    first = start.astimezone(NY_TZ)
    if not merge and month_window(date(first.year, first.month, 1))[0] != start:
        raise ValueError(f"{start} is not a month start: pass merge=True")
    last = (stop - timedelta(seconds=1)).astimezone(NY_TZ)

    def run(batch: list[str]) -> int:
        rows = 0
        for year in range(first.year, last.year + 1):
            a = max(start, month_window(date(year, 1, 1))[0])
            b = min(month_window(date(year, 12, 1))[1], stop)
            if a >= b:
                continue
            months = set(range(first.month if year == first.year else 1, (last.month if year == last.year else 12) + 1))
            held = {s: held_minute_months(data_dir, s, year, months) for s in batch}
            ask = [s for s in batch if held[s] != months]
            if not ask:
                continue
            w = _MonthWriter(data_dir, year, stop, held, feed, merge_from=start if merge else None)
            for page in _minute_pages(client, ask, _iso(a), _iso(b - timedelta(seconds=1)), feed):
                w.add_page(page)
            w.close()
            if merge:
                w.finish_months(ask, months)
            rows += w.rows
        return rows

    log.info("%s: %d symbols in %d batches, %s to %s", label, len(symbols), len(batches), _iso(start), _iso(stop))
    t0, n, rows, failed = time.monotonic(), 0, 0, 0
    with ThreadPoolExecutor(max_workers=workers) as pool:
        futs = {pool.submit(run, b): k for k, b in enumerate(batches)}
        for fut in as_completed(futs):
            n += 1
            try:
                rows += fut.result()
            except Exception as e:
                failed += 1
                log.error("%s batch %d: %s", label, futs[fut], e)
            if n % 25 == 0 or n == len(batches):
                el = time.monotonic() - t0
                log.info("%s %d/%d batches, %s bars, ~%.0f min left", label, n, len(batches), f"{rows:,}",
                         el / n * (len(batches) - n) / 60)
    return failed


# --- nightly update (layer 3) ------------------------------------------------------------

NIGHTLY_BATCH = 200                 # symbols per request stream of the nightly minute fetch (a day is a few pages)
NIGHTLY_LIVE_DAYS = 40              # a symbol traded in this many days is still asked for
EXTENSION_EVERY = timedelta(days=7)  # new listings join the daily bars at most this often (one extension each time)


def live_symbols(data_dir: Path, assets: pd.DataFrame, days: int = NIGHTLY_LIVE_DAYS) -> list[str]:
    """The symbols worth asking for current bars: listed active assets, and every symbol with a traded
    daily bar in the last `days` days (so that a company delisted lately gets its last month whole)."""
    active = assets[assets["status"] == "active"] if "status" in assets.columns else assets
    out = set(listed_symbols(active))
    now = pd.Timestamp.now(tz="UTC")
    since = now - pd.Timedelta(days=days)
    t = load_daily(data_dir, years=sorted({since.year, now.year}), columns=["symbol", "timestamp"], traded_only=True)
    out |= set(t.loc[t["timestamp"] >= since, "symbol"])
    return sorted(out)


def _extension_created(path: Path) -> date | None:
    m = re.search(r"created=(\d{4}-\d{2}-\d{2})", path.read_text().split("\n", 1)[0])
    return date.fromisoformat(m.group(1)) if m else None


def add_new_listings(client: AlpacaClient, data_dir: Path, assets: pd.DataFrame, first_year: int = 2016,
                     workers: int = 4) -> int:
    """Listed symbols of the asset list that no daily symbol set holds (new listings, new tickers) become a
    new extension, at most once every EXTENSION_EVERY, and get their daily bars from `first_year`."""
    known = {s for _, syms, _ in symbol_sets(data_dir) for s in syms}
    new = [s for s in listed_symbols(assets) if s not in known]
    if not new:
        return 0
    root = _daily_root(data_dir, "raw")
    made = [d for d in (_extension_created(f) for f in root.glob("universe-ext*.txt")) if d]
    if made and date.today() - max(made) < EXTENSION_EVERY:
        log.info("daily: %d new listed symbols wait for the next extension (last one %s)", len(new), max(made))
        return 0
    prefix = add_extension(data_dir, new)
    return download_daily(client, data_dir, first_year, workers=workers, prefixes=[prefix]) if prefix else 0


def _daily_files(data_dir: Path) -> dict[str, tuple[str, int]]:
    """symbol -> (file prefix, batch number) of the daily symbol sets."""
    out: dict[str, tuple[str, int]] = {}
    for prefix, syms, bsize in symbol_sets(data_dir):
        for k, sym in enumerate(syms):
            out.setdefault(sym, (prefix, k // bsize))
    return out


def update_daily(client: AlpacaClient, data_dir: Path, symbols: list[str], since: datetime, cutoff: datetime,
                 feed: str = "sip", batch_size: int = 200, workers: int = 4) -> int:
    """Raw daily bars of `symbols` from the New York day of `since` up to `cutoff`, merged into the year files
    of their symbol sets (bars of those symbols from that day on are replaced). Symbols in no set are left
    out (new listings join with the next extension). Returns the number of failed batches (nothing is
    written then)."""
    where = _daily_files(data_dir)
    ask = [s for s in symbols if s in where]
    d = since.astimezone(NY_TZ).date()
    start = datetime(d.year, d.month, d.day, tzinfo=NY_TZ).astimezone(timezone.utc)
    end = _iso(cutoff - timedelta(seconds=1))
    batches = [ask[i:i + batch_size] for i in range(0, len(ask), batch_size)]
    rows, failed = [], 0
    with ThreadPoolExecutor(max_workers=workers) as pool:
        futs = [pool.submit(_fetch_daily_batch, client, b, _iso(start), end, "raw", feed) for b in batches]
        for fut in as_completed(futs):
            try:
                rows += fut.result()
            except Exception as e:
                failed += 1
                log.error("daily update: %s", e)
    if failed:
        return failed
    new = pd.DataFrame(rows).rename(columns=_RENAME) if rows else pd.DataFrame(columns=DAILY_SCHEMA.names)
    new["timestamp"] = pd.to_datetime(new["timestamp"], utc=True)
    new = new.reindex(columns=DAILY_SCHEMA.names)
    new["file"] = new["symbol"].map(lambda x: "%s-%04d" % where[x])
    root = _daily_root(data_dir, "raw")
    by_file: dict[str, list[str]] = {}
    for sym in ask:
        prefix, k = where[sym]
        by_file.setdefault(f"{prefix}-{k:04d}", []).append(sym)
    now, written, n_rows = datetime.now(timezone.utc), 0, 0
    for year in range(start.year, (cutoff - timedelta(seconds=1)).year + 1):
        year_end = datetime(year + 1, 1, 1, tzinfo=timezone.utc)
        part = new[new["timestamp"].dt.year == year]
        for name, syms in by_file.items():
            prefix, k = name.rsplit("-", 1)
            path = root / f"year={year}" / f"{name}.parquet"
            add = part[part["file"] == name].drop(columns="file")
            meta = read_meta(path) or {}
            old = pd.read_parquet(path) if path.exists() else pd.DataFrame(columns=DAILY_SCHEMA.names)
            drop = old["symbol"].isin(syms) & (pd.to_datetime(old["timestamp"], utc=True) >= start)
            complete = year_end <= cutoff
            if add.empty and not drop.any() and (meta.get("complete") or not complete):
                continue
            df = pd.concat([old[~drop], add], ignore_index=True)
            df["timestamp"] = pd.to_datetime(df["timestamp"], utc=True)
            df = df.drop_duplicates(["symbol", "timestamp"], keep="last").sort_values(["symbol", "timestamp"])
            meta = {**meta, "year": year, "set": prefix, "batch": int(k), "adjustment": "raw", "feed": feed,
                    "fetched_at": now.isoformat(), "through": cutoff.isoformat(), "complete": complete, "rows": len(df)}
            table = pa.Table.from_pandas(df.reindex(columns=DAILY_SCHEMA.names), schema=DAILY_SCHEMA, preserve_index=False)
            write_atomic(table.replace_schema_metadata({META_KEY: json.dumps(meta).encode()}), path)
            written += 1
            n_rows += len(add)
    log.info("daily update: %d symbols from %s, %d bars into %d files", len(ask), d, n_rows, written)
    return 0


def _daily_since(data_dir: Path, cutoff: datetime) -> datetime:
    """Without a nightly state: the oldest fetch among this year's daily files (what they may miss)."""
    root = _daily_root(data_dir, "raw") / f"year={cutoff.year}"
    times = [datetime.fromisoformat(m["fetched_at"]) - RECENT_EMBARGO
             for m in (read_meta(f) for f in root.glob("*.parquet")) if m and m.get("fetched_at")]
    return min(times) if times else datetime(cutoff.year, 1, 1, tzinfo=timezone.utc)


def nightly_update(client: AlpacaClient, data_dir: Path, workers: int = 4, feed: str = "sip",
                   first_year: int = 2016) -> int:
    """Layer 3, after the close (extended hours end 20:00 New York). Fetches only what is missing since its
    last full run (state in `bars/1Min/market/nightly.json`: `daily_through`, `through`), so the first run
    catches up and later ones fetch about a day, and a missed night mends itself:
    the asset list (kept by date); corporate actions of this year (last year until complete); daily bars of
    every live symbol, merged into the year files; new listings into the daily bars (an extension at most
    weekly); the whole minute history of symbols listed after the minute universe was fixed; 1-minute bars
    of every live symbol, merged into the month files. Each part's state moves on only when it succeeded.
    Returns the number of failed parts."""
    failed = 0
    today = date.today()
    assets = snapshot_assets(client, data_dir)
    hist = data_dir / "alpaca" / "assets" / f"{today.isoformat()}.parquet"
    hist.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(data_dir / "alpaca" / "assets.parquet", hist)
    root = _minute_root(data_dir)
    state_file = root / "nightly.json"
    state = json.loads(state_file.read_text()) if state_file.exists() else {}
    cutoff = datetime.now(timezone.utc) - RECENT_EMBARGO
    live = live_symbols(data_dir, assets)

    def save(**kw) -> None:
        state.update(kw)
        root.mkdir(parents=True, exist_ok=True)
        _write_text_atomic(state_file, json.dumps(state, indent=1) + "\n")

    if "corp_actions_through" in state:
        bad = update_corporate_actions(client, data_dir, date.fromisoformat(state["corp_actions_through"]))
    else:
        bad = download_corporate_actions(client, data_dir, today.year - 1)
    if not bad:
        save(corp_actions_through=today.isoformat())
    failed += bool(bad)

    since = datetime.fromisoformat(state["daily_through"]) if "daily_through" in state else _daily_since(data_dir, cutoff)
    bad = update_daily(client, data_dir, live, since, cutoff, feed, workers=workers)
    if not bad:
        save(daily_through=cutoff.isoformat())
    failed += bool(bad)
    failed += add_new_listings(client, data_dir, assets, first_year, workers)

    if "through" in state:
        since = datetime.fromisoformat(state["through"])
    else:  # first run: from the start of last month
        ny = (cutoff - timedelta(days=32)).astimezone(NY_TZ)
        since = month_window(date(ny.year, ny.month, 1))[0]
    if "covers_from" not in state:  # every live symbol's minute bars from here on are the nightly's (layer 1 stops here)
        save(covers_from=since.isoformat())
    added_file = root / "added.txt"
    known = set(minute_symbols(data_dir)) | (set(read_symbol_file(added_file)) if added_file.exists() else set())
    new = [s for s in live if s not in known]
    bad = 0
    if new:  # symbols listed after the universe was fixed: their whole history, written whole up to now
        log.info("nightly: history of %d new symbols (%s)", len(new), ", ".join(new[:10]))
        bad = fetch_minute_window(client, data_dir, new, month_window(date(first_year, 1, 1))[0], cutoff, feed,
                                  workers, label="new symbols")
        if not bad:
            root.mkdir(parents=True, exist_ok=True)
            with open(added_file, "a") as f:
                f.writelines(f"{s}  # {today.isoformat()}\n" for s in new)
    rest = [s for s in live if s not in set(new)]
    bad += fetch_minute_window(client, data_dir, rest, since, cutoff, feed, workers, batch_size=NIGHTLY_BATCH,
                               label="nightly minute", merge=True)
    if not bad:
        save(through=cutoff.isoformat(), symbols=len(live))
    failed += bool(bad)
    log.info("nightly: done, %d parts failed", failed)
    return failed


# --- extending the daily universe --------------------------------------------------------

def extension_candidates(data_dir: Path) -> list[str]:
    """Plain tickers named in any symbol column of the corporate actions, and OTC-marked assets:
    the companies the asset list (and so `universe.txt`) leaves out once they are delisted."""
    cand: set[str] = set()
    ca = load_corporate_actions(data_dir)
    for col in [c for c in ca.columns if c.endswith("symbol")]:
        cand |= {s for s in ca[col].dropna().astype(str).unique() if LISTED_SYMBOL.fullmatch(s)}
    assets_file = data_dir / "alpaca" / "assets.parquet"
    if assets_file.exists():
        a = pd.read_parquet(assets_file, columns=["symbol", "exchange"])
        cand |= {s for s in a.loc[a["exchange"] == "OTC", "symbol"] if LISTED_SYMBOL.fullmatch(s)}
    return sorted(cand)


def add_extension(data_dir: Path, candidates: list[str], adjustment: str = "raw",
                  batch_size: int = 100) -> str | None:
    """Write the candidates not in any symbol set yet as a new extension `universe-extNN.txt`
    (never rewriting an existing set). Returns its prefix, or None if nothing is new."""
    root = _daily_root(data_dir, adjustment)
    sets = symbol_sets(data_dir, adjustment)
    if not sets:
        raise RuntimeError(f"{root / 'universe.txt'} is missing: run `market daily` first")
    known = {s for _, syms, _ in sets for s in syms}
    new = sorted(set(candidates) - known)
    if not new:
        return None
    n = max([int(p[3:]) for p, _, _ in sets if p.startswith("ext")], default=0) + 1
    prefix = f"ext{n:02d}"
    _write_text_atomic(root / f"universe-{prefix}.txt",
                       f"# batch_size={batch_size} created={date.today().isoformat()}\n" + "\n".join(new) + "\n")
    log.info("extension %s: %d new symbols (%d candidates, %d already known)", prefix, len(new),
             len(set(candidates)), len(set(candidates) & known))
    return prefix


def symbols_with_bars(data_dir: Path, adjustment: str = "raw", prefix: str | None = None) -> set[str]:
    root = _daily_root(data_dir, adjustment)
    pattern = f"{prefix}-*.parquet" if prefix else "*.parquet"
    files = [str(f) for f in root.glob(f"year=*/{pattern}")]
    if not files:
        return set()
    t = ds.dataset(files, format="parquet").to_table(columns=["symbol"])
    return set(pc.unique(t["symbol"]).to_pylist())


def write_no_bars(data_dir: Path, adjustment: str = "raw") -> list[str]:
    """`no_bars.txt`: symbols of complete extensions that returned no bar in any year. Rewritten
    from the files each time (a set that is not complete yet is left out)."""
    root = _daily_root(data_dir, adjustment)
    empty: set[str] = set()
    for prefix, symbols, _ in symbol_sets(data_dir, adjustment):
        if prefix == "part":
            continue
        files = sorted(root.glob(f"year=*/{prefix}-*.parquet"))
        if not files:
            continue
        empty |= set(symbols) - symbols_with_bars(data_dir, adjustment, prefix)
    _write_text_atomic(root / "no_bars.txt", "".join(s + "\n" for s in sorted(empty)))
    return sorted(empty)


def extend_daily(client: AlpacaClient, data_dir: Path, first_year: int, last_year: int | None = None,
                 adjustment: str = "raw", workers: int = 4, batch_size: int = 100,
                 candidates: list[str] | None = None, limit: int | None = None) -> int:
    """Add the delisted / OTC candidates as a new extension and fetch every extension's year-batches."""
    cand = extension_candidates(data_dir) if candidates is None else candidates
    if limit:
        known = {s for _, syms, _ in symbol_sets(data_dir, adjustment) for s in syms}
        cand = [s for s in cand if s not in known][:limit]
    add_extension(data_dir, cand, adjustment, batch_size)
    prefixes = [p for p, _, _ in symbol_sets(data_dir, adjustment) if p != "part"]
    failed = download_daily(client, data_dir, first_year, last_year, adjustment, workers=workers, prefixes=prefixes)
    if not failed:
        empty = write_no_bars(data_dir, adjustment)
        n = sum(len(s) for p, s, _ in symbol_sets(data_dir, adjustment) if p != "part")
        log.info("extensions: %d symbols, %d with bars, %d without (no_bars.txt)", n, n - len(empty), len(empty))
    return failed


def load_daily(data_dir: Path, adjustment: str = "raw", symbols: list[str] | None = None,
               years: list[int] | None = None, columns: list[str] | None = None,
               table: bool = False, traded_only: bool = False) -> pd.DataFrame | pa.Table:
    """Daily bars of every symbol set (first universe and extensions); `table=True` returns Arrow.
    `traded_only` leaves out the zero-volume bars with which Alpaca fills the gaps in a symbol's history."""
    dataset = ds.dataset(_daily_root(data_dir, adjustment), format="parquet", partitioning="hive",
                         exclude_invalid_files=True)
    flt = None
    if symbols:
        flt = ds.field("symbol").isin(symbols)
    if years:
        f2 = ds.field("year").isin(years)
        flt = f2 if flt is None else flt & f2
    if traded_only:
        f3 = ds.field("volume") > 0
        flt = f3 if flt is None else flt & f3
    t = dataset.to_table(columns=columns, filter=flt)
    return t if table else t.to_pandas()


def daily_groups(data_dir: Path, adjustment: str = "raw", columns: list[str] | None = None,
                 traded_only: bool = False) -> Iterator[pd.DataFrame]:
    """The daily bars one batch of symbols at a time (all years of `part-0007`, then of `part-0008` ...).
    Every symbol is in exactly one batch, so per-symbol work over the whole market needs the memory of
    one batch, not of the ~30M rows (the container is shared and has 4 GB)."""
    root = _daily_root(data_dir, adjustment)
    by_name: dict[str, list[str]] = {}
    for f in root.glob("year=*/*.parquet"):
        by_name.setdefault(f.name, []).append(str(f))
    flt = (ds.field("volume") > 0) if traded_only else None
    for name in sorted(by_name):
        yield ds.dataset(sorted(by_name[name]), format="parquet").to_table(columns=columns, filter=flt).to_pandas()


# --- corporate actions -------------------------------------------------------------------

def _fetch_corporate_actions(client: AlpacaClient, start: str, end: str) -> pd.DataFrame:
    """Every corporate action from `start` to `end` (YYYY-MM-DD), lists and dicts kept as JSON text."""
    params = {"start": start, "end": end, "limit": 1000}
    url = f"{client.settings.data_url}/v1/corporate-actions"
    rows: list[dict] = []
    while True:
        body = client.get(url, params)
        for kind, items in (body.get("corporate_actions") or {}).items():
            for it in items:
                rows.append({"type": kind, **it})
        token = body.get("next_page_token")
        if not token:
            break
        params["page_token"] = token
    df = pd.DataFrame(rows)
    for col in df.columns:  # mixed types across action kinds: keep everything as text but numbers
        if df[col].map(lambda v: isinstance(v, (list, dict))).any():
            df[col] = df[col].map(lambda v: json.dumps(v) if isinstance(v, (list, dict)) else v)
    return df


def _write_corporate_actions(df: pd.DataFrame, path: Path, year: int, **extra) -> None:
    meta = {"year": year, "fetched_at": datetime.now(timezone.utc).isoformat(),
            "complete": date(year, 12, 31) < date.today() - timedelta(days=7), "rows": len(df), **extra}
    table = pa.Table.from_pandas(df, preserve_index=False)
    write_atomic(table.replace_schema_metadata({**(table.schema.metadata or {}),
                                                META_KEY: json.dumps(meta).encode()}), path)
    log.info("corporate actions %d: %d (%s)", year, len(df), df["type"].value_counts().to_dict() if len(df) else {})


def download_corporate_actions(client: AlpacaClient, data_dir: Path, first_year: int,
                               last_year: int | None = None) -> int:
    """Whole years of corporate actions; years already complete are skipped."""
    last_year = last_year or date.today().year
    out = data_dir / "corporate_actions"
    failed = 0
    for year in range(first_year, last_year + 1):
        path = out / f"{year}.parquet"
        meta = read_meta(path)
        if meta and meta.get("complete"):
            continue
        try:
            df = _fetch_corporate_actions(client, f"{year}-01-01", f"{year}-12-31")
        except AlpacaError as e:
            failed += 1
            log.error("corporate actions %d: %s", year, e)
            continue
        _write_corporate_actions(df, path, year)
    return failed


CORP_ACTIONS_OVERLAP = timedelta(days=14)  # actions published late, with a date before the last run


def update_corporate_actions(client: AlpacaClient, data_dir: Path, since: date) -> int:
    """Corporate actions dated from `since` less CORP_ACTIONS_OVERLAP to the end of each year (announced
    future dates included), merged by id into the year files; a year without a file is fetched whole."""
    today = date.today()
    out = data_dir / "corporate_actions"
    failed = 0
    for year in range((since - CORP_ACTIONS_OVERLAP).year, today.year + 1):
        path = out / f"{year}.parquet"
        meta = read_meta(path)
        if meta and meta.get("complete"):
            continue
        start = max(since - CORP_ACTIONS_OVERLAP, date(year, 1, 1)) if path.exists() else date(year, 1, 1)
        try:
            new = _fetch_corporate_actions(client, start.isoformat(), f"{year}-12-31")
        except AlpacaError as e:
            failed += 1
            log.error("corporate actions %d: %s", year, e)
            continue
        if path.exists():
            old = pd.read_parquet(path)
            new = pd.concat([old, new], ignore_index=True).drop_duplicates(["type", "id"], keep="last")
        _write_corporate_actions(new, path, year, since=start.isoformat())
    return failed


def load_corporate_actions(data_dir: Path) -> pd.DataFrame:
    files = sorted((data_dir / "corporate_actions").glob("*.parquet"))
    return pd.concat([pd.read_parquet(f) for f in files], ignore_index=True) if files else pd.DataFrame()
