"""Dashboard API (FastAPI): reads the live database and the Parquet data, serves the built app.

``create_app()`` takes its engines from the environment when none are given:
``TRADING_LAB_DB_URL_API`` (else ``TRADING_LAB_DB_URL``, else ``schema.default_url()``) for the API,
``TRADING_LAB_DB_URL_RO`` (else the API engine) for the SQL console. The API writes only
``control`` and ``saved_query``; writes need header ``X-Token`` = ``TRADING_LAB_API_TOKEN`` when set.
"""

from __future__ import annotations

import hashlib
import hmac
import json
import math
import os
import threading
import time
from datetime import date, datetime, timezone
from pathlib import Path

import pandas as pd
from fastapi import Depends, FastAPI, Header, HTTPException, Query, Request
from fastapi.exceptions import RequestValidationError
from fastapi.middleware.gzip import GZipMiddleware
from fastapi.responses import FileResponse, HTMLResponse, JSONResponse, Response
from pydantic import BaseModel
from sqlalchemy import and_, case, create_engine, func, or_, select
from sqlalchemy.engine import Engine
from starlette.exceptions import HTTPException as StarletteHTTPException

from . import explain as EX
from . import marketdata as md
from . import schema as S
from .examples import EXAMPLES
from .ledger import Ledger
from .sqlbench import MAX_ROWS, DuckBench, SqlError, json_value, live_schema, run_live

ISO = "%Y-%m-%dT%H:%M:%SZ"
JSON_COLS = {"symbols", "params", "inputs", "payload", "info"}
TIME_COL = {"decision": "ts", "order_": "created_at", "fill": "ts", "trade": "entry_ts", "alert": "ts",
            "control": "ts", "position": "updated_at", "reconciliation": "ts", "order_event": "ts",
            "cash_ledger": "ts", "saved_query": "updated_at"}
TRADING_TABLES = ["strategy", "book", "decision", "order_", "order_event", "fill", "cash_ledger", "position", "trade",
                  "equity_snapshot", "reconciliation", "alert", "heartbeat", "control", "saved_query"]
TOKEN_ENV = "TRADING_LAB_API_TOKEN"


# ---------------------------------------------------------------- helpers

def now_iso() -> str:
    return datetime.now(timezone.utc).strftime(ISO)


def _bad(msg: str, code: int = 400):
    raise HTTPException(status_code=code, detail=msg)


def _num(v):
    if v is None:
        return None
    try:
        f = float(v)
    except (TypeError, ValueError):
        return None
    return None if (math.isnan(f) or math.isinf(f)) else f


def _r(v, n=2):
    v = _num(v)
    return None if v is None else round(v, n)


def decode(row: dict) -> dict:
    out = {}
    for k, v in row.items():
        if k in JSON_COLS and isinstance(v, str):
            try:
                v = json.loads(v)
            except ValueError:
                pass
        out[k] = json_value(v)
    return out


def rows_of(conn, stmt) -> list[dict]:
    return [decode(dict(r._mapping)) for r in conn.execute(stmt)]


def to_unix(ts: str) -> int:
    return int(datetime.strptime(ts[:19], "%Y-%m-%dT%H:%M:%S").replace(tzinfo=timezone.utc).timestamp())


def _time_bounds(start: str | None, end: str | None, day: str | None) -> tuple[str | None, str | None, str | None]:
    """(lo inclusive, hi inclusive, hi exclusive) as stored ISO strings."""
    lo = hi = hix = None
    try:
        if day:
            d = date.fromisoformat(day)
            lo, hix = md.ny_day_bounds(d)
        if start:
            t = md.parse_time(start).strftime(ISO)
            lo = max(lo, t) if lo else t
        if end:
            hi = md.parse_time(end, end=True).strftime(ISO)
    except ValueError:
        _bad("Dates must be ISO times or YYYY-MM-DD.")
    return lo, hi, hix


def _apply_filters(stmt, table, *, book=None, symbol=None, day=None, start=None, end=None, time_col=None):
    if book and "book_id" in table.c:
        stmt = stmt.where(table.c.book_id == book)
    if symbol and "symbol" in table.c:
        stmt = stmt.where(table.c.symbol == symbol.upper())
    col = table.c[time_col or TIME_COL.get(table.name, "ts")] if (time_col or TIME_COL.get(table.name)) else None
    lo, hi, hix = _time_bounds(start, end, day)
    if col is not None:
        if lo:
            stmt = stmt.where(col >= lo)
        if hi:
            stmt = stmt.where(col <= hi)
        if hix:
            stmt = stmt.where(col < hix)
    return stmt


def _session(now: datetime | None = None) -> dict:
    now = now or datetime.now(timezone.utc)
    ny = now.astimezone(md.NY)
    mins = ny.hour * 60 + ny.minute
    return {"session_date": ny.date().isoformat(), "is_open": ny.weekday() < 5 and 570 <= mins < 960}


def _make_engine(url: str) -> Engine:
    if url.startswith("sqlite"):
        return S.engine(url)
    return create_engine(url, future=True, pool_pre_ping=True, pool_recycle=1800)


# ---------------------------------------------------------------- request bodies

class ControlIn(BaseModel):
    action: str
    book_id: str | None = None
    note: str | None = None


class SqlIn(BaseModel):
    sql: str
    target: str = "duckdb"
    limit: int | None = None


class SavedIn(BaseModel):
    name: str
    sql: str
    note: str | None = None


class SavedPatch(BaseModel):
    name: str | None = None
    sql: str | None = None
    note: str | None = None


# ---------------------------------------------------------------- app

