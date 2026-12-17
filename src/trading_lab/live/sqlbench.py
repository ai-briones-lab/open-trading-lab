"""SQL workbench: one read-only statement on DuckDB (Parquet views + a mirror of the live tables)
or on the live database itself through the read-only login.

Safety, in layers:
1. ``check_sql``: one statement, first keyword from an allow-list, no forbidden keyword anywhere
   (comments, string literals and quoted identifiers are blanked first).
2. DuckDB: after the views are built the connection is locked down: ``allowed_directories`` = the
   data folder, ``enable_external_access=false``, no extension autoload/autoinstall,
   ``lock_configuration=true``; ``memory_limit`` 1GB, 4 threads. A query is interrupted at 10 s.
3. Live database: read-only login in production; SQLite gets ``PRAGMA query_only``; 10 s timeout
   (SQL Server: the driver's query timeout; SQLite: a progress handler).
"""

from __future__ import annotations

import datetime as dt
import os
import decimal
import math
import re
import threading
import time
from pathlib import Path

import duckdb
import pandas as pd
from sqlalchemy import func, select, text
from sqlalchemy.engine import Engine

from . import schema as S

TIMEOUT_S = 10.0
MAX_ROWS = 5000
MIRROR_MAX_AGE = 15.0
LIVE_TABLES = ["strategy", "book", "decision", "order_", "order_event", "fill", "cash_ledger", "position", "trade",
               "equity_snapshot", "reconciliation", "alert", "heartbeat", "control", "saved_query"]

FIRST_OK = {"duckdb": {"select", "with", "explain", "describe", "show", "summarize", "from", "values", "table"},
            "mssql": {"select", "with"}}
FORBIDDEN = {"attach", "detach", "copy", "install", "load", "pragma", "set", "reset", "export", "import", "create",
             "insert", "update", "delete", "drop", "alter", "call", "merge", "truncate", "grant", "revoke", "exec",
             "execute", "into", "use", "checkpoint", "vacuum", "begin", "commit", "rollback", "declare",
             "openrowset", "openquery", "opendatasource", "bulk", "shutdown", "kill", "dbcc", "backup", "restore",
             "reconfigure", "deny", "upsert", "sp_executesql", "xp_cmdshell"}


class SqlError(Exception):
    """A user-facing error (HTTP 400)."""


def _blank(sql: str) -> str:
    """Comments, string literals and quoted identifiers replaced by spaces (keeps statement structure)."""
    out, i, n = [], 0, len(sql)
    while i < n:
        ch = sql[i]
        if sql.startswith("--", i):
            j = sql.find("\n", i)
            j = n if j < 0 else j
            out.append(" ")
            i = j
        elif sql.startswith("/*", i):
            j = sql.find("*/", i + 2)
            if j < 0:
                raise SqlError("Unclosed /* comment.")
            out.append(" ")
            i = j + 2
        elif ch in "'\"[`":
            close = {"'": "'", '"': '"', "[": "]", "`": "`"}[ch]
            j = i + 1
            while True:
                k = sql.find(close, j)
                if k < 0:
                    raise SqlError("Unclosed quote.")
                if close != "]" and sql.startswith(close * 2, k):
                    j = k + 2
                    continue
                break
            out.append(" '' " if ch == "'" else " q ")
            i = k + 1
        elif ch == "$" and re.match(r"\$[A-Za-z_]*\$", sql[i:]):
            tag = re.match(r"\$[A-Za-z_]*\$", sql[i:]).group(0)
            k = sql.find(tag, i + len(tag))
            if k < 0:
                raise SqlError("Unclosed dollar-quoted string.")
            out.append(" '' ")
            i = k + len(tag)
        else:
            out.append(ch)
            i += 1
    return "".join(out)


def check_sql(sql: str, target: str) -> str:
    """The statement without a trailing semicolon, or SqlError."""
    if not sql or not sql.strip():
        raise SqlError("Empty query.")
    if len(sql) > 100_000:
        raise SqlError("Query too long.")
    bare = _blank(sql)
    body = bare.strip()
    while body.endswith(";"):
        body = body[:-1].rstrip()
    if ";" in body:
        raise SqlError("One statement at a time.")
    words = re.findall(r"[A-Za-z_][A-Za-z_0-9]*", body)
    if not words:
        raise SqlError("No statement found.")
    first = words[0].lower()
    allowed = FIRST_OK["duckdb" if target == "duckdb" else "mssql"]
    if first not in allowed:
        raise SqlError(f"Only read-only statements are allowed ({', '.join(sorted(allowed)).upper()}); "
                       f"got {first.upper()}.")
    bad = sorted({w.lower() for w in words} & FORBIDDEN)
    if bad:
        raise SqlError(f"Keyword not allowed in the workbench: {bad[0].upper()}.")
    if target == "duckdb" and re.search(r"\b(write_\w+|query|query_table|getenv)\s*\(", body, re.I):
        raise SqlError("This function is not allowed in the workbench.")
    # strip a trailing semicolon from the original text too
    s = sql.rstrip()
    while s.endswith(";"):
        s = s[:-1].rstrip()
    return s


