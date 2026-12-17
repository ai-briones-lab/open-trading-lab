"""Market data for the dashboard: bars of one symbol, symbol search, spikes, corporate actions.

Reads Parquet files only; never a whole bars folder. 1-minute bars are per symbol and month
(``bars/1Min/raw/<SYM>/<YYYY-MM>.parquet``) plus today's live files
(``live/bars/1Min/<SYM>/<YYYY-MM-DD>.parquet``); daily bars hold all symbols per file
(``bars/1Day/raw/year=YYYY/*.parquet``) and are cached per symbol under ``derived/cache/1Day``.
"""

from __future__ import annotations

import bisect
import os
import re
import threading
import time
from datetime import date, datetime, timedelta, timezone
from pathlib import Path
from zoneinfo import ZoneInfo

import duckdb
import numpy as np
import pandas as pd
import pyarrow.parquet as pq

NY = ZoneInfo("America/New_York")
TF_SECONDS = {"1Min": 60, "5Min": 300, "15Min": 900, "1H": 3600, "1D": 86400}
SYMBOL_RE = re.compile(r"^[A-Z0-9.\-/]{1,16}$")
_lock = threading.Lock()


def unix_s(ts: pd.Series) -> pd.Series:
    """Unix seconds of a tz-aware datetime Series, whatever its unit (ns, us, ms)."""
    ts = pd.to_datetime(ts, utc=True)
    return ((ts - pd.Timestamp("1970-01-01", tz="UTC")) // pd.Timedelta(seconds=1)).astype("int64")


def clean_symbol(symbol: str | None) -> str | None:
    if not symbol:
        return None
    s = symbol.strip().upper()
    if not SYMBOL_RE.match(s) or ".." in s or "/" in s:
        raise ValueError(f"Bad symbol: {symbol!r}.")
    return s


def parse_time(value: str | None, end: bool = False) -> pd.Timestamp | None:
    """ISO time or a date (New York session date: start of day, or end of day when ``end``)."""
    if not value:
        return None
    v = value.strip()
    if re.fullmatch(r"\d{4}-\d{2}-\d{2}", v):
        d = pd.Timestamp(v).tz_localize(NY)
        if end:
            d = d + pd.Timedelta(days=1) - pd.Timedelta(microseconds=1)
        return d.tz_convert("UTC")
    ts = pd.Timestamp(v)
    if ts.tzinfo is None:
        ts = ts.tz_localize("UTC")
    return ts.tz_convert("UTC")


def _con() -> duckdb.DuckDBPyConnection:
    return duckdb.connect(config={"threads": 2, "memory_limit": "512MB"})


# ---------------------------------------------------------------- intraday

def _month_files(data_dir: Path, symbol: str) -> list[Path]:
    d = data_dir / "bars" / "1Min" / "raw" / symbol
    if not d.is_dir():
        return []
    return sorted(p for p in d.glob("*.parquet") if re.fullmatch(r"\d{4}-\d{2}\.parquet", p.name))


def _live_files(data_dir: Path, symbol: str) -> list[Path]:
    d = data_dir / "live" / "bars" / "1Min" / symbol
    if not d.is_dir():
        return []
    return sorted(d.glob("*.parquet"))


def _read_1min(files: list[Path], start: pd.Timestamp | None, end: pd.Timestamp | None) -> pd.DataFrame:
    cols = ["timestamp", "open", "high", "low", "close", "volume", "vwap"]
    if not files:
        return pd.DataFrame(columns=cols)
    filters = []
    if start is not None:
        filters.append(("timestamp", ">=", start))
    if end is not None:
        filters.append(("timestamp", "<=", end))
    frames = []
    for f in files:
        t = pq.read_table(f, columns=cols, filters=filters or None)
        if t.num_rows:
            frames.append(t.to_pandas())
    if not frames:
        return pd.DataFrame(columns=cols)
    df = pd.concat(frames, ignore_index=True)
    df["timestamp"] = pd.to_datetime(df["timestamp"], utc=True)
    return df.drop_duplicates("timestamp", keep="last").sort_values("timestamp", ignore_index=True)


def _regular(df: pd.DataFrame) -> pd.DataFrame:
    if df.empty:
        return df
    local = df["timestamp"].dt.tz_convert(NY)
    mins = local.dt.hour * 60 + local.dt.minute
    keep = (mins >= 570) & (mins < 960) & (local.dt.dayofweek < 5)
    return df[keep.values]


def files_for_range(data_dir: Path, symbol: str, start: pd.Timestamp | None, end: pd.Timestamp | None) -> list[Path]:
    out = []
    lo = start.strftime("%Y-%m") if start is not None else "0000-00"
    hi = end.strftime("%Y-%m") if end is not None else "9999-99"
    for f in _month_files(data_dir, symbol):
        if lo <= f.stem <= hi:
            out.append(f)
    lo_d = start.tz_convert(NY).strftime("%Y-%m-%d") if start is not None else "0000"
    hi_d = end.tz_convert(NY).strftime("%Y-%m-%d") if end is not None else "9999"
    for f in _live_files(data_dir, symbol):
        if lo_d <= f.stem <= hi_d:
            out.append(f)
    return out


def default_intraday_range(data_dir: Path, symbol: str, ext: bool, sessions: int = 2):
    """The last ``sessions`` New York dates with bars."""
    files = _month_files(data_dir, symbol)
    live = _live_files(data_dir, symbol)
    tail = (files[-2:] if files else []) + live[-sessions:]
    df = _read_1min(tail, None, None)
    if not ext:
        df = _regular(df)
    if df.empty:
        return None, None
    days = df["timestamp"].dt.tz_convert(NY).dt.date
    keep = sorted(set(days))[-sessions:]
    start = pd.Timestamp(keep[0]).tz_localize(NY).tz_convert("UTC")
    return start, None


def intraday_bars(data_dir: Path, symbol: str, tf: str, start, end, ext: bool, limit: int) -> pd.DataFrame:
    """Columns t (unix s), o h l c v vw."""
    if start is None and end is None:
        start, end = default_intraday_range(data_dir, symbol, ext)
        if start is None:
            return pd.DataFrame(columns=["t", "o", "h", "l", "c", "v", "vw"])
    df = _read_1min(files_for_range(data_dir, symbol, start, end), start, end)
    if not ext:
        df = _regular(df)
    if df.empty:
        return pd.DataFrame(columns=["t", "o", "h", "l", "c", "v", "vw"])
    t = unix_s(df["timestamp"])
    step = TF_SECONDS[tf]
    if step == 3600:
        b = t - ((t - 1800) % 3600)       # hours start at :30 so the session's first hour is 09:30-10:30
    else:
        b = t - (t % step)
    out = pd.DataFrame({"t": b.values, "o": df["open"].values, "h": df["high"].values, "l": df["low"].values,
                        "c": df["close"].values, "v": df["volume"].values,
                        "pv": (df["vwap"].fillna(df["close"]) * df["volume"]).values})
    if step > 60:
        g = out.groupby("t", sort=True)
        out = pd.DataFrame({"o": g["o"].first(), "h": g["h"].max(), "l": g["l"].min(), "c": g["c"].last(),
                            "v": g["v"].sum(), "pv": g["pv"].sum()}).reset_index()
    out["vw"] = np.where(out["v"] > 0, out["pv"] / out["v"].where(out["v"] > 0, 1), out["c"])
    out = out.drop(columns="pv")
    if limit and len(out) > limit:
        out = out.iloc[-limit:]
    return out.reset_index(drop=True)


# ---------------------------------------------------------------- daily

def _daily_cache_path(data_dir: Path, symbol: str) -> Path:
    return data_dir / "derived" / "cache" / "1Day" / f"{symbol.replace('/', '_')}.parquet"


def _daily_source_mtime(data_dir: Path) -> float:
    root = data_dir / "bars" / "1Day" / "raw"
    if not root.is_dir():
        return 0.0
    m = root.stat().st_mtime
    for d in root.glob("year=*"):
        m = max(m, d.stat().st_mtime)
    return m


def daily_all(data_dir: Path, symbol: str) -> pd.DataFrame:
    """All raw daily bars of one symbol (timestamp, open..vwap), cached per symbol."""
    root = data_dir / "bars" / "1Day" / "raw"
    cols = ["timestamp", "open", "high", "low", "close", "volume", "vwap"]
    if not root.is_dir():
        return pd.DataFrame(columns=cols)
    cache = _daily_cache_path(data_dir, symbol)
    src_m = _daily_source_mtime(data_dir)
    if cache.exists() and cache.stat().st_mtime >= src_m:
        try:
            return pd.read_parquet(cache)
        except Exception:
            pass
    con = _con()
    try:
        df = con.execute(
            "SELECT timestamp, open, high, low, close, volume, vwap FROM read_parquet(?, hive_partitioning=false, "
            "union_by_name=true) WHERE symbol = ? ORDER BY timestamp",
            [str(root / "year=*" / "*.parquet"), symbol]).df()
    except duckdb.IOException:
        df = pd.DataFrame(columns=cols)
    finally:
        con.close()
    if not df.empty:
        df["timestamp"] = pd.to_datetime(df["timestamp"], utc=True)
        df = df.drop_duplicates("timestamp", keep="last").reset_index(drop=True)
        try:
            cache.parent.mkdir(parents=True, exist_ok=True)
            tmp = cache.with_suffix(f".{os.getpid()}.{threading.get_ident()}.tmp")
            df.to_parquet(tmp, index=False)
            os.replace(tmp, cache)
        except OSError:
            pass
    return df


def daily_bars(data_dir: Path, symbol: str, start, end, limit: int) -> pd.DataFrame:
    df = daily_all(data_dir, symbol)
    if df.empty:
        return pd.DataFrame(columns=["t", "o", "h", "l", "c", "v", "vw"])
    if start is None and end is None:
        start = df["timestamp"].iloc[-1] - pd.DateOffset(years=2)
    if start is not None:
        df = df[df["timestamp"] >= start]
    if end is not None:
        df = df[df["timestamp"] <= end]
    out = pd.DataFrame({"t": unix_s(df["timestamp"]).values, "o": df["open"].values,
                        "h": df["high"].values, "l": df["low"].values, "c": df["close"].values,
                        "v": df["volume"].values, "vw": df["vwap"].fillna(df["close"]).values})
    if limit and len(out) > limit:
        out = out.iloc[-limit:]
    return out.reset_index(drop=True)


def bars(data_dir: Path, symbol: str, tf: str, start=None, end=None, ext: bool = False, limit: int = 5000):
    if tf == "1D":
        return daily_bars(data_dir, symbol, start, end, limit)
    return intraday_bars(data_dir, symbol, tf, start, end, ext, limit)


_last_cache: dict[str, tuple[float, float | None, str | None]] = {}


def last_bar(data_dir: Path, symbol: str) -> tuple[float | None, str | None]:
    """(close, ISO ts) of the latest 1-minute bar known (live files first), cached 20 s."""
    now = time.time()
    hit = _last_cache.get(symbol)
    if hit and now - hit[0] < 20:
        return hit[1], hit[2]
    price = ts = None
    for files in (_live_files(data_dir, symbol)[-1:], _month_files(data_dir, symbol)[-1:]):
        if not files:
            continue
        try:
            t = pq.read_table(files[0], columns=["timestamp", "close"])
        except Exception:
            continue
        if t.num_rows:
            df = t.to_pandas().sort_values("timestamp")
            price = float(df["close"].iloc[-1])
            ts = pd.Timestamp(df["timestamp"].iloc[-1]).tz_convert("UTC").strftime("%Y-%m-%dT%H:%M:%SZ")
            break
    _last_cache[symbol] = (now, price, ts)
    return price, ts


def last_daily(data_dir: Path, symbol: str) -> str | None:
    df = daily_all(data_dir, symbol)
    if df.empty:
        return None
    return pd.Timestamp(df["timestamp"].iloc[-1]).strftime("%Y-%m-%dT%H:%M:%SZ")


# ---------------------------------------------------------------- alignment

def align_down(bar_ts: list[int], t: int) -> int | None:
    i = bisect.bisect_right(bar_ts, t) - 1
    return bar_ts[i] if i >= 0 else None


def align_up(bar_ts: list[int], t: int) -> int | None:
    i = bisect.bisect_left(bar_ts, t)
    return bar_ts[i] if i < len(bar_ts) else None


def iso_to_unix(ts: str) -> int:
    return int(pd.Timestamp(ts).tz_convert("UTC").timestamp()) if pd.Timestamp(ts).tzinfo else \
        int(pd.Timestamp(ts).tz_localize("UTC").timestamp())


def date_unix(d, hour: int = 0, minute: int = 0) -> int:
    dt = datetime(d.year, d.month, d.day, hour, minute, tzinfo=NY)
    return int(dt.timestamp())


# ---------------------------------------------------------------- reference tables

_ref: dict[str, tuple[float, pd.DataFrame]] = {}


def _cached_parquet(path: Path, columns=None) -> pd.DataFrame:
    key = f"{path}|{columns}"
    if not path.exists():
        return pd.DataFrame(columns=columns or [])
    m = path.stat().st_mtime
    with _lock:
        hit = _ref.get(key)
        if hit and hit[0] == m:
            return hit[1]
    df = pd.read_parquet(path, columns=columns)
    with _lock:
        _ref[key] = (m, df)
    return df


def securities(data_dir: Path) -> pd.DataFrame:
    return _cached_parquet(data_dir / "reference" / "securities.parquet",
                           ["sid", "symbol", "names", "exchange", "first_date", "last_date"])


def search_symbols(data_dir: Path, q: str, limit: int, book_symbols: set[str]) -> list[dict]:
    sec = securities(data_dir)
    q = (q or "").strip()
    if sec.empty:
        return []
    if q:
        qu = q.upper()
        sym = sec["symbol"].fillna("")
        names = sec["names"].fillna("")
        exact = sec[sym == qu]
        pref = sec[sym.str.startswith(qu) & (sym != qu)].sort_values("symbol", key=lambda s: s.str.len())
        cont = sec[names.str.contains(q, case=False, regex=False) & ~sym.str.startswith(qu)]
        res = pd.concat([exact, pref, cont])
    else:
        res = sec[sec["symbol"].isin(book_symbols)] if book_symbols else sec.iloc[:0]
        if len(res) < limit:
            res = pd.concat([res, sec[sec["symbol"].isin(["SPY", "QQQ", "IWM"])]])
    # most recent listing first among equal symbols
    res = res.sort_values("last_date", ascending=False, kind="stable") if not q else res
    res = res.drop_duplicates("sid").head(limit)
    root = data_dir / "bars" / "1Min" / "raw"
    out = []
    for r in res.itertuples(index=False):
        name = r.names if isinstance(r.names, str) else None
        if name and "|" in name:
            name = name.split("|")[-1].strip()
        out.append({"symbol": r.symbol, "sid": r.sid, "name": name,
                    "exchange": r.exchange if isinstance(r.exchange, str) else None,
                    "first_date": str(r.first_date) if pd.notna(r.first_date) else None,
                    "last_date": str(r.last_date) if pd.notna(r.last_date) else None,
                    "has_1min": (root / r.symbol).is_dir(), "in_books": r.symbol in book_symbols})
    return out


def spikes(data_dir: Path) -> pd.DataFrame:
    return _cached_parquet(data_dir / "events" / "spikes.parquet")


def actions(data_dir: Path, symbol: str, start: pd.Timestamp | None, end: pd.Timestamp | None) -> list[dict]:
    root = data_dir / "corporate_actions"
    if not root.is_dir():
        return []
    y0 = start.year if start is not None else 0
    y1 = end.year if end is not None else 9999
    want = ["type", "symbol", "ex_date", "rate", "cash_rate", "new_rate", "old_rate", "new_symbol", "old_symbol",
            "effective_date", "process_date"]
    frames = []
    for f in sorted(root.glob("*.parquet")):
        if f.stem.isdigit() and not (y0 - 1 <= int(f.stem) <= y1 + 1):
            continue
        names = set(pq.ParquetFile(f).schema_arrow.names)
        cols = [c for c in want if c in names]
        if "symbol" not in names:
            continue
        t = pq.read_table(f, columns=cols, filters=[("symbol", "=", symbol)])
        if t.num_rows:
            frames.append(t.to_pandas())
    if not frames:
        return []
    df = pd.concat(frames, ignore_index=True)
    out = []
    for r in df.to_dict("records"):
        d = r.get("ex_date") or r.get("effective_date") or r.get("process_date")
        if not isinstance(d, str):
            continue
        try:
            day = date.fromisoformat(d[:10])
        except ValueError:
            continue
        ts = pd.Timestamp(day).tz_localize(NY).tz_convert("UTC")
        if (start is not None and ts < start - pd.Timedelta(days=1)) or (end is not None and ts > end):
            continue
        typ = r.get("type") or "action"
        text = typ.replace("_", " ")
        if r.get("new_rate") == r.get("new_rate") and r.get("new_rate") and r.get("old_rate"):
            text += f" {r['new_rate']:g}:{r['old_rate']:g}"
        elif r.get("rate") == r.get("rate") and r.get("rate") is not None:
            text += f" {r['rate']:g}"
        elif r.get("cash_rate") == r.get("cash_rate") and r.get("cash_rate") is not None:
            text += f" cash {r['cash_rate']:g}"
        if isinstance(r.get("new_symbol"), str) and r["new_symbol"] != symbol:
            text += f" -> {r['new_symbol']}"
        out.append({"date": day.isoformat(), "type": typ, "text": text})
    seen, uniq = set(), []
    for a in sorted(out, key=lambda a: a["date"]):
        k = (a["date"], a["type"], a["text"])
        if k not in seen:
            seen.add(k)
            uniq.append(a)
    return uniq


# ---------------------------------------------------------------- folder sizes (data health)

_sizes: dict[str, tuple[float, dict]] = {}
_sizes_running: set[str] = set()


def folder_stats(path: Path, ttl: float = 600) -> dict | None:
    """{files, size_mb, newest} of a folder, cached ``ttl`` seconds, computed in a background thread."""
    key = str(path)
    now = time.time()
    hit = _sizes.get(key)
    if hit and now - hit[0] < ttl:
        return hit[1]

    def work():
        files = size = 0
        newest = 0.0
        if path.is_file():
            st = path.stat()
            files, size, newest = 1, st.st_size, st.st_mtime
        else:
            for dirpath, _, names in os.walk(path):
                for n in names:
                    try:
                        st = os.stat(os.path.join(dirpath, n))
                    except OSError:
                        continue
                    files += 1
                    size += st.st_size
                    newest = max(newest, st.st_mtime)
        _sizes[key] = (time.time(), {
            "files": files, "size_mb": round(size / 2**20, 1),
            "newest": datetime.fromtimestamp(newest, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ") if newest else None})
        _sizes_running.discard(key)

    if key not in _sizes_running:
        _sizes_running.add(key)
        if hit is None:
            work()            # first call: walk now (the whole data folder takes well under a second)
            return _sizes[key][1]
        threading.Thread(target=work, daemon=True).start()
    return hit[1] if hit else None


def ny_today(now: datetime | None = None) -> date:
    return (now or datetime.now(timezone.utc)).astimezone(NY).date()


def ny_day_bounds(day: date) -> tuple[str, str]:
    """UTC ISO bounds [start, end) of a New York date."""
    a = datetime(day.year, day.month, day.day, tzinfo=NY).astimezone(timezone.utc)
    b = (datetime(day.year, day.month, day.day, tzinfo=NY) + timedelta(days=1)).astimezone(timezone.utc)
    f = "%Y-%m-%dT%H:%M:%SZ"
    return a.strftime(f), b.strftime(f)