def create_app(engine: Engine | None = None, ro_engine: Engine | None = None, data_dir=None, results_dir=None,
               web_dist=None) -> FastAPI:
    if engine is None:
        url = os.environ.get("TRADING_LAB_DB_URL_API") or os.environ.get(S.DB_URL_ENV) or S.default_url()
        engine = _make_engine(url)
    if ro_engine is None:
        ro_url = os.environ.get("TRADING_LAB_DB_URL_RO")
        ro_engine = _make_engine(ro_url) if ro_url else engine
    data_dir = Path(data_dir or os.environ.get("TRADING_LAB_DATA") or "data")
    results_dir = Path(results_dir or os.environ.get("TRADING_LAB_RESULTS") or "results")
    web_dist = Path(web_dist) if web_dist else Path(__file__).resolve().parents[3] / "web" / "dist"
    if engine.dialect.name == "sqlite":
        S.create_all(engine)

    app = FastAPI(title="trading-lab live", version=_version(), docs_url="/api/docs", openapi_url="/api/openapi.json",
                  redoc_url=None)
    app.state.engine, app.state.ro_engine = engine, ro_engine
    app.state.data_dir, app.state.results_dir = data_dir, results_dir
    bench = DuckBench(data_dir, ro_engine)
    app.state.bench = bench
    app.add_middleware(GZipMiddleware, minimum_size=100_000)
    T = S.metadata.tables

    def _warm():  # build the DuckDB views and the folder sizes before the first request needs them
        for f in (bench.connect, lambda: md.folder_stats(data_dir) if data_dir.exists() else None):
            try:
                f()
            except Exception:
                pass
    threading.Thread(target=_warm, daemon=True).start()

    # ------------------------------------------------------------ errors
    @app.exception_handler(StarletteHTTPException)
    async def _http_err(request: Request, exc: StarletteHTTPException):
        detail = exc.detail if isinstance(exc.detail, str) else str(exc.detail)
        if exc.status_code == 404 and detail == "Not Found":
            detail = f"No such endpoint: {request.url.path}."
        return JSONResponse({"detail": detail}, status_code=exc.status_code)

    @app.exception_handler(RequestValidationError)
    async def _val_err(request: Request, exc: RequestValidationError):
        errs = exc.errors()
        if errs:
            e = errs[0]
            where = ".".join(str(x) for x in e.get("loc", [])[1:]) or "request"
            msg = f"Bad {where}: {e.get('msg', 'invalid value')}."
        else:
            msg = "Bad request."
        return JSONResponse({"detail": msg}, status_code=422)

    @app.exception_handler(Exception)
    async def _any_err(request: Request, exc: Exception):
        msg = str(exc).strip().splitlines()[0] if str(exc).strip() else type(exc).__name__
        return JSONResponse({"detail": f"{type(exc).__name__}: {msg[:300]}"}, status_code=500)

    def require_token(x_token: str | None = Header(default=None)):
        want = os.environ.get(TOKEN_ENV)
        if want and not (x_token and hmac.compare_digest(x_token, want)):
            raise HTTPException(status_code=401, detail="Missing or wrong X-Token header.")

    # ------------------------------------------------------------ shared reads
    def books_all(c, status: str | None = None) -> list[dict]:
        stmt = select(T["book"]).order_by(T["book"].c.id)
        if status:
            stmt = stmt.where(T["book"].c.status == status)
        return rows_of(c, stmt)

    def summaries(c, books: list[dict]) -> list[dict]:
        if not books:
            return []
        ids = [b["id"] for b in books]
        today = md.ny_today()
        t0, t1 = md.ny_day_bounds(today)
        L, P, ES, O, F, TR = T["cash_ledger"], T["position"], T["equity_snapshot"], T["order_"], T["fill"], T["trade"]
        cash = dict(c.execute(select(L.c.book_id, func.sum(L.c.amount)).where(L.c.book_id.in_(ids))
                              .group_by(L.c.book_id)).all())
        pos = rows_of(c, select(P).where(P.c.book_id.in_(ids)).order_by(P.c.book_id, P.c.symbol))
        last = select(ES.c.book_id, func.max(ES.c.ts).label("ts")).where(ES.c.book_id.in_(ids)) \
            .group_by(ES.c.book_id).subquery()
        snap = {r.book_id: r for r in c.execute(
            select(ES.c.book_id, ES.c.ts, ES.c.equity).join(last, and_(ES.c.book_id == last.c.book_id,
                                                                       ES.c.ts == last.c.ts)))}
        prev_q = select(ES.c.book_id, func.max(ES.c.ts).label("ts")).where(ES.c.book_id.in_(ids), ES.c.ts < t0) \
            .group_by(ES.c.book_id).subquery()
        prev = {r.book_id: r.equity for r in c.execute(
            select(ES.c.book_id, ES.c.equity).join(prev_q, and_(ES.c.book_id == prev_q.c.book_id,
                                                                ES.c.ts == prev_q.c.ts)))}
        o_today = dict(c.execute(select(O.c.book_id, func.count()).where(O.c.book_id.in_(ids), O.c.created_at >= t0,
                                                                         O.c.created_at < t1).group_by(O.c.book_id)).all())
        f_today = dict(c.execute(select(F.c.book_id, func.count()).where(F.c.book_id.in_(ids), F.c.ts >= t0,
                                                                         F.c.ts < t1).group_by(F.c.book_id)).all())
        tr = {r.book_id: r for r in c.execute(
            select(TR.c.book_id, func.count().label("n"),
                   func.sum(case((TR.c.exit_ts.isnot(None), 1), else_=0)).label("closed"),
                   func.sum(case((and_(TR.c.exit_ts.isnot(None), TR.c.pnl > 0), 1), else_=0)).label("wins"))
            .where(TR.c.book_id.in_(ids)).group_by(TR.c.book_id))}
        # spark: the latest session date with snapshots (today while trading)
        spark: dict[str, list] = {i: [] for i in ids}
        if snap:
            latest = max(r.ts for r in snap.values())
            day = pd.Timestamp(latest).tz_convert(md.NY).date()
            a, b = md.ny_day_bounds(day)
            pts = c.execute(select(ES.c.book_id, ES.c.ts, ES.c.equity).where(ES.c.book_id.in_(ids), ES.c.ts >= a,
                                                                             ES.c.ts < b)
                            .order_by(ES.c.book_id, ES.c.ts)).all()
            for r in pts:
                spark[r.book_id].append([to_unix(r.ts), _r(r.equity)])
            for k, v in spark.items():
                if len(v) > 120:
                    step = len(v) / 120
                    v2 = [v[int(i * step)] for i in range(120)]
                    if v2[-1] != v[-1]:
                        v2[-1] = v[-1]
                    spark[k] = v2
        out = []
        for b in books:
            bid = b["id"]
            cap = _num(b["capital"]) or 0.0
            bpos = [p for p in pos if p["book_id"] == bid]
            for p in bpos:
                _mark(p)
            pv = sum(p["market_value"] or 0.0 for p in bpos)
            ch = _num(cash.get(bid))
            ch = cap if ch is None else ch
            eq = ch + pv
            base = _num(prev.get(bid))
            base = cap if base is None else base
            day_pnl = eq - base
            t = tr.get(bid)
            closed = int(t.closed or 0) if t else 0
            wins = int(t.wins or 0) if t else 0
            out.append({
                "id": bid, "strategy_id": b["strategy_id"], "title": b["title"], "symbols": b["symbols"],
                "mode": b["mode"], "status": b["status"], "capital": cap, "cash": _r(ch), "position_value": _r(pv),
                "equity": _r(eq), "equity_ts": snap[bid].ts if bid in snap else None,
                "day_pnl": _r(day_pnl), "day_pnl_pct": _r(day_pnl / base * 100, 4) if base else None,
                "total_pnl": _r(eq - cap), "total_pnl_pct": _r((eq - cap) / cap * 100, 4) if cap else None,
                "realized_pnl": _r(sum(_num(p["realized_pnl"]) or 0.0 for p in bpos)),
                "orders_today": int(o_today.get(bid, 0)), "fills_today": int(f_today.get(bid, 0)),
                "trades_total": int(t.n) if t else 0, "win_rate": _r(wins / closed, 4) if closed else None,
                "positions": bpos, "spark": spark.get(bid, []),
            })
        return out

    def _mark(p: dict) -> dict:
        price, _ = md.last_bar(data_dir, p["symbol"]) if p.get("symbol") else (None, None)
        if price is None:
            price = _num(p.get("avg_price"))
        qty = _num(p.get("qty")) or 0.0
        p["last_price"] = price
        p["market_value"] = _r(qty * price) if price is not None else 0.0
        avg = _num(p.get("avg_price"))
        p["unrealized_pnl"] = _r(qty * (price - avg)) if (price is not None and avg is not None and qty) else 0.0
        return p

    def paged(c, table, stmt_filters: dict, limit: int, offset: int, extra=None, order_col=None) -> dict:
        tc = order_col or TIME_COL.get(table.name, "ts")
        stmt = _apply_filters(select(table), table, **stmt_filters)
        cnt = _apply_filters(select(func.count()).select_from(table), table, **stmt_filters)
        if extra is not None:
            stmt, cnt = stmt.where(extra), cnt.where(extra)
        pk = [col for col in table.primary_key.columns]
        stmt = stmt.order_by(table.c[tc].desc(), *[col.desc() for col in pk]).limit(limit).offset(offset)
        return {"rows": rows_of(c, stmt), "total": int(c.execute(cnt).scalar() or 0)}

    LIM = Query(200, ge=1, le=2000)
    OFF = Query(0, ge=0)

    # ------------------------------------------------------------ health
    @app.get("/api/health")
    def health():
        db = {"dialect": engine.dialect.name, "ok": False, "name": engine.url.database}
        if engine.dialect.name == "sqlite" and db["name"]:
            db["name"] = Path(db["name"]).name
        try:
            with engine.connect() as c:
                c.execute(select(func.count()).select_from(T["book"])).scalar()
            db["ok"] = True
        except Exception as e:
            db["error"] = str(e).splitlines()[0][:200]
        return {"now": now_iso(), "db": db, "token_required": bool(os.environ.get(TOKEN_ENV)),
                "version": _version()}

    @app.get("/api/version")
    def version():
        parts = []
        for name in TRADING_TABLES:
            t = T[name]
            cols = [func.count()]
            for cn in ("id", "ts", "updated_at", "done_at", "exit_ts"):
                if cn in t.c and not (cn == "id" and not isinstance(t.c.id.type, S.Integer)):
                    cols.append(func.max(t.c[cn]))
            if name == "book":
                cols.append(func.sum(case((t.c.status == "active", 1), else_=0)))
            if name == "alert":
                cols.append(func.sum(t.c.acked))
            if name == "order_":
                cols.append(func.sum(t.c.filled_qty))
            if name == "position":
                cols.append(func.sum(t.c.qty))
            parts.append(select(*cols).select_from(t))
        with engine.connect() as c:
            vals = [tuple(c.execute(q).one()) for q in parts]
        stamp = hashlib.sha1(repr(vals).encode()).hexdigest()[:12]
        return {"now": now_iso(), "stamp": stamp}

    # ------------------------------------------------------------ overview & books
    @app.get("/api/overview")
    def overview():
        ES, A, H = T["equity_snapshot"], T["alert"], T["heartbeat"]
        with engine.connect() as c:
            books = summaries(c, books_all(c))
            acct = c.execute(select(ES).where(ES.c.book_id == S.ACCOUNT).order_by(ES.c.ts.desc()).limit(1)).first()
            alerts = rows_of(c, select(A).order_by(A.c.ts.desc(), A.c.id.desc()).limit(20))
            hbs = rows_of(c, select(H).order_by(H.c.name))
            t0, t1 = md.ny_day_bounds(md.ny_today())
            trades_today = c.execute(select(func.count()).select_from(T["trade"])
                                     .where(T["trade"].c.entry_ts >= t0, T["trade"].c.entry_ts < t1)).scalar()
        cap = sum(b["capital"] or 0 for b in books)
        eq = sum(b["equity"] or 0 for b in books)
        dp = sum(b["day_pnl"] or 0 for b in books)
        base = eq - dp
        totals = {"capital": _r(cap), "equity": _r(eq), "day_pnl": _r(dp),
                  "day_pnl_pct": _r(dp / base * 100, 4) if base else None,
                  "total_pnl": _r(eq - cap), "total_pnl_pct": _r((eq - cap) / cap * 100, 4) if cap else None,
                  "open_positions": sum(1 for b in books for p in b["positions"] if (p["qty"] or 0) != 0),
                  "orders_today": sum(b["orders_today"] for b in books),
                  "fills_today": sum(b["fills_today"] for b in books), "trades_today": int(trades_today or 0)}
        account = None
        if acct is not None:
            account = {"ts": acct.ts, "equity": _r(acct.equity), "cash": _r(acct.cash),
                       "position_value": _r(acct.position_value)}
        return {"now": now_iso(), "account": account, "totals": totals, "books": books, "alerts": alerts,
                "heartbeats": [_hb(h) for h in hbs], "market": _session()}

    @app.get("/api/books")
    def books_list(status: str | None = None):
        with engine.connect() as c:
            return summaries(c, books_all(c, status))

    @app.get("/api/books/{book_id}")
    def book_detail(book_id: str):
        B, F, TR, ES = T["book"], T["fill"], T["trade"], T["equity_snapshot"]
        with engine.connect() as c:
            rows = rows_of(c, select(B).where(B.c.id == book_id))
            if not rows:
                _bad(f"No book {book_id}.", 404)
            b = rows[0]
            summ = summaries(c, [b])[0]
            strat = rows_of(c, select(T["strategy"]).where(T["strategy"].c.id == b["strategy_id"]))
            trades = pd.DataFrame(rows_of(c, select(TR.c.pnl, TR.c.return_bps, TR.c.exit_ts)
                                          .where(TR.c.book_id == book_id)))
            fstats = c.execute(select(func.avg(F.c.slippage_bps), func.sum(F.c.fee))
                               .where(F.c.book_id == book_id)).one()
            eqs = [r[0] for r in c.execute(select(ES.c.equity).where(ES.c.book_id == book_id).order_by(ES.c.ts))]
        stats = {"trades": 0, "open_trades": 0, "wins": 0, "losses": 0, "win_rate": None, "avg_pnl": None,
                 "avg_return_bps": None, "best_pnl": None, "worst_pnl": None, "profit_factor": None,
                 "avg_slippage_bps": _r(fstats[0], 3), "fees": _r(fstats[1] or 0.0),
                 "max_drawdown_pct": None}
        if len(trades):
            closed = trades[trades["exit_ts"].notna()]
            pnl = pd.to_numeric(closed["pnl"], errors="coerce").dropna()
            wins, losses = pnl[pnl > 0], pnl[pnl < 0]
            stats.update(trades=int(len(trades)), open_trades=int(trades["exit_ts"].isna().sum()),
                         wins=int(len(wins)), losses=int(len(losses)),
                         win_rate=_r(len(wins) / len(pnl), 4) if len(pnl) else None,
                         avg_pnl=_r(pnl.mean()) if len(pnl) else None,
                         avg_return_bps=_r(pd.to_numeric(closed["return_bps"], errors="coerce").mean()) if len(pnl)
                         else None,
                         best_pnl=_r(pnl.max()) if len(pnl) else None, worst_pnl=_r(pnl.min()) if len(pnl) else None,
                         profit_factor=_r(wins.sum() / -losses.sum(), 3) if len(losses) and losses.sum() else None)
        if eqs:
            s = pd.Series(eqs, dtype="float64")
            dd = (s / s.cummax() - 1).min()
            stats["max_drawdown_pct"] = _r(dd * 100, 4)
        summ.update({k: b.get(k) for k in ("params", "max_leverage", "max_daily_loss_pct", "max_orders_per_day",
                                           "created_at", "note")})
        summ["strategy"] = strat[0] if strat else None
        summ["stats"] = stats
        return summ

    @app.get("/api/books/{book_id}/explain")
    def book_explain(book_id: str, day: str | None = None, symbol: str | None = None):
        if day:
            try:
                date.fromisoformat(day)
            except ValueError:
                _bad("day must be YYYY-MM-DD.")
        out = EX.explain(engine, data_dir, book_id, day, symbol)
        if out is None:
            _bad(f"No book {book_id}.", 404)
        return out

    @app.get("/api/books/{book_id}/equity")
    def book_equity(book_id: str, start: str | None = None, end: str | None = None,
                    every: str = Query("minute", pattern="^(minute|day)$")):
        ES = T["equity_snapshot"]
        with engine.connect() as c:
            if book_id != S.ACCOUNT and c.execute(select(T["book"].c.id).where(T["book"].c.id == book_id)).first() \
                    is None:
                _bad(f"No book {book_id}.", 404)
            stmt = _apply_filters(select(ES.c.ts, ES.c.equity, ES.c.cash, ES.c.position_value)
                                  .where(ES.c.book_id == book_id), ES, start=start, end=end, time_col="ts")
            rows = c.execute(stmt.order_by(ES.c.ts)).all()
        pts, seen = [], {}
        for r in rows:
            p = {"t": to_unix(r.ts), "ts": r.ts, "equity": _r(r.equity), "cash": _r(r.cash),
                 "position_value": _r(r.position_value)}
            if every == "day":
                seen[pd.Timestamp(r.ts).tz_convert(md.NY).date()] = p
            elif pts and pts[-1]["t"] == p["t"]:
                pts[-1] = p
            else:
                pts.append(p)
        if every == "day":
            pts = [seen[k] for k in sorted(seen)]
        return {"points": pts}

    # ------------------------------------------------------------ lists
    @app.get("/api/orders")
    def orders(book: str | None = None, symbol: str | None = None, day: str | None = None, start: str | None = None,
               end: str | None = None, status: str | None = None, limit: int = LIM, offset: int = OFF):
        O = T["order_"]
        with engine.connect() as c:
            return paged(c, O, dict(book=book, symbol=symbol, day=day, start=start, end=end), limit, offset,
                         extra=(O.c.status == status) if status else None)

    @app.get("/api/orders/{order_id}")
    def order_detail(order_id: str):
        O, E, F, D = T["order_"], T["order_event"], T["fill"], T["decision"]
        with engine.connect() as c:
            o = rows_of(c, select(O).where(O.c.id == order_id))
            if not o:
                _bad(f"No order {order_id}.", 404)
            ev = rows_of(c, select(E).where(E.c.order_id == order_id).order_by(E.c.ts, E.c.id))
            fl = rows_of(c, select(F).where(F.c.order_id == order_id).order_by(F.c.ts, F.c.id))
            d = rows_of(c, select(D).where(D.c.id == o[0]["decision_id"])) if o[0]["decision_id"] is not None else []
        return {"order": o[0], "events": ev, "fills": fl, "decision": d[0] if d else None}

    @app.get("/api/fills")
    def fills(book: str | None = None, symbol: str | None = None, day: str | None = None, start: str | None = None,
              end: str | None = None, limit: int = LIM, offset: int = OFF):
        with engine.connect() as c:
            return paged(c, T["fill"], dict(book=book, symbol=symbol, day=day, start=start, end=end), limit, offset)

    @app.get("/api/trades")
    def trades(book: str | None = None, symbol: str | None = None, day: str | None = None, start: str | None = None,
               end: str | None = None, open: int | None = None, limit: int = LIM, offset: int = OFF):
        TR = T["trade"]
        extra = None
        if open is not None:
            extra = TR.c.exit_ts.is_(None) if open else TR.c.exit_ts.isnot(None)
        with engine.connect() as c:
            return paged(c, TR, dict(book=book, symbol=symbol, day=day, start=start, end=end), limit, offset, extra)

    @app.get("/api/decisions")
    def decisions(book: str | None = None, symbol: str | None = None, day: str | None = None,
                  start: str | None = None, end: str | None = None, limit: int = LIM, offset: int = OFF):
        with engine.connect() as c:
            return paged(c, T["decision"], dict(book=book, symbol=symbol, day=day, start=start, end=end), limit,
                         offset)

    @app.get("/api/alerts")
    def alerts(book: str | None = None, level: str | None = None, day: str | None = None, start: str | None = None,
               end: str | None = None, limit: int = LIM, offset: int = OFF):
        A = T["alert"]
        with engine.connect() as c:
            return paged(c, A, dict(book=book, day=day, start=start, end=end), limit, offset,
                         extra=(A.c.level == level) if level else None)

    @app.get("/api/positions")
    def positions(book: str | None = None, symbol: str | None = None, open: int | None = None,
                  limit: int = LIM, offset: int = OFF):
        P = T["position"]
        extra = None
        if open is not None:
            extra = P.c.qty != 0 if open else P.c.qty == 0
        with engine.connect() as c:
            res = paged(c, P, dict(book=book, symbol=symbol), limit, offset, extra)
        for p in res["rows"]:
            _mark(p)
        return res

    @app.get("/api/controls")
    def controls(book: str | None = None, limit: int = LIM, offset: int = OFF):
        with engine.connect() as c:
            return paged(c, T["control"], dict(book=book), limit, offset)

    @app.post("/api/control", dependencies=[Depends(require_token)])
    def control(body: ControlIn):
        C, B = T["control"], T["book"]
        if body.action not in ("pause", "resume", "flatten", "kill"):
            _bad("action must be pause, resume, flatten or kill.")
        book_id = body.book_id or None
        if body.action == "kill" and book_id:
            _bad("kill stops every book: book_id must be null.")
        with engine.connect() as c:
            if book_id and c.execute(select(B.c.id).where(B.c.id == book_id)).first() is None:
                _bad(f"No book {book_id}.", 404)
        new_id = Ledger(engine).add_control(body.action, book_id, note=body.note)
        with engine.connect() as c:
            return rows_of(c, select(C).where(C.c.id == new_id))[0]

    # ------------------------------------------------------------ market data
    @app.get("/api/bars")
    def bars(symbol: str, tf: str = Query("1Min", pattern="^(1Min|5Min|15Min|1H|1D)$"), start: str | None = None,
             end: str | None = None, limit: int = Query(5000, ge=1, le=50000), book: str | None = None,
             ext: int = 0):
        try:
            sym = md.clean_symbol(symbol)
            lo = md.parse_time(start) if start else None
            hi = md.parse_time(end, end=True) if end else None
        except ValueError as e:
            _bad(str(e) if "symbol" in str(e) else "Dates must be ISO times or YYYY-MM-DD.")
        df = md.bars(data_dir, sym, tf, lo, hi, bool(ext), limit)
        bar_list = [{"t": int(r.t), "o": _num(r.o), "h": _num(r.h), "l": _num(r.l), "c": _num(r.c),
                     "v": _num(r.v), "vw": _r(r.vw, 4)} for r in df.itertuples(index=False)]
        out = {"symbol": sym, "tf": tf, "bars": bar_list, "markers": {"fills": [], "trades": [], "decisions": []},
               "lines": {}, "spikes": [], "actions": []}
        if not bar_list:
            return out
        ts = [b["t"] for b in bar_list]
        step = md.TF_SECONDS[tf]
        a_iso = datetime.fromtimestamp(ts[0], timezone.utc).strftime(ISO)
        # no `end` asked: keep what happened after the last bar (the live bar of the running minute
        # is written late), drawn on the last bar
        b_iso = "9999" if hi is None else datetime.fromtimestamp(ts[-1] + step, timezone.utc).strftime(ISO)
        if book:
            out["markers"], out["lines"] = _markers(sym, book, ts, a_iso, b_iso)
        d0 = datetime.fromtimestamp(ts[0], timezone.utc).astimezone(md.NY).date()
        d1 = datetime.fromtimestamp(ts[-1], timezone.utc).astimezone(md.NY).date()

        def day_t(d: date):
            if tf == "1D":
                t = md.align_up(ts, md.date_unix(d))
            else:
                t = md.align_up(ts, md.date_unix(d, 0, 0))
            if t is None or datetime.fromtimestamp(t, timezone.utc).astimezone(md.NY).date() != d:
                return None
            return t

        sp = md.spikes(data_dir)
        if len(sp):
            s = sp[(sp["symbol"] == sym)]
            s = s[(pd.to_datetime(s["date"]).dt.date >= d0) & (pd.to_datetime(s["date"]).dt.date <= d1)]
            for r in s.itertuples(index=False):
                d = pd.Timestamp(r.date).date()
                t = day_t(d)
                if t is not None:
                    out["spikes"].append({"t": t, "date": d.isoformat(), "ret_1d": _r(r.ret_1d, 6),
                                          "rel_volume": _r(r.rel_volume, 3)})
        for a in md.actions(data_dir, sym, pd.Timestamp(d0).tz_localize("UTC"), pd.Timestamp(d1).tz_localize("UTC")
                            + pd.Timedelta(days=1)):
            d = date.fromisoformat(a["date"])
            if d0 <= d <= d1:
                t = day_t(d)
                if t is not None:
                    out["actions"].append({"t": t, **a})
        return out

    def _markers(sym, book, ts, a_iso, b_iso):
        F, TR, D = T["fill"], T["trade"], T["decision"]
        markers = {"fills": [], "trades": [], "decisions": []}
        lines: dict[str, dict[int, float]] = {}
        with engine.connect() as c:
            qf = select(F).where(F.c.symbol == sym, F.c.ts >= a_iso, F.c.ts < b_iso)
            qt = select(TR).where(TR.c.symbol == sym, or_(and_(TR.c.entry_ts >= a_iso, TR.c.entry_ts < b_iso),
                                                         and_(TR.c.exit_ts >= a_iso, TR.c.exit_ts < b_iso)))
            qd = select(D).where(D.c.symbol == sym, D.c.ts >= a_iso, D.c.ts < b_iso)
            if book != "*":
                qf, qt, qd = qf.where(F.c.book_id == book), qt.where(TR.c.book_id == book), qd.where(D.c.book_id == book)
            fl = rows_of(c, qf.order_by(F.c.ts, F.c.id))
            tr = rows_of(c, qt.order_by(TR.c.entry_ts, TR.c.id))
            de = rows_of(c, qd.order_by(D.c.ts, D.c.id))
        for f in fl:
            t = md.align_down(ts, to_unix(f["ts"]))
            if t is not None:
                markers["fills"].append({"t": t, "ts": f["ts"], "side": f["side"], "qty": f["qty"],
                                         "price": f["price"], "order_id": f["order_id"], "book_id": f["book_id"],
                                         "slippage_bps": f["slippage_bps"]})
        for x in tr:
            et = md.align_down(ts, to_unix(x["entry_ts"]))
            xt = md.align_down(ts, to_unix(x["exit_ts"])) if x.get("exit_ts") else None
            markers["trades"].append({"id": x["id"], "side": x["side"], "qty": x["qty"], "entry_t": et,
                                      "entry_price": x["entry_price"], "exit_t": xt, "exit_price": x["exit_price"],
                                      "pnl": x["pnl"], "return_bps": x["return_bps"], "book_id": x["book_id"]})
        for d in de:
            t = md.align_down(ts, to_unix(d["ts"]))
            if t is None:
                continue
            markers["decisions"].append({"t": t, "ts": d["ts"], "target_exposure": d["target_exposure"],
                                         "target_qty": d["target_qty"], "price": d["price"], "reason": d["reason"],
                                         "book_id": d["book_id"]})
            inp = d.get("inputs")
            if isinstance(inp, dict):
                for k, v in inp.items():
                    if isinstance(v, (int, float)) and not isinstance(v, bool) and _num(v) is not None:
                        lines.setdefault(str(k), {})[t] = float(v)
        # every rule evaluation of the day (written by the trader, also when the target does not change):
        # data/live/inputs/<book>/<YYYY-MM-DD>.jsonl. Denser than the decisions, so it wins on the same bar.
        root = Path(data_dir) / "live" / "inputs"
        if root.is_dir():
            d0 = datetime.fromtimestamp(ts[0], timezone.utc).astimezone(md.NY).date()
            d1 = datetime.fromtimestamp(ts[-1], timezone.utc).astimezone(md.NY).date()
            folders = sorted(root.iterdir()) if book == "*" else [root / book]
            for folder in folders:
                if not folder.is_dir() or folder.parent != root:
                    continue
                for f in sorted(folder.glob("*.jsonl")):
                    if not (d0.isoformat() <= f.stem <= d1.isoformat()):
                        continue
                    try:
                        text = f.read_text()
                    except OSError:
                        continue
                    for line in text.splitlines():
                        try:
                            row = json.loads(line)
                            if row.get("symbol") != sym:
                                continue
                            t = md.align_down(ts, to_unix(row.get("bar_ts") or row["ts"]))
                        except (ValueError, KeyError, TypeError):
                            continue      # a half-written last line, or a foreign file
                        if t is None:
                            continue
                        for k, v in row.items():
                            if k != "exposure" and isinstance(v, (int, float)) and not isinstance(v, bool) \
                                    and _num(v) is not None:
                                lines.setdefault(str(k), {})[t] = float(v)
        return markers, {k: [{"t": t, "v": v} for t, v in sorted(d.items())] for k, d in lines.items()}

    @app.get("/api/symbols")
    def symbols(q: str = "", limit: int = Query(20, ge=1, le=200)):
        with engine.connect() as c:
            bs = set()
            for b in books_all(c):
                if isinstance(b["symbols"], list):
                    bs.update(str(s).upper() for s in b["symbols"])
        return md.search_symbols(data_dir, q, limit, bs)

    @app.get("/api/spikes")
    def spikes(symbol: str | None = None, start: str | None = None, end: str | None = None,
               min_ret: float | None = None, sort: str = Query("date", pattern="^(date|ret_1d|dollar_volume)$"),
               limit: int = LIM, offset: int = OFF):
        sp = md.spikes(data_dir)
        if not len(sp):
            return {"rows": [], "total": 0}
        s = sp
        if symbol:
            s = s[s["symbol"] == symbol.upper()]
        dates = pd.to_datetime(s["date"])
        try:
            if start:
                s = s[dates >= pd.Timestamp(start[:10])]
                dates = pd.to_datetime(s["date"])
            if end:
                s = s[dates <= pd.Timestamp(end[:10])]
        except ValueError:
            _bad("Dates must be YYYY-MM-DD.")
        if min_ret is not None:
            s = s[s["ret_1d"] >= min_ret]
        s = s.sort_values(sort, ascending=False, kind="stable")
        total = len(s)
        page = s.iloc[offset:offset + limit]
        return {"rows": [{k: json_value(v) for k, v in r.items()} for r in page.to_dict("records")], "total": total}

    # ------------------------------------------------------------ research
    @app.get("/api/research")
    def research():
        root = results_dir
        comp = root / "COMPARISON.md"
        reports, images = [], []
        if root.is_dir():
            for dirpath, dirnames, files in os.walk(root):
                dirnames[:] = sorted(d for d in dirnames if not d.startswith("."))
                for f in sorted(files):
                    p = Path(dirpath) / f
                    rel = p.relative_to(root).as_posix()
                    d = Path(rel).parent.as_posix()
                    d = "" if d == "." else d
                    if f.endswith(".md"):
                        reports.append({"path": rel, "dir": d, "title": _md_title(p) or f[:-3], "kind": _kind(f)})
                    elif f.endswith(".png"):
                        images.append({"path": rel, "dir": d})
        return {"comparison": comp.read_text(errors="replace") if comp.is_file() else None, "reports": reports,
                "images": images}

    @app.get("/api/research/file")
    def research_file(path: str):
        root = results_dir.resolve()
        try:
            p = (root / path).resolve()
        except (OSError, ValueError):
            _bad("Bad path.")
        if not p.is_relative_to(root) or p == root:
            _bad("Path must stay under the results folder.", 403)
        if not p.is_file():
            _bad(f"No file {path}.", 404)
        types = {".md": "text/markdown; charset=utf-8", ".png": "image/png", ".txt": "text/plain; charset=utf-8",
                 ".csv": "text/csv; charset=utf-8", ".svg": "image/svg+xml", ".json": "application/json"}
        if p.suffix.lower() not in types:
            _bad("Only .md, .png, .txt, .csv, .svg and .json files are served.", 415)
        return FileResponse(p, media_type=types[p.suffix.lower()])

    # ------------------------------------------------------------ execution
    @app.get("/api/execution")
    def execution(book: str | None = None, start: str | None = None, end: str | None = None,
                  day: str | None = None):
        F = T["fill"]
        with engine.connect() as c:
            stmt = _apply_filters(select(F), F, book=book, start=start, end=end, day=day)
            rows = rows_of(c, stmt.order_by(F.c.ts.desc(), F.c.id.desc()))
        empty = {"summary": {"fills": 0, "avg_slippage_bps": None, "median_slippage_bps": None, "total_cost": 0.0},
                 "by_book": [], "by_hour": [], "by_side": [], "fills": []}
        if not rows:
            return empty
        df = pd.DataFrame(rows)
        df["slippage_bps"] = pd.to_numeric(df["slippage_bps"], errors="coerce")
        df["cost"] = df["slippage_bps"] / 1e4 * df["qty"].astype(float) * pd.to_numeric(df["ref_price"],
                                                                                          errors="coerce")
        df["hour_ny"] = pd.to_datetime(df["ts"], utc=True).dt.tz_convert(md.NY).dt.hour

        def grp(key, name):
            out = []
            for k, g in df.groupby(key, sort=True):
                out.append({name: json_value(k), "fills": int(len(g)), "avg_slippage_bps": _r(g["slippage_bps"].mean(), 3),
                            "cost": _r(g["cost"].sum())})
            return out

        return {"summary": {"fills": int(len(df)), "avg_slippage_bps": _r(df["slippage_bps"].mean(), 3),
                            "median_slippage_bps": _r(df["slippage_bps"].median(), 3),
                            "total_cost": _r(df["cost"].sum()) or 0.0},
                "by_book": grp("book_id", "book_id"),
                "by_hour": grp("hour_ny", "hour_ny"),
                "by_side": grp("side", "side"),
                "fills": rows[:2000]}

    # ------------------------------------------------------------ data health
    @app.get("/api/data-health")
    def data_health():
        sets = [("1-minute bars (raw)", "bars/1Min/raw"), ("daily bars (raw)", "bars/1Day/raw"),
                ("live bars", "live/bars"), ("daily panels", "derived/daily"),
                ("intraday 5-minute panel", "derived/intraday"), ("fundamentals", "derived/fundamentals"),
                ("reference", "reference"), ("spike events", "events"), ("corporate actions", "corporate_actions")]
        datasets = []
        for name, rel in sets:
            p = data_dir / rel
            st = md.folder_stats(p) if p.exists() else None
            datasets.append({"name": name, "path": rel, "files": st["files"] if st else 0,
                             "size_mb": st["size_mb"] if st else 0.0, "newest": st["newest"] if st else None})
        with engine.connect() as c:
            syms = {"SPY", "QQQ", "IWM"}
            for b in books_all(c):
                if isinstance(b["symbols"], list):
                    syms.update(str(s).upper() for s in b["symbols"])
            hbs = rows_of(c, select(T["heartbeat"]).order_by(T["heartbeat"].c.name))
            tables = [{"name": n, "rows": int(c.execute(select(func.count()).select_from(T[n])).scalar() or 0)}
                      for n in TRADING_TABLES]
            R = T["reconciliation"]
            recon = rows_of(c, select(R).order_by(R.c.ts.desc(), R.c.id.desc()).limit(20))
        now = datetime.now(timezone.utc)
        last = []
        for s in sorted(syms):
            try:
                md.clean_symbol(s)
            except ValueError:
                continue
            _, t1 = md.last_bar(data_dir, s)
            t2 = md.last_daily(data_dir, s)
            for tf, t in (("1Min", t1), ("1Day", t2)):
                age = round((now - datetime.strptime(t, ISO).replace(tzinfo=timezone.utc)).total_seconds() / 60, 1) \
                    if t else None
                last.append({"symbol": s, "tf": tf, "last_ts": t, "age_min": age})
        total = md.folder_stats(data_dir) if data_dir.exists() else None
        return {"now": now_iso(), "datasets": datasets, "last_bars": last, "heartbeats": [_hb(h) for h in hbs],
                "tables": tables, "reconciliation": recon,
                "disk": {"data_gb": round(total["size_mb"] / 1024, 2) if total else None}}

    # ------------------------------------------------------------ SQL workbench
    def _target(t: str | None) -> str:
        t = (t or "duckdb").lower()
        if t in ("sqlite", "mssql", "live"):
            return "mssql"
        if t != "duckdb":
            _bad("target must be duckdb or mssql.")
        return t

    @app.get("/api/sql/targets")
    def sql_targets():
        live_ok = True
        try:
            with ro_engine.connect() as c:
                c.execute(select(func.count()).select_from(T["book"])).scalar()
        except Exception:
            live_ok = False
        sqlite = ro_engine.dialect.name == "sqlite"
        return [{"id": "duckdb", "label": "DuckDB: Parquet data + live tables (schema live)", "dialect": "duckdb",
                 "available": True},
                {"id": "mssql", "label": "Live database (SQLite, read-only)" if sqlite
                 else "Live database (SQL Server, read-only)", "dialect": "sqlite" if sqlite else "tsql",
                 "available": live_ok}]

    @app.post("/api/sql")
    def sql_run(body: SqlIn):
        target = _target(body.target)
        limit = max(1, min(body.limit or MAX_ROWS, MAX_ROWS))
        try:
            if target == "duckdb":
                return bench.run(body.sql, limit)
            return run_live(ro_engine, body.sql, limit)
        except SqlError as e:
            _bad(str(e))

    @app.get("/api/sql/schema")
    def sql_schema(target: str = "duckdb"):
        target = _target(target)
        if target == "duckdb":
            return {"target": "duckdb", "tables": bench.schema()}
        return {"target": "mssql" if ro_engine.dialect.name != "sqlite" else "sqlite",
                "tables": live_schema(ro_engine)}

    @app.get("/api/sql/examples")
    def sql_examples():
        return EXAMPLES

    @app.get("/api/sql/saved")
    def saved_list():
        Q = T["saved_query"]
        with engine.connect() as c:
            return rows_of(c, select(Q).order_by(Q.c.updated_at.desc(), Q.c.id.desc()))

    @app.post("/api/sql/saved", dependencies=[Depends(require_token)])
    def saved_create(body: SavedIn):
        Q = T["saved_query"]
        if not body.name.strip() or not body.sql.strip():
            _bad("name and sql are required.")
        ts = now_iso()
        with engine.begin() as c:
            res = c.execute(Q.insert().values(name=body.name.strip()[:200], sql=body.sql, note=body.note,
                                              created_at=ts, updated_at=ts))
            return rows_of(c, select(Q).where(Q.c.id == res.inserted_primary_key[0]))[0]

    @app.put("/api/sql/saved/{qid}", dependencies=[Depends(require_token)])
    def saved_update(qid: int, body: SavedPatch):
        Q = T["saved_query"]
        vals = {k: v for k, v in body.model_dump().items() if v is not None}
        if "name" in vals:
            vals["name"] = vals["name"].strip()[:200]
            if not vals["name"]:
                _bad("name must not be empty.")
        vals["updated_at"] = now_iso()
        with engine.begin() as c:
            if c.execute(select(Q.c.id).where(Q.c.id == qid)).first() is None:
                _bad(f"No saved query {qid}.", 404)
            c.execute(Q.update().where(Q.c.id == qid).values(**vals))
            return rows_of(c, select(Q).where(Q.c.id == qid))[0]

    @app.delete("/api/sql/saved/{qid}", dependencies=[Depends(require_token)])
    def saved_delete(qid: int):
        Q = T["saved_query"]
        with engine.begin() as c:
            n = c.execute(Q.delete().where(Q.c.id == qid)).rowcount
        if not n:
            _bad(f"No saved query {qid}.", 404)
        return {"ok": True, "id": qid}

    # ------------------------------------------------------------ the app (SPA)
    @app.get("/api/{rest:path}", include_in_schema=False)
    def api_404(rest: str):
        _bad(f"No such endpoint: /api/{rest}.", 404)

    @app.get("/{path:path}", include_in_schema=False)
    def spa(path: str):
        dist = web_dist
        index = dist / "index.html"
        if not index.is_file():
            return HTMLResponse(_NOT_BUILT)
        if path:
            try:
                p = (dist / path).resolve()
                if p.is_relative_to(dist.resolve()) and p.is_file():
                    return FileResponse(p)
            except (OSError, ValueError):
                pass
            if "." in Path(path).name and not path.endswith(".html"):
                return Response("Not found", status_code=404, media_type="text/plain")
        return FileResponse(index, headers={"Cache-Control": "no-cache"})

    return app