def json_value(v):
    if v is None:
        return None
    if isinstance(v, float):
        return None if (math.isnan(v) or math.isinf(v)) else v
    if isinstance(v, decimal.Decimal):
        f = float(v)
        return None if (math.isnan(f) or math.isinf(f)) else f
    if isinstance(v, (bool, int, str)):
        return v
    if isinstance(v, pd.Timestamp):
        if pd.isna(v):
            return None
        if v.tzinfo is not None:
            return v.tz_convert("UTC").strftime("%Y-%m-%dT%H:%M:%S") + "Z"
        return v.isoformat()
    if isinstance(v, dt.datetime):
        if v.tzinfo is not None:
            return v.astimezone(dt.timezone.utc).replace(tzinfo=None).isoformat() + "Z"
        return v.isoformat()
    if isinstance(v, (dt.date, dt.time)):
        return v.isoformat()
    if isinstance(v, dt.timedelta):
        return str(v)
    if isinstance(v, (bytes, bytearray, memoryview)):
        return bytes(v).hex()
    if isinstance(v, (list, tuple)):
        return [json_value(x) for x in v]
    if isinstance(v, dict):
        return {str(k): json_value(x) for k, x in v.items()}
    if hasattr(v, "item"):                   # numpy scalars
        return json_value(v.item())
    return str(v)


# ---------------------------------------------------------------- DuckDB

def _views(data_dir: Path) -> dict[str, tuple[str, str]]:
    """name -> (SQL body, note). Only views whose files exist are created."""
    d = data_dir
    q = lambda p: "'" + str(p).replace("'", "''") + "'"
    v = {}
    hive = _bars_1min_links(d)
    if hive is not None:
        v["bars_1min"] = (
            f"SELECT symbol, timestamp, open, high, low, close, volume, trade_count, vwap FROM "
            f"read_parquet({q(hive / '*/*.parquet')}, hive_partitioning=true, hive_types={{'symbol': VARCHAR}})",
            "1-minute bars, raw prices, UTC; filter symbol. Faster for one symbol: bars_1min_of('SPY')")
    if any((d / "bars" / "1Day" / "raw").glob("year=*/*.parquet")):
        v["bars_1day"] = (
            f"SELECT symbol, timestamp, open, high, low, close, volume, trade_count, vwap FROM "
            f"read_parquet({q(d / 'bars/1Day/raw/year=*/*.parquet')}, hive_partitioning=false, union_by_name=true)",
            "daily bars, raw prices, all symbols")
    if any((d / "live" / "bars" / "1Min").glob("*/*.parquet")):
        v["live_bars_1min"] = (
            f"SELECT regexp_extract(filename, '/([^/]+)/[^/]+\\.parquet$', 1) AS symbol, * EXCLUDE (filename) "
            f"FROM read_parquet({q(d / 'live/bars/1Min/*/*.parquet')}, filename=true, union_by_name=true)",
            "today's 1-minute bars from the live feed")
    else:
        v["live_bars_1min"] = (
            "SELECT CAST(NULL AS VARCHAR) AS symbol, CAST(NULL AS TIMESTAMPTZ) AS timestamp, "
            "CAST(NULL AS DOUBLE) AS open, CAST(NULL AS DOUBLE) AS high, CAST(NULL AS DOUBLE) AS low, "
            "CAST(NULL AS DOUBLE) AS close, CAST(NULL AS DOUBLE) AS volume, CAST(NULL AS BIGINT) AS trade_count, "
            "CAST(NULL AS DOUBLE) AS vwap WHERE false", "today's 1-minute bars from the live feed (none yet)")
    if (d / "reference" / "securities.parquet").exists():
        v["securities"] = (f"SELECT * FROM read_parquet({q(d / 'reference/securities.parquet')})",
                           "one row per security id (sid); names, exchange, first and last date")
    if (d / "events" / "spikes.parquet").exists():
        v["spikes"] = (f"SELECT * FROM read_parquet({q(d / 'events/spikes.parquet')})",
                       "spike days: big daily moves on high volume")
    if any((d / "corporate_actions").glob("*.parquet")):
        v["corporate_actions"] = (f"SELECT * FROM read_parquet({q(d / 'corporate_actions/*.parquet')}, "
                                  f"union_by_name=true)", "splits, dividends, mergers, symbol changes")
    if (d / "derived" / "daily" / "sp500.parquet").exists():
        v["daily_sp500"] = (f"SELECT * FROM read_parquet({q(d / 'derived/daily/sp500.parquet')})",
                            "adjusted daily panel of S&P 500 members (in_index marks membership)")
    if (d / "derived" / "daily" / "etf.parquet").exists():
        v["daily_etf"] = (f"SELECT * FROM read_parquet({q(d / 'derived/daily/etf.parquet')})",
                          "adjusted daily panel of ETFs")
    if any((d / "derived" / "intraday" / "5Min").glob("*.parquet")):
        v["intraday_5min"] = (
            f"SELECT regexp_extract(filename, '/([^/]+)\\.parquet$', 1) AS symbol, * EXCLUDE (filename) FROM "
            f"read_parquet({q(d / 'derived/intraday/5Min/*.parquet')}, filename=true, union_by_name=true)",
            "5-minute regular-session bars, raw, slot 0..77; filter symbol")
    return v


