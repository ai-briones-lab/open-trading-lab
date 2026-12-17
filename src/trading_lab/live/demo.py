"""Demo data for the dashboard: three paper books traded over the last real session days.

``seed(engine, days=5, seed=1)`` empties every trading table (DELETE, in foreign-key order) and
fills them from a small simulation on the real 1-minute bars of QQQ, SPY and IWM found in
``$TRADING_LAB_DATA/bars/1Min/raw``. Arithmetic is consistent: cash = sum of the ledger,
equity = cash + qty x price, trade pnl = what the fills say, net of fees.

Run: ``TRADING_LAB_DB_URL_DEMO=... python -m trading_lab.live.demo [--days 5] [--force]``.
It refuses a database whose name has no ``demo`` in it (SQLite is always allowed).
"""

from __future__ import annotations

import argparse
import json
import math
import os
import random
from dataclasses import dataclass, field
from pathlib import Path

import numpy as np
import pandas as pd
from sqlalchemy import text
from sqlalchemy.engine import Engine

from . import marketdata as md
from . import schema as S

ISO = "%Y-%m-%dT%H:%M:%SZ"
DELETE_ORDER = ["saved_query", "control", "heartbeat", "alert", "reconciliation", "equity_snapshot", "trade",
                "position", "cash_ledger", "fill", "order_event", "order_", "decision", "book", "strategy"]

STRATEGIES = [
    {"id": "noise_area_momentum", "title": "Noise-area momentum",
     "description": "Intraday momentum: trade the break of a noise band around the open, sized to the book, "
                    "checked every 30 minutes, flat at the close.",
     "module": "trading_lab.strategies.noise_area_momentum", "research_ref": "intraday"},
    {"id": "vwap_trend", "title": "VWAP trend",
     "description": "Long above the session VWAP, short below it, checked every 15 minutes, flat at the close.",
     "module": "trading_lab.strategies.vwap_trend", "research_ref": "intraday"},
    {"id": "rsi_scalp", "title": "RSI scalp",
     "description": "Buy short oversold dips (1-minute RSI) below VWAP, exit on the rebound or after 45 minutes.",
     "module": "trading_lab.strategies.rsi_scalp", "research_ref": "intraday"},
]
BOOKS = [
    {"id": "namqqq", "strategy_id": "noise_area_momentum", "title": "Noise-area momentum on QQQ", "symbol": "QQQ",
     "capital": 40000.0, "params": {"band_mult": 1.0, "lookback_days": 14, "check_minutes": 30, "exposure": 1.0}},
    {"id": "vwapspy", "strategy_id": "vwap_trend", "title": "VWAP trend on SPY", "symbol": "SPY",
     "capital": 30000.0, "params": {"check_minutes": 15, "band_bps": 3, "exposure": 1.0}},
    {"id": "rsiiwm", "strategy_id": "rsi_scalp", "title": "RSI scalp on IWM", "symbol": "IWM",
     "capital": 30000.0, "params": {"rsi_len": 14, "entry_rsi": 30, "exit_rsi": 60, "max_hold_min": 45,
                                    "exposure": 0.8}},
]


def _iso(ts) -> str:
    return pd.Timestamp(ts).tz_convert("UTC").strftime(ISO)


def _db_name(engine: Engine) -> str:
    return (engine.url.database or "")


def clear(engine: Engine) -> None:
    with engine.begin() as c:
        for t in DELETE_ORDER:
            c.execute(S.metadata.tables[t].delete())