def _hb(h: dict) -> dict:
    age = None
    try:
        age = round(time.time() - to_unix(h["ts"]), 1)
    except (TypeError, ValueError, KeyError):
        pass
    return {"name": h.get("name"), "ts": h.get("ts"), "age_s": age, "info": h.get("info")}


def _md_title(p: Path) -> str | None:
    try:
        with p.open(errors="replace") as f:
            for i, line in enumerate(f):
                if line.startswith("# "):
                    return line[2:].strip()
                if i > 20:
                    break
    except OSError:
        pass
    return None


def _kind(name: str) -> str:
    n = name.lower()
    if n == "summary.md":
        return "summary"
    if n.startswith("trials"):
        return "trials"
    if "report" in n:
        return "report"
    return "other"


def _version() -> str:
    try:
        from importlib.metadata import version
        return version("trading-lab")
    except Exception:
        return "dev"


_NOT_BUILT = """<!doctype html><html><head><meta charset="utf-8"><title>trading-lab</title>
<style>body{background:#111;color:#ddd;font:14px system-ui;margin:3em}code{color:#9cf}</style></head>
<body><h1>trading-lab live</h1><p>The app is not built. Run <code>npm ci &amp;&amp; npm run build</code> in
<code>web/</code>, then reload. The API is under <a href="api/health" style="color:#9cf">api/</a>
(<a href="api/docs" style="color:#9cf">docs</a>).</p></body></html>"""