def _bars_1min_links(d: Path) -> Path | None:
    """A hive-style folder of links (``symbol=<SYM>`` -> ``bars/1Min/raw/<SYM>``) so that DuckDB prunes on
    ``symbol`` before it opens any file. Kept under ``derived/cache/hive``; new symbols are linked at start."""
    raw = d / "bars" / "1Min" / "raw"
    if not raw.is_dir():
        return None
    hive = d / "derived" / "cache" / "hive" / "bars_1min"
    try:
        hive.mkdir(parents=True, exist_ok=True)
        have = {e.name for e in os.scandir(hive)}
        for e in os.scandir(raw):
            if e.is_dir() and f"symbol={e.name}" not in have and "=" not in e.name:
                os.symlink(os.path.relpath(e.path, hive), hive / f"symbol={e.name}")
    except OSError:
        return None
    return hive if any(hive.iterdir()) else None


class DuckBench:
    def __init__(self, data_dir: Path, ro_engine: Engine | None):
        self.data_dir = Path(data_dir)
        self.ro_engine = ro_engine
        self._lock = threading.Lock()
        self._mirror_lock = threading.Lock()
        self._mirrored_at = 0.0
        self.con: duckdb.DuckDBPyConnection | None = None
        self.views: dict[str, tuple[str, str]] = {}
        self.lockdown: list[str] = []
        self.error: str | None = None

    def connect(self) -> duckdb.DuckDBPyConnection:
        with self._lock:
            if self.con is not None:
                return self.con
            con = duckdb.connect(config={"memory_limit": "1GB", "threads": 4})
            con.execute("SET TimeZone='UTC'")
            self.views = _views(self.data_dir)
            for name, (body, _) in self.views.items():
                con.execute(f"CREATE OR REPLACE VIEW {name} AS {body}")
            hive = self.data_dir / "derived" / "cache" / "hive" / "bars_1min"
            if "bars_1min" in self.views:
                root_q = str(hive).replace("'", "''")
                con.execute(f"CREATE OR REPLACE MACRO bars_1min_of(sym) AS TABLE SELECT sym AS symbol, timestamp, open, "
                            f"high, low, close, volume, trade_count, vwap FROM "
                            f"read_parquet('{root_q}/symbol=' || sym || '/*.parquet')")
            con.execute("CREATE SCHEMA IF NOT EXISTS live")
            self._create_empty_live(con)
            done = []
            root = str(self.data_dir.resolve()).rstrip("/") + "/"
            for stmt in (f"SET allowed_directories=['{root}']", "SET enable_external_access=false",
                         "SET autoinstall_known_extensions=false", "SET autoload_known_extensions=false",
                         "SET allow_community_extensions=false", "SET lock_configuration=true"):
                try:
                    con.execute(stmt)
                    done.append(stmt.replace("SET ", ""))
                except duckdb.Error:
                    pass
            self.lockdown = done
            self.con = con
            return con

    def _create_empty_live(self, con) -> None:
        for t in LIVE_TABLES:
            cols = ", ".join(f'"{c.name}" {_duck_type(c.type)}' for c in S.metadata.tables[t].columns)
            con.execute(f'CREATE TABLE IF NOT EXISTS live."{t}" ({cols})')

    def refresh_live(self, force: bool = False) -> None:
        if self.ro_engine is None:
            return
        if not force and time.time() - self._mirrored_at < MIRROR_MAX_AGE:
            return
        con = self.connect()
        with self._mirror_lock:
            if not force and time.time() - self._mirrored_at < MIRROR_MAX_AGE:
                return
            frames = {}
            with self.ro_engine.connect() as c:
                for t in LIVE_TABLES:
                    tab = S.metadata.tables[t]
                    try:
                        frames[t] = pd.read_sql(select(tab), c)
                    except Exception:
                        frames[t] = None
            cur = con.cursor()
            try:
                cur.execute("BEGIN TRANSACTION")
                for t, df in frames.items():
                    if df is None:
                        continue
                    tab = S.metadata.tables[t]
                    cur.execute(f'DELETE FROM live."{t}"')
                    if len(df):
                        for col in tab.columns:          # keep declared types
                            if isinstance(col.type, S.Float):
                                df[col.name] = pd.to_numeric(df[col.name], errors="coerce").astype("float64")
                            elif isinstance(col.type, S.Integer):
                                df[col.name] = pd.to_numeric(df[col.name], errors="coerce").astype("Int64")
                            else:
                                df[col.name] = df[col.name].astype(object).where(df[col.name].notna(), None)
                        cur.register("_mirror_df", df)
                        names = ", ".join(f'"{c.name}"' for c in tab.columns)
                        cur.execute(f'INSERT INTO live."{t}" ({names}) SELECT {names} FROM _mirror_df')
                        cur.unregister("_mirror_df")
                cur.execute("COMMIT")
            except Exception:
                try:
                    cur.execute("ROLLBACK")
                except duckdb.Error:
                    pass
                raise
            finally:
                cur.close()
            self._mirrored_at = time.time()

    def run(self, sql: str, limit: int) -> dict:
        stmt = check_sql(sql, "duckdb")
        con = self.connect()
        try:
            self.refresh_live()
        except Exception as e:  # the Parquet views still work without the mirror
            self.error = f"live mirror: {e}"
        cur = con.cursor()
        timer = threading.Timer(TIMEOUT_S, cur.interrupt)
        t0 = time.perf_counter()
        timer.start()
        try:
            cur.execute(stmt)
            if cur.description is None:
                cols, rows = [], []
            else:
                cols = [{"name": d[0], "type": str(d[1])} for d in cur.description]
                rows = _fetch_arrow(cur, limit + 1)
        except duckdb.InterruptException:
            raise SqlError(f"Query stopped after {TIMEOUT_S:.0f} s.")
        except duckdb.Error as e:
            if time.perf_counter() - t0 >= TIMEOUT_S - 0.05 and "interrupt" in str(e).lower():
                raise SqlError(f"Query stopped after {TIMEOUT_S:.0f} s.")
            raise SqlError(str(e).strip())
        finally:
            timer.cancel()
            cur.close()
        elapsed = (time.perf_counter() - t0) * 1000
        truncated = len(rows) > limit
        rows = rows[:limit]
        return {"columns": cols, "rows": [[json_value(v) for v in r] for r in rows], "row_count": len(rows),
                "truncated": truncated, "elapsed_ms": round(elapsed, 1), "target": "duckdb"}

    def schema(self) -> list[dict]:
        con = self.connect()
        try:
            self.refresh_live()
        except Exception as e:
            self.error = f"live mirror: {e}"
        cur = con.cursor()
        try:
            cols = cur.execute(
                "SELECT table_schema, table_name, column_name, data_type FROM information_schema.columns "
                "WHERE table_schema IN ('main', 'live') ORDER BY table_schema, table_name, ordinal_position"
            ).fetchall()
            kinds = dict(((s, n), k) for s, n, k in cur.execute(
                "SELECT table_schema, table_name, table_type FROM information_schema.tables "
                "WHERE table_schema IN ('main', 'live')").fetchall())
            out: dict[tuple, dict] = {}
            for s, n, c, typ in cols:
                kind = "view" if "VIEW" in (kinds.get((s, n)) or "") else "table"
                note = self.views.get(n, (None, None))[1] if s == "main" else "mirror of the live database"
                out.setdefault((s, n), {"schema": s, "name": n, "kind": kind, "rows": None, "note": note,
                                        "columns": []})["columns"].append({"name": c, "type": typ})
            for (s, n), t in out.items():
                if s == "live":
                    t["rows"] = cur.execute(f'SELECT COUNT(*) FROM live."{n}"').fetchone()[0]
                elif n in ("securities", "spikes", "daily_sp500", "daily_etf"):
                    t["rows"] = cur.execute(f"SELECT COUNT(*) FROM {n}").fetchone()[0]
        finally:
            cur.close()
        return list(out.values())