def _insert(conn, table, rows: list[dict]) -> None:
    """Multi-row INSERT in chunks (SQL Server: at most 2,100 parameters and 1,000 rows per statement)."""
    if not rows:
        return
    rows = [{k: (v.item() if isinstance(v, np.generic) else v) for k, v in r.items()} for r in rows]
    cols = list(rows[0].keys())
    per = max(1, min(1000, 2000 // len(cols)))
    mssql = conn.dialect.name == "mssql"
    ident = mssql and "id" in cols and "id" in table.c and isinstance(table.c.id.type, S.Integer)
    for i in range(0, len(rows), per):
        chunk = rows[i:i + per]
        if ident:
            conn.exec_driver_sql(f"SET IDENTITY_INSERT [{table.name}] ON")
        conn.execute(table.insert().values(chunk))
        if ident:
            conn.exec_driver_sql(f"SET IDENTITY_INSERT [{table.name}] OFF")


# ---------------------------------------------------------------- bars

def _sessions(data_dir: Path, symbol: str, n: int) -> pd.DataFrame:
    files = md._month_files(data_dir, symbol)[-3:]
    df = md._regular(md._read_1min(files, None, None))
    if df.empty:
        raise SystemExit(f"No 1-minute bars for {symbol} under {data_dir}.")
    df = df.copy()
    df["day"] = df["timestamp"].dt.tz_convert(md.NY).dt.date
    full = df.groupby("day").size()
    days = [d for d in full.index if full[d] >= 300][-n:]
    return df[df["day"].isin(days)].reset_index(drop=True)


def load_bars(data_dir: Path, days: int) -> dict[str, pd.DataFrame]:
    out = {b["symbol"]: _sessions(data_dir, b["symbol"], days + 14) for b in BOOKS}
    common = sorted(set.intersection(*(set(df["day"]) for df in out.values())))
    keep = common[-(days + 14):]
    return {s: df[df["day"].isin(keep)].reset_index(drop=True) for s, df in out.items()}


# ---------------------------------------------------------------- simulation

@dataclass
class Sim:
    book: dict
    rng: random.Random
    ids: dict
    cash: float = 0.0
    qty: float = 0.0
    avg: float = 0.0
    realized: float = 0.0
    fees: float = 0.0
    open_trade: dict | None = None
    decisions: list = field(default_factory=list)
    orders: list = field(default_factory=list)
    events: list = field(default_factory=list)
    fills: list = field(default_factory=list)
    ledger: list = field(default_factory=list)
    trades: list = field(default_factory=list)
    snaps: list = field(default_factory=list)
    order_n: dict = field(default_factory=dict)

    def next_id(self, table: str) -> int:
        self.ids[table] += 1
        return self.ids[table]

    def equity(self, price: float) -> float:
        return self.cash + self.qty * price

    def decide(self, bars: pd.DataFrame, i: int, target_qty: float, exposure: float, reason: str, inputs: dict,
               blocked: str | None = None) -> None:
        bar = bars.iloc[i]
        bar_ts = bar["timestamp"]
        ts = bar_ts + pd.Timedelta(seconds=60 + self.rng.randint(1, 4))
        price = float(bar["close"])
        did = self.next_id("decision")
        self.decisions.append({"id": did, "book_id": self.book["id"], "ts": _iso(ts), "bar_ts": _iso(bar_ts),
                               "symbol": self.book["symbol"], "target_exposure": round(exposure, 4),
                               "target_qty": float(target_qty), "price": price, "reason": reason,
                               "inputs": json.dumps({k: (round(v, 4) if isinstance(v, float) else v)
                                                     for k, v in inputs.items()})})
        if self.qty != 0 and np.sign(target_qty) == np.sign(self.qty):
            target_qty = self.qty                        # no rescaling inside a position
            self.decisions[-1]["target_qty"] = float(target_qty)
        if target_qty == self.qty:
            return
        legs = []
        if self.qty != 0 and np.sign(target_qty) != np.sign(self.qty):
            legs.append(-self.qty)                       # close first, then open the other side
            if target_qty != 0:
                legs.append(target_qty)
        else:
            legs.append(target_qty - self.qty)
        nxt = bars.iloc[i + 1] if i + 1 < len(bars) else bar
        for k, delta in enumerate(legs):
            self._order(did, ts + pd.Timedelta(seconds=1 + k), nxt, delta, price, blocked)

    def _order(self, did, ts, nxt, delta, ref, blocked):
        day = ts.tz_convert(md.NY).strftime("%Y%m%d")
        n = self.order_n.get(day, 0) + 1
        self.order_n[day] = n
        oid = f"{self.book['id']}-{day}-{n}"
        side = "buy" if delta > 0 else "sell"
        qty = abs(float(delta))
        spread = ref * 0.00004
        o = {"id": oid, "book_id": self.book["id"], "decision_id": did, "broker_order_id": None,
             "symbol": self.book["symbol"], "side": side, "qty": qty, "type": "market", "limit_price": None,
             "stop_price": None, "tif": "day", "status": "new", "created_at": _iso(ts), "submitted_at": None,
             "updated_at": _iso(ts), "filled_qty": 0.0, "filled_avg_price": None, "ref_price": ref,
             "ref_bid": round(ref - spread, 4), "ref_ask": round(ref + spread, 4), "reason": None}
        self.orders.append(o)
        if blocked:                                      # as the ledger records it: one `blocked` event
            o.update(status="blocked", reason=blocked)
            self.events.append({"order_id": oid, "ts": _iso(ts), "event": "blocked", "status": "blocked",
                                "payload": json.dumps({"reason": blocked})})
            return
        self.events.append({"order_id": oid, "ts": _iso(ts), "event": "created", "status": "new", "payload": None})
        sub = ts + pd.Timedelta(seconds=1)
        broker = f"{self.rng.getrandbits(64):016x}-demo"
        o.update(broker_order_id=broker, submitted_at=_iso(sub), status="accepted")
        self.events.append({"order_id": oid, "ts": _iso(sub), "event": "submitted", "status": "accepted",
                            "payload": json.dumps({"id": broker, "status": "accepted"})})
        fts = nxt["timestamp"] + pd.Timedelta(seconds=self.rng.randint(1, 6))
        fts = max(fts, sub + pd.Timedelta(seconds=1))
        slip_bps = self.rng.gauss(0.8, 1.2)
        sign = 1 if side == "buy" else -1
        price = round(float(nxt["open"]) * (1 + sign * slip_bps / 1e4), 2)
        slippage = round(sign * (price - ref) / ref * 1e4, 3)
        notional = qty * price
        fee = round(max(0.01, notional * 0.0000278), 2) if side == "sell" else 0.0
        fid = self.next_id("fill")
        self.fills.append({"id": fid, "order_id": oid, "book_id": self.book["id"],
                           "broker_exec_id": f"{broker}-x1", "ts": _iso(fts), "symbol": self.book["symbol"],
                           "side": side, "qty": qty, "price": price, "fee": fee, "ref_price": ref,
                           "slippage_bps": slippage})
        o.update(status="filled", filled_qty=qty, filled_avg_price=price, updated_at=_iso(fts))
        self.events.append({"order_id": oid, "ts": _iso(fts), "event": "fill", "status": "filled",
                            "payload": json.dumps({"qty": qty, "price": price, "exec_id": f"{broker}-x1"})})
        self.ledger.append({"id": self.next_id("cash_ledger"), "book_id": self.book["id"], "ts": _iso(fts),
                            "kind": "fill", "amount": round(-sign * notional, 2), "fill_id": fid,
                            "note": f"{side} {qty:g} {self.book['symbol']} @ {price:.2f}"})
        self.cash += round(-sign * notional, 2)
        if fee:
            self.ledger.append({"id": self.next_id("cash_ledger"), "book_id": self.book["id"], "ts": _iso(fts),
                                "kind": "fee", "amount": -fee, "fill_id": fid, "note": "regulatory fee"})
            self.cash -= fee
            self.fees += fee
        self._apply(sign * qty, price, fee, fts, did)

    def _apply(self, dq, price, fee, ts, did):
        self.realized -= fee                             # as the ledger: realized P&L is net of every fee
        if self.qty == 0:                                # opening from flat
            self.qty, self.avg = dq, price
            self.open_trade = {"id": self.next_id("trade"), "book_id": self.book["id"],
                               "symbol": self.book["symbol"], "side": "long" if dq > 0 else "short",
                               "qty": abs(dq), "entry_ts": _iso(ts), "entry_price": price, "exit_ts": None,
                               "exit_price": None, "pnl": round(-fee, 2), "return_bps": None,
                               "entry_decision_id": did, "exit_decision_id": None, "entry_qty": abs(dq),
                               "exit_qty": 0.0, "fees": fee}
            self.trades.append(self.open_trade)
            return
        # closing to flat (the simulation never scales in or out)
        gross = self.qty * (price - self.avg)
        t = self.open_trade
        t["fees"] = round(t["fees"] + fee, 2)
        pnl = round(gross - t["fees"], 2)
        t.update(exit_ts=_iso(ts), exit_price=price, exit_qty=abs(self.qty), pnl=pnl,
                 return_bps=round(pnl / (t["qty"] * t["entry_price"]) * 1e4, 2), exit_decision_id=did)
        self.realized += gross
        self.qty, self.avg, self.open_trade = 0.0, 0.0, None


def _rsi(close: pd.Series, n: int) -> pd.Series:
    d = close.diff()
    up = d.clip(lower=0).ewm(alpha=1 / n, adjust=False).mean()
    dn = (-d.clip(upper=0)).ewm(alpha=1 / n, adjust=False).mean()
    return 100 - 100 / (1 + up / dn.replace(0, np.nan))


def _run_nam(sim: Sim, df: pd.DataFrame, days: list, hold_last: bool) -> None:
    p = sim.book["params"]
    allday = sorted(df["day"].unique())
    # noise band: mean |close/open - 1| at each minute of the session over the previous days
    df = df.copy()
    df["minute"] = ((df["timestamp"].dt.tz_convert(md.NY).dt.hour * 60
                     + df["timestamp"].dt.tz_convert(md.NY).dt.minute) - 570)
    opens = df.groupby("day")["open"].first()
    closes = df.groupby("day")["close"].last()
    df["move"] = (df["close"] / df["day"].map(opens) - 1).abs()
    piv = df.pivot_table(index="day", columns="minute", values="move")
    for d in days:
        bars = df[df["day"] == d].reset_index(drop=True)
        k = allday.index(d)
        prev = allday[max(0, k - p["lookback_days"]):k]
        sig = piv.loc[prev].mean() if prev else pd.Series(0.004, index=piv.columns)
        o, pc = float(opens[d]), float(closes[allday[k - 1]]) if k else float(opens[d])
        pv = (bars["close"] * bars["volume"]).cumsum() / bars["volume"].cumsum()
        _day_loop(sim, bars, d, days, hold_last, lambda i, m: _nam_signal(sim, bars, i, m, sig, o, pc, pv, p))


def _nam_signal(sim, bars, i, m, sig, o, pc, pv, p):
    if m < 30 or m % p["check_minutes"]:
        return
    price = float(bars["close"].iloc[i])
    s = float(sig.get(m, 0.004)) * p["band_mult"]
    ub, lb = max(o, pc) * (1 + s), min(o, pc) * (1 - s)
    vwap = float(pv.iloc[i])
    eq = sim.equity(price)
    inputs = {"price": price, "ub": ub, "lb": lb, "vwap": vwap, "sigma": s}
    if price > ub:
        q = math.floor(eq * p["exposure"] / price)
        sim.decide(bars, i, q, p["exposure"], f"Price {price:.2f} broke above the noise band {ub:.2f}: go long.",
                   inputs)
    elif price < lb:
        q = -math.floor(eq * p["exposure"] / price)
        sim.decide(bars, i, q, -p["exposure"], f"Price {price:.2f} broke below the noise band {lb:.2f}: go short.",
                   inputs)
    elif sim.qty > 0 and price < vwap:
        sim.decide(bars, i, 0, 0.0, f"Long but price {price:.2f} fell under VWAP {vwap:.2f}: exit.", inputs)
    elif sim.qty < 0 and price > vwap:
        sim.decide(bars, i, 0, 0.0, f"Short but price {price:.2f} rose above VWAP {vwap:.2f}: exit.", inputs)
    else:
        what = "stay flat" if sim.qty == 0 else "hold"
        sim.decide(bars, i, sim.qty, np.sign(sim.qty) * p["exposure"] if sim.qty else 0.0,
                   f"Price {price:.2f} inside the band {lb:.2f}-{ub:.2f}: {what}.", inputs)


def _run_vwap(sim: Sim, df: pd.DataFrame, days: list, hold_last: bool) -> None:
    p = sim.book["params"]
    for d in days:
        bars = df[df["day"] == d].reset_index(drop=True)
        pv = (bars["close"] * bars["volume"]).cumsum() / bars["volume"].cumsum()

        def sig(i, m, bars=bars, pv=pv):
            if m < 15 or m % p["check_minutes"] or m > 375:
                return
            price, vwap = float(bars["close"].iloc[i]), float(pv.iloc[i])
            band = p["band_bps"] / 1e4
            eq = sim.equity(price)
            inputs = {"price": price, "vwap": vwap, "upper": vwap * (1 + band), "lower": vwap * (1 - band)}
            last_day = hold_last and d == days[-1]
            if price > vwap * (1 + band) or (last_day and m == 375 and sim.qty == 0):
                q = math.floor(eq * p["exposure"] / price)
                sim.decide(bars, i, q, p["exposure"], f"Price {price:.2f} above VWAP {vwap:.2f}: be long.", inputs)
            elif price < vwap * (1 - band):
                q = -math.floor(eq * p["exposure"] / price)
                sim.decide(bars, i, q, -p["exposure"], f"Price {price:.2f} below VWAP {vwap:.2f}: be short.", inputs)
            else:
                sim.decide(bars, i, sim.qty, np.sign(sim.qty) * p["exposure"] if sim.qty else 0.0,
                           f"Price {price:.2f} within {p['band_bps']} bp of VWAP {vwap:.2f}: no change.", inputs)
        _day_loop(sim, bars, d, days, hold_last, sig)


def _run_rsi(sim: Sim, df: pd.DataFrame, days: list, blocked_day) -> None:
    p = sim.book["params"]
    state = {"entry_m": None, "blocked": False}
    for d in days:
        bars = df[df["day"] == d].reset_index(drop=True)
        pv = (bars["close"] * bars["volume"]).cumsum() / bars["volume"].cumsum()
        rsi = _rsi(bars["close"], p["rsi_len"])

        def sig(i, m, bars=bars, pv=pv, rsi=rsi):
            if m < 15 or m > 370:
                return
            price, vwap, r = float(bars["close"].iloc[i]), float(pv.iloc[i]), float(rsi.iloc[i])
            inputs = {"price": price, "rsi": r, "vwap": vwap}
            if sim.qty == 0 and r < p["entry_rsi"] and price < vwap:
                q = math.floor(sim.equity(price) * p["exposure"] / price)
                if d >= blocked_day and not state["blocked"]:
                    state["blocked"] = True
                    sim.decide(bars, i, q * 2, 2 * p["exposure"],
                               f"RSI {r:.1f} under {p['entry_rsi']} and price under VWAP {vwap:.2f}: buy the dip "
                               f"(double size after a sizing bug).", inputs,
                               blocked=f"Order would take the book to {2 * p['exposure']:.1f}x gross exposure; "
                                       f"limit is 1.0x.")
                    return
                state["entry_m"] = m
                sim.decide(bars, i, q, p["exposure"],
                           f"RSI {r:.1f} under {p['entry_rsi']} and price under VWAP {vwap:.2f}: buy the dip.", inputs)
            elif sim.qty > 0 and r > p["exit_rsi"]:
                sim.decide(bars, i, 0, 0.0, f"RSI back to {r:.1f}: take the rebound and exit.", inputs)
            elif sim.qty > 0 and state["entry_m"] is not None and m - state["entry_m"] >= p["max_hold_min"]:
                sim.decide(bars, i, 0, 0.0, f"Held {p['max_hold_min']} minutes without a rebound (RSI {r:.1f}): "
                                            f"exit.", inputs)
        _day_loop(sim, bars, d, days, False, sig)


def _day_loop(sim: Sim, bars: pd.DataFrame, d, days, hold_last: bool, signal) -> None:
    ny = bars["timestamp"].dt.tz_convert(md.NY)
    mins = (ny.dt.hour * 60 + ny.dt.minute - 570).tolist()
    flat_done = False
    for i, m in enumerate(mins):
        if i + 1 < len(bars):
            if m >= 385 and not flat_done:
                flat_done = True
                if sim.qty != 0 and not (hold_last and d == days[-1]):
                    price = float(bars["close"].iloc[i])
                    sim.decide(bars, i, 0, 0.0, "Five minutes to the close: go flat for the night.",
                               {"price": price})
            elif not flat_done:
                signal(i, m)
        close = float(bars["close"].iloc[i])
        snap_ts = bars["timestamp"].iloc[i] + pd.Timedelta(seconds=60)
        pos_val = round(sim.qty * close, 2)
        sim.snaps.append({"book_id": sim.book["id"], "ts": _iso(snap_ts), "cash": round(sim.cash, 2),
                          "position_value": pos_val, "equity": round(sim.cash + pos_val, 2)})


# ---------------------------------------------------------------- seed

def seed(engine: Engine, days: int = 5, seed: int = 1, data_dir: Path | str | None = None,
         force: bool = False) -> dict:
    if engine.dialect.name != "sqlite" and "demo" not in _db_name(engine).lower() and not force:
        raise SystemExit("Refusing to seed: the database name has no 'demo' in it (pass force=True).")
    data_dir = Path(data_dir or os.environ.get("TRADING_LAB_DATA") or "data")
    S.create_all(engine)
    rng = random.Random(seed)
    data = load_bars(data_dir, days)
    all_days = sorted(set(next(iter(data.values()))["day"]))
    sim_days = all_days[-days:]
    first_bar = min(df[df["day"] == sim_days[0]]["timestamp"].iloc[0] for df in data.values())
    created = first_bar - pd.Timedelta(hours=2)
    ids = {t: 0 for t in ("decision", "fill", "cash_ledger", "trade")}
    sims = []
    for b in BOOKS:
        sim = Sim(book=b, rng=rng, ids=ids, cash=b["capital"])
        sim.ledger.append({"id": sim.next_id("cash_ledger"), "book_id": b["id"], "ts": _iso(created),
                           "kind": "allocation", "amount": b["capital"], "fill_id": None,
                           "note": "initial allocation"})
        df = data[b["symbol"]]
        if b["id"] == "namqqq":
            _run_nam(sim, df, sim_days, hold_last=False)
        elif b["id"] == "vwapspy":
            _run_vwap(sim, df, sim_days, hold_last=True)
        else:
            _run_rsi(sim, df, sim_days, blocked_day=sim_days[min(1, len(sim_days) - 1)])
        sims.append(sim)

    # broker account: the sum of the books, at every minute
    acct: dict[str, list] = {}
    for sim in sims:
        for s in sim.snaps:
            a = acct.setdefault(s["ts"], [0.0, 0.0])
            a[0] += s["cash"]
            a[1] += s["position_value"]
    acct_rows = [{"book_id": S.ACCOUNT, "ts": ts, "cash": round(c, 2), "position_value": round(p, 2),
                  "equity": round(c + p, 2)} for ts, (c, p) in sorted(acct.items())]
    end_ts = acct_rows[-1]["ts"]
    end = pd.Timestamp(end_ts)

    alerts, recon = [], []
    for i, d in enumerate(sim_days):
        day_end = _iso(pd.Timestamp(md.ny_day_bounds(d)[0]) + pd.Timedelta(hours=16, minutes=5))
        for sim in sims:
            q = 0.0
            for f in sim.fills:
                if f["ts"] <= day_end:
                    q += f["qty"] if f["side"] == "buy" else -f["qty"]
            recon.append({"ts": day_end, "symbol": sim.book["symbol"], "books_qty": q, "broker_qty": q, "diff": 0.0,
                          "ok": 1})
    for sim in sims:
        for o in sim.orders:
            if o["status"] == "blocked":
                alerts.append({"ts": o["created_at"], "level": "warning", "book_id": sim.book["id"],
                               "kind": "risk_block", "message": f"Order {o['id']} blocked: {o['reason']}", "acked": 0})
    alerts += [
        {"ts": _iso(created), "level": "info", "book_id": None, "kind": "trader",
         "message": "Trader started in paper mode with 3 books.", "acked": 1},
        {"ts": _iso(pd.Timestamp(md.ny_day_bounds(sim_days[0])[0]) + pd.Timedelta(hours=14, minutes=2)),
         "level": "warning", "book_id": "namqqq", "kind": "data_gap",
         "message": "No QQQ bar for 2 minutes from the stream; filled from REST.", "acked": 1},
        {"ts": _iso(end - pd.Timedelta(hours=3)), "level": "error", "book_id": "vwapspy", "kind": "reject",
         "message": "Broker rejected a cancel request: order already filled.", "acked": 0},
        {"ts": end_ts, "level": "info", "book_id": None, "kind": "reconciliation",
         "message": "End-of-day reconciliation: all symbols match the broker.", "acked": 0},
    ]
    alerts.sort(key=lambda a: a["ts"])
    heartbeats = [
        {"name": "trader", "ts": end_ts, "info": json.dumps({"mode": "paper", "books": 3, "pid": 4242,
                                                             "version": "demo"})},
        {"name": "feed", "ts": end_ts, "info": json.dumps({"symbols": ["QQQ", "SPY", "IWM"], "source": "iex",
                                                          "last_bar": end_ts})},
    ]
    controls = [
        {"ts": _iso(end - pd.Timedelta(days=1, hours=2)), "book_id": "rsiiwm", "action": "pause", "status": "done",
         "done_at": _iso(end - pd.Timedelta(days=1, hours=2) + pd.Timedelta(seconds=3)),
         "note": "pause while checking the blocked order"},
        {"ts": _iso(end - pd.Timedelta(days=1, hours=1)), "book_id": "rsiiwm", "action": "resume",
         "status": "done", "done_at": _iso(end - pd.Timedelta(days=1, hours=1) + pd.Timedelta(seconds=2)),
         "note": "sizing fixed"},
    ]
    now = S.utcnow()
    saved = [
        {"name": "Fills of today", "sql": "SELECT * FROM live.fill ORDER BY ts DESC LIMIT 50",
         "note": "DuckDB", "created_at": now, "updated_at": now},
        {"name": "P&L by book", "sql": "SELECT book_id, COUNT(*) AS trades, SUM(pnl) AS pnl FROM live.trade "
                                       "GROUP BY book_id ORDER BY pnl DESC", "note": None,
         "created_at": now, "updated_at": now},
    ]

    clear(engine)
    with engine.begin() as c:
        _insert(c, S.strategy, STRATEGIES)
        _insert(c, S.book, [{"id": b["id"], "strategy_id": b["strategy_id"], "title": b["title"],
                             "symbols": json.dumps([b["symbol"]]), "params": json.dumps(b["params"]),
                             "mode": "paper", "status": "active", "capital": b["capital"], "max_leverage": 1.0,
                             "max_daily_loss_pct": 3.0, "max_orders_per_day": 60, "created_at": _iso(created),
                             "note": "demo data"} for b in BOOKS])
        _insert(c, S.decision, [d for s in sims for d in s.decisions])
        _insert(c, S.order_, [o for s in sims for o in s.orders])
        _insert(c, S.order_event, [e for s in sims for e in s.events])
        _insert(c, S.fill, [f for s in sims for f in s.fills])
        _insert(c, S.cash_ledger, [r for s in sims for r in s.ledger])
        pos = []
        for s in sims:
            last = s.fills[-1]["ts"] if s.fills else _iso(created)
            pos.append({"book_id": s.book["id"], "symbol": s.book["symbol"], "qty": s.qty,
                        "avg_price": s.avg if s.qty else None, "realized_pnl": round(s.realized, 2),
                        "updated_at": last})
        _insert(c, S.position, pos)
        _insert(c, S.trade, [t for s in sims for t in s.trades])
        _insert(c, S.equity_snapshot, [r for s in sims for r in s.snaps] + acct_rows)
        _insert(c, S.reconciliation, recon)
        _insert(c, S.alert, alerts)
        _insert(c, S.heartbeat, heartbeats)
        _insert(c, S.control, controls)
        _insert(c, S.saved_query, saved)
    return {"days": [str(d) for d in sim_days], "decisions": ids["decision"], "fills": ids["fill"],
            "trades": ids["trade"], "snapshots": len(acct_rows) * 4,
            "equity": {s.book["id"]: s.snaps[-1]["equity"] for s in sims}}


def main(argv=None) -> None:
    p = argparse.ArgumentParser(prog="python -m trading_lab.live.demo")
    p.add_argument("--days", type=int, default=5)
    p.add_argument("--seed", type=int, default=1)
    p.add_argument("--force", action="store_true")
    a = p.parse_args(argv)
    url = os.environ.get("TRADING_LAB_DB_URL_DEMO")
    if not url:
        raise SystemExit("Set TRADING_LAB_DB_URL_DEMO.")
    eng = S.engine(url)
    import time
    t0 = time.time()
    out = seed(eng, days=a.days, seed=a.seed, force=a.force)
    out["seconds"] = round(time.time() - t0, 1)
    print(json.dumps(out))


if __name__ == "__main__":
    main()