def _fetch_arrow(cur, n: int) -> list[tuple]:
    """Rows through Arrow (no pytz needed for TIMESTAMPTZ; the session time zone is UTC)."""
    reader = cur.to_arrow_reader(min(n, 2048)) if hasattr(cur, "to_arrow_reader") \
        else cur.fetch_record_batch(min(n, 2048))
    rows: list[tuple] = []
    for batch in reader:
        cols = [c.to_pylist() for c in batch.columns]
        rows.extend(zip(*cols))
        if len(rows) >= n:
            break
    return rows[:n]


def _duck_type(t) -> str:
    if isinstance(t, S.Integer):
        return "BIGINT"
    if isinstance(t, S.Float):
        return "DOUBLE"
    return "VARCHAR"


# ---------------------------------------------------------------- live database

def run_live(engine: Engine, sql: str, limit: int) -> dict:
    stmt = check_sql(sql, "mssql")
    dialect = engine.dialect.name
    t0 = time.perf_counter()
    with engine.connect() as c:
        raw = c.connection.dbapi_connection
        restore = None
        if dialect == "sqlite":
            deadline = time.monotonic() + TIMEOUT_S
            raw.set_progress_handler(lambda: 1 if time.monotonic() > deadline else 0, 10000)
            raw.execute("PRAGMA query_only=ON")
        elif dialect == "mssql":
            inner = getattr(raw, "_conn", None)
            if inner is not None and hasattr(inner, "query_timeout"):
                restore = inner.query_timeout
                inner.query_timeout = int(TIMEOUT_S)
        try:
            cur = raw.cursor()
            try:
                cur.execute(stmt)
                if cur.description is None:
                    cols, rows = [], []
                else:
                    cols = [{"name": d[0], "type": _type_name(d[1])} for d in cur.description]
                    rows = cur.fetchmany(limit + 1)
            finally:
                try:
                    cur.close()
                except Exception:
                    pass
        except Exception as e:
            msg = str(e).strip()
            if dialect == "sqlite" and "interrupt" in msg.lower():
                raise SqlError(f"Query stopped after {TIMEOUT_S:.0f} s.")
            if "timeout" in msg.lower() or "timed out" in msg.lower():
                raise SqlError(f"Query stopped after {TIMEOUT_S:.0f} s.")
            raise SqlError(_clean_driver_message(msg))
        finally:
            if dialect == "sqlite":
                raw.set_progress_handler(None, 0)
                raw.execute("PRAGMA query_only=OFF")
            elif restore is not None:
                raw._conn.query_timeout = restore
            try:
                raw.rollback()
            except Exception:
                pass
    elapsed = (time.perf_counter() - t0) * 1000
    truncated = len(rows) > limit
    rows = rows[:limit]
    return {"columns": cols, "rows": [[json_value(v) for v in r] for r in rows], "row_count": len(rows),
            "truncated": truncated, "elapsed_ms": round(elapsed, 1),
            "target": "mssql" if dialect != "sqlite" else "sqlite"}


def _type_name(code) -> str | None:
    if code is None:
        return None
    if isinstance(code, str):
        return code
    names = {1: "STRING", 2: "BINARY", 3: "NUMBER", 4: "DATETIME", 5: "DECIMAL"}   # pymssql type codes
    return names.get(code, str(code))


def _clean_driver_message(msg: str) -> str:
    # pymssql: (156, b"Incorrect syntax near ...DB-Lib error message ...")
    m = re.match(r"^\((\d+), b?['\"](.*)['\"]\)$", msg, re.S)
    if m:
        msg = m.group(2)
    msg = msg.split("DB-Lib error message")[0]
    return msg.replace("\\n", " ").strip().rstrip(".") + "."


def live_schema(engine: Engine) -> list[dict]:
    out = []
    with engine.connect() as c:
        for t in LIVE_TABLES:
            tab = S.metadata.tables[t]
            try:
                n = c.execute(select(func.count()).select_from(tab)).scalar()
            except Exception:
                n = None
            out.append({"schema": "dbo" if engine.dialect.name == "mssql" else "main", "name": t, "kind": "table",
                        "rows": n, "note": (tab.description or None) if hasattr(tab, "description") else None,
                        "columns": [{"name": col.name, "type": str(col.type.compile(engine.dialect))}
                                    for col in tab.columns]})
    for o in out:
        o["note"] = None
    return out
