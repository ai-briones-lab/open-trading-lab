"""Why a book did what it did: the strategy's own indicators, recomputed for one session.

``explain(engine, data_dir, book_id, day)`` rebuilds the :class:`~trading_lab.backtest.intraday.Session`
the trader sees (local 1-minute bars: the live file of the day when there is one, the raw month
files otherwise; the history days from the raw files, as :class:`~trading_lab.live.feed.BarFeed`
does) and evaluates on it the SAME functions the live rules call (``session_vwap``,
``noise_area_momentum.bands`` / ``rule``, ``vwap_trend.target``, ``rsi_scalp.rsi_minutes`` / ``rule``).
So what is drawn is what the rule sees, up to one difference: live, the minutes of the last
quarter hour come from IEX and are replaced later by SIP bars, so a decision taken in real time
may have seen slightly different bars than the file holds now.

Nothing is written and no broker or data API is called. The per-session computation is cached
per (book, day, bar files' size and time), so today's is recomputed at most once per new bar.
"""

from __future__ import annotations

import json
import threading
from collections import OrderedDict
from datetime import date, datetime, timezone
from pathlib import Path

import numpy as np
import pandas as pd
import pyarrow.parquet as pq
from sqlalchemy import case, func, select

from ..backtest import intraday as ib
from ..strategies import noise_area_momentum as nam
from ..strategies import rsi_scalp as rsi
from ..strategies import vwap_trend as vwt
from . import schema as S
from .strategies import REGISTRY

NY = "America/New_York"
ISO = "%Y-%m-%dT%H:%M:%SZ"
LIVE_LOOKBACK = 20            # BarFeed's default history (sessions before today)
COLS = ["timestamp", "open", "high", "low", "close", "volume", "trade_count", "vwap"]

PAPERS = {
    "noise_area_momentum": 'Zarattini, Aziz and Barbon (2024), "Beat the market: an effective intraday momentum '
                           'strategy for S&P500 ETF (SPY)"',
    "vwap_trend": 'Zarattini and Aziz (2023), "Volume Weighted Average Price (VWAP): the holy grail for day '
                  'trading systems"',
    "rsi_scalp": None,
}


# ---------------------------------------------------------------- small helpers

def _f(x, n: int = 4):
    try:
        x = float(x)
    except (TypeError, ValueError):
        return None
    return None if not np.isfinite(x) else round(x, n)


def _unix(day: pd.Timestamp, i: int) -> int:
    """Unix seconds of the start of bar ``i`` of New York day ``day`` (naive midnight)."""
    return int((day + pd.Timedelta(minutes=570 + int(i))).tz_localize(NY).tz_convert("UTC").timestamp())


def _iso_unix(ts: str) -> int:
    return int(datetime.strptime(ts[:19], "%Y-%m-%dT%H:%M:%S").replace(tzinfo=timezone.utc).timestamp())


def _ny_bounds(d: date) -> tuple[str, str]:
    a = pd.Timestamp(d).tz_localize(NY).tz_convert("UTC")
    return a.strftime(ISO), (a + pd.Timedelta(days=1)).tz_convert("UTC").strftime(ISO)


def _ny_today() -> date:
    return pd.Timestamp.now(tz=NY).date()


def _pct(a, b):
    return (a / b - 1.0) * 100.0 if b else float("nan")


def _thanksgiving(year: int) -> date:
    nov1 = date(year, 11, 1)
    return date(year, 11, 1 + (3 - nov1.weekday()) % 7 + 21)


def calendar_early_close(d: date) -> bool:
    """NYSE 13:00 closes known in advance (used only for a session still in progress)."""
    if d.weekday() >= 5:
        return False
    if d == _thanksgiving(d.year) + pd.Timedelta(days=1):
        return True
    if d.month == 12 and d.day == 24:
        return True
    return d.month == 7 and d.day == 3 and d.weekday() <= 3


# ---------------------------------------------------------------- bars

def _raw_files(data_dir: Path, sym: str) -> list[Path]:
    d = data_dir / "bars" / "1Min" / "raw" / sym
    return sorted(d.glob("[0-9][0-9][0-9][0-9]-[0-9][0-9].parquet")) if d.is_dir() else []


def _live_files(data_dir: Path, sym: str) -> list[Path]:
    d = data_dir / "live" / "bars" / "1Min" / sym
    return sorted(d.glob("[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9].parquet")) if d.is_dir() else []


def _read(path: Path, lo=None, hi=None) -> pd.DataFrame:
    filters = []
    if lo is not None:
        filters.append(("timestamp", ">=", lo))
    if hi is not None:
        filters.append(("timestamp", "<", hi))
    try:
        t = pq.read_table(path, filters=filters or None)
    except Exception:
        return pd.DataFrame(columns=COLS)
    df = t.to_pandas()
    for c in COLS:
        if c not in df:
            df[c] = 0 if c == "trade_count" else np.nan
    df = df[COLS]
    df["timestamp"] = pd.to_datetime(df["timestamp"], utc=True)
    return df


def _sig(paths) -> tuple:
    out = []
    for p in paths:
        try:
            st = p.stat()
            out.append((str(p), st.st_mtime_ns, st.st_size))
        except OSError:
            pass
    return tuple(out)


def _session_days(df: pd.DataFrame) -> list[date]:
    if df.empty:
        return []
    t = df["timestamp"].dt.tz_convert(NY)
    m = t.dt.hour * 60 + t.dt.minute - 570
    return sorted(set(t[(m >= 0) & (m < ib.NBARS)].dt.date))


_days_cache: dict[tuple, list] = {}


def available_days(data_dir: Path, sym: str, around: date | None = None) -> list[date]:
    """Session dates with bars in the month files around ``around`` (all live files), sorted."""
    lives = _live_files(data_dir, sym)
    raws = _raw_files(data_dir, sym)
    if around is not None:
        keys = {f"{(pd.Timestamp(around) + pd.DateOffset(months=k)).strftime('%Y-%m')}" for k in (-1, 0, 1)}
        raws = [p for p in raws if p.stem in keys]
    else:
        raws = raws[-1:]
    key = (str(data_dir), sym, tuple(p.stem for p in lives), _sig(raws))
    hit = _days_cache.get(key)
    if hit is not None:
        return hit
    days: set[date] = {date.fromisoformat(p.stem) for p in lives}
    for p in raws:
        try:
            ts = pq.read_table(p, columns=["timestamp"]).column(0).to_pandas()
        except Exception:
            continue
        days.update(_session_days(pd.DataFrame({"timestamp": pd.to_datetime(ts, utc=True)})))
    out = sorted(d for d in days if d.weekday() < 5)
    if len(_days_cache) > 64:
        _days_cache.clear()
    _days_cache[key] = out
    return out


def latest_day(data_dir: Path, sym: str) -> date | None:
    days = available_days(data_dir, sym)
    return days[-1] if days else None


def _select_files(data_dir: Path, sym: str, day: date, lookback: int):
    months = max(2, lookback // 15 + 2)
    keys = {(pd.Timestamp(day) - pd.DateOffset(months=k)).strftime("%Y-%m") for k in range(months)}
    raws = [p for p in _raw_files(data_dir, sym) if p.stem in keys]
    first = (pd.Timestamp(day) - pd.DateOffset(months=months)).date().isoformat()
    lives = [p for p in _live_files(data_dir, sym) if first <= p.stem <= day.isoformat()]
    return months, raws, lives


def files_signature(data_dir: Path, sym: str, day: date, lookback: int) -> tuple:
    _, raws, lives = _select_files(data_dir, sym, day, lookback)
    return _sig(raws + lives)


def load_frame(data_dir: Path, sym: str, day: date, lookback: int) -> pd.DataFrame:
    """1-minute bars (UTC ``timestamp`` column) of ``day`` and the ``lookback`` sessions before it.

    ``day``: its live file when there is one, else the raw month file. History days: raw, else live."""
    months, raws, lives = _select_files(data_dir, sym, day, lookback)
    day_end = pd.Timestamp(day).tz_localize(NY).tz_convert("UTC") + pd.Timedelta(days=1)
    lo = (pd.Timestamp(day) - pd.DateOffset(months=months)).tz_localize(NY).tz_convert("UTC")
    raw = pd.concat([_read(p, lo, day_end) for p in raws], ignore_index=True) if raws else pd.DataFrame(columns=COLS)
    raw_d = raw["timestamp"].dt.tz_convert(NY).dt.date if len(raw) else pd.Series([], dtype=object)
    live_by_day = {date.fromisoformat(p.stem): p for p in lives}
    raw_days = set(_session_days(raw))
    hist_days = sorted(d for d in (raw_days | set(live_by_day)) if d < day)
    hist_days = hist_days[-lookback:] if lookback > 0 else []
    parts = []
    for d in hist_days + [day]:
        if d == day and d in live_by_day:
            parts.append(_read(live_by_day[d]))
        elif d in raw_days:
            parts.append(raw[(raw_d == d).to_numpy()])
        elif d in live_by_day:
            parts.append(_read(live_by_day[d]))
    parts = [p for p in parts if len(p)]
    if not parts:
        return pd.DataFrame(columns=COLS)
    df = pd.concat(parts, ignore_index=True)
    return df.drop_duplicates("timestamp", keep="last").sort_values("timestamp", ignore_index=True)


def early_days(df: pd.DataFrame, day: date, complete: bool) -> frozenset:
    """13:00 closes among the loaded days: the backtests' rule (:func:`ib.early_close_days`, the
    afternoon's median trades per minute below 0.2 of the morning's) on finished days; for a
    session still running, the exchange calendar's fixed half days."""
    out = set()
    if len(df):
        t = df["timestamp"].dt.tz_convert(NY)
        m = (t.dt.hour * 60 + t.dt.minute - 570).to_numpy()
        dd = t.dt.date.to_numpy()
        tc = df["trade_count"].to_numpy(float)
        frame = pd.DataFrame({"d": dd, "m": m, "tc": tc})
        am = frame[(frame.m >= 30) & (frame.m < 205)].groupby("d")["tc"].median()
        pm = frame[(frame.m >= 215) & (frame.m < 385)].groupby("d")["tc"].median()
        ratio = (pm.reindex(am.index) / am).fillna(0.0)
        for d, r in ratio.items():
            if d == day and not complete:
                continue
            if r < 0.2:
                out.add(pd.Timestamp(d))
    if not complete and calendar_early_close(day):
        out.add(pd.Timestamp(day))
    return frozenset(out)


_ca_cache: dict[tuple, tuple] = {}
_ca_lock = threading.Lock()


def actions(data_dir: Path, sym: str):
    folder = data_dir / "corporate_actions"
    key = (str(folder), sym, _sig(sorted(folder.glob("*.parquet"))) if folder.is_dir() else ())
    with _ca_lock:
        if key not in _ca_cache:
            if len(_ca_cache) > 32:
                _ca_cache.clear()
            _ca_cache[key] = ib.corporate_actions(data_dir, sym)   # the feed's own source
        return _ca_cache[key]


def build_session(data_dir: Path, sym: str, day: date, lookback: int, today: date | None = None):
    """(Session, day row, last bar index, complete) or None without bars that day."""
    df = load_frame(data_dir, sym, day, lookback)
    if df.empty:
        return None
    ny = df.set_index(pd.DatetimeIndex(df["timestamp"]).tz_convert(NY))
    on_day = ny[ny.index.date == day]
    mins = on_day.index.hour * 60 + on_day.index.minute - 570
    reg = (mins >= 0) & (mins < ib.NBARS)
    if not reg.any():
        return None
    last_i = int(np.asarray(mins[reg]).max())
    today = today or _ny_today()
    complete = day < today or last_i >= ib.NBARS - 1
    early = early_days(df, day, complete)
    if complete and pd.Timestamp(day) in early:
        last_i = min(last_i, ib.EARLY_NBARS - 1)
    div, split = actions(data_dir, sym)
    s = ib.session_from_bars(ny[["open", "high", "low", "close", "volume", "vwap"]], sym, early, div, split)
    d = int(np.flatnonzero(s.dates == pd.Timestamp(day))[0])
    last_i = min(last_i, int(s.n_bars[d]) - 1)
    if day == today and last_i >= int(s.n_bars[d]) - 1:
        complete = True
    return s, d, last_i, complete


# ---------------------------------------------------------------- guides

def _rsi_step(params) -> int:
    return int(str((params or {}).get("variant", "5min")).removesuffix("min"))


def guide(strategy_id: str, params: dict | None, strategy_row: dict | None) -> dict | None:
    params = dict(params or {})
    src = {"paper": PAPERS.get(strategy_id),
           "research": f"results/{strategy_row['research_ref']}" if strategy_row and strategy_row.get("research_ref")
           else None,
           "module": (strategy_row or {}).get("module"),
           "description": (strategy_row or {}).get("description")}
    vwap_ind = {"key": "vwap", "label": "Session VWAP", "pane": "price",
                "meaning": "The average price paid today, each trade weighted by its size, from 09:30 up to this "
                           "minute: where the day's buyers and sellers are, on average.",
                "formula": "sum(bar VWAP x bar volume) / sum(bar volume) over today's regular-session 1-minute bars"}
    if strategy_id == "noise_area_momentum":
        name = params.get("variant", "vwap")
        kw = nam.VARIANTS[name][1] if name in nam.VARIANTS else {"variant": name}
        lev = float(params.get("leverage", 1.0))
        vw = kw.get("variant") == "vwap"
        steps = [
            "Checks only on the close of the 1-minute bars ending at 10:00, 10:30, 11:00 ... 15:30 (12:30 on "
            "13:00-close days); the order fills at the open of the next minute. Nothing is traded before 10:00, "
            "and between checks nothing changes.",
        ]
        if vw:
            steps += [
                "Long when the price at the check is above both the upper bound UB and the session VWAP "
                "(price > max(UB, VWAP)).",
                "Short when the price is below both the lower bound LB and the session VWAP "
                "(price < min(LB, VWAP)).",
                "Otherwise flat. So a long is closed at the first check that finds the price back below "
                "max(UB, VWAP): the VWAP works as a trailing stop, checked every 30 minutes, not within the bar. "
                "A jump from above the upper level to below the lower one reverses the position.",
            ]
        else:
            steps += [
                "Long when the price at the check is above the upper bound UB; short when it is below the lower "
                "bound LB.",
                "Flat when it is back inside the noise area; a jump from above UB to below LB reverses.",
            ]
        size = (f"Size: {lev:g}x book equity" if not kw.get("voltarget") else
                f"Size: min(4, 2% / standard deviation of the last 14 daily close-to-close returns) x {lev:g} "
                "of book equity")
        steps += [
            size + "; a position is never resized while the side stays the same.",
            "If the trader starts between two checks, the last check's result is applied at once.",
            "Flat at the session close at the latest; nothing is held overnight.",
        ]
        inds = [
            {"key": "price", "label": "Price", "pane": "price",
             "meaning": "The last traded price when the check's minute closes (the previous one if that "
                        "minute had no trade).",
             "formula": "close of the 1-minute bar ending at the check, carried forward"},
            {"key": "sigma", "label": "Noise width (sigma)", "pane": "pct",
             "meaning": "How far the price had usually moved away from the day's open by this time of day over "
                        "the last 14 sessions: moves smaller than this count as noise.",
             "formula": "mean over the previous 14 sessions (at least 10 needed; half days skipped after 13:00) "
                        "of |price at this check / that day's open - 1| (shown in %)"},
            {"key": "ub", "label": "Upper bound UB", "pane": "price",
             "meaning": "Top of the noise area. It starts from the higher of today's open and yesterday's close, "
                        "so an overnight gap up alone is not a breakout.",
             "formula": "max(today's 09:30 open, yesterday's close - dividend going ex today) x (1 + sigma)"},
            {"key": "lb", "label": "Lower bound LB", "pane": "price",
             "meaning": "Bottom of the noise area, from the lower of today's open and yesterday's close, so a gap "
                        "down alone is not a breakdown.",
             "formula": "min(today's 09:30 open, yesterday's close - dividend going ex today) x (1 - sigma)"},
        ]
        if vw:
            inds += [vwap_ind,
                     {"key": "upper", "label": "Long level", "pane": "price",
                      "meaning": "A check above this line goes (or stays) long; below it a long is closed.",
                      "formula": "max(UB, session VWAP) at the check"},
                     {"key": "lower", "label": "Short level", "pane": "price",
                      "meaning": "A check below this line goes (or stays) short; above it a short is closed.",
                      "formula": "min(LB, session VWAP) at the check"}]
        return {"title": f"Noise-area intraday momentum (variant {name})",
                "summary": "The noise area is the band in which the price usually wanders around the day's open by "
                           "this time of day. When a half-hour check finds the price outside that band"
                           + (" and on the same side of the session VWAP" if vw else "")
                           + ", the book follows the move; otherwise it stays flat. Every position is closed by "
                             "the end of the day.",
                "rule": steps, "indicators": inds, "params": params, "source": src}
    if strategy_id == "vwap_trend":
        return {"title": "VWAP trend (1 minute)",
                "summary": "Always in the market during the session: long while the price is above the session "
                           "VWAP, short while it is below. It decides on every 1-minute close and reverses at "
                           "each cross. Flat at the close.",
                "rule": [
                    "On the close of every regular-session 1-minute bar from 09:30 on, compare the close with the "
                    "session VWAP up to and including that bar.",
                    "Close above the VWAP: long, 1x book equity.",
                    "Close below the VWAP: short, 1x book equity.",
                    "Close exactly equal to the VWAP, or a minute without a trade: no change.",
                    "A change of side reverses the position at the next minute's open.",
                    "Flat at the session close; nothing is held overnight.",
                ],
                "indicators": [
                    {"key": "price", "label": "Close", "pane": "price",
                     "meaning": "The last traded price of the minute.", "formula": "close of the 1-minute bar"},
                    vwap_ind,
                    {"key": "dist_bp", "label": "Distance from VWAP", "pane": "bp",
                     "meaning": "How far the close is from the VWAP in basis points (1 bp = 0.01%): positive means "
                                "above (long), negative below (short).",
                     "formula": "(close / VWAP - 1) x 10,000"},
                ],
                "params": params, "source": src}
    if strategy_id == "rsi_scalp":
        step = _rsi_step(params)
        unit = f"{step}-minute" if step > 1 else "1-minute"
        when = ("every 5 minutes, on the close of each 5-minute bar (the 1-minute bars ending at 09:35, 09:40 ... "
                "15:55; none at the close)" if step == 5 else "on the close of every regular-session 1-minute bar")
        return {"title": f"RSI(14) scalp ({unit})",
                "summary": f"Mean reversion: buys when the {unit} RSI says the price has fallen unusually fast "
                           f"(below {rsi.LO:g}) and sells short when it has risen unusually fast (above {rsi.HI:g}); "
                           f"the position is closed when the RSI comes back to {rsi.MID:g}. Flat at the close.",
                "rule": [
                    f"Decides {when}, on RSI({rsi.PERIOD}) of {unit} closes.",
                    f"When flat: RSI below {rsi.LO:g} -> long 1x book equity; RSI above {rsi.HI:g} -> short 1x.",
                    f"When long: exit on the first close with RSI at or above {rsi.MID:g}. When short: exit on the "
                    f"first close with RSI at or below {rsi.MID:g}.",
                    "No stop loss and no profit target besides that exit.",
                    "Orders fill at the next 1-minute open.",
                    "Flat at the session close; nothing is held overnight.",
                ],
                "indicators": [
                    {"key": "price", "label": f"{unit.capitalize()} close", "pane": "price",
                     "meaning": f"The last traded price at the end of each {unit} bar.",
                     "formula": f"close of the {unit} bar (last 1-minute close in it, carried forward)"},
                    {"key": "rsi", "label": f"RSI({rsi.PERIOD})", "pane": "osc",
                     "meaning": "Relative Strength Index, 0 to 100: compares the recent rises with the recent "
                                f"falls. Below {rsi.LO:g} the price has mostly been falling (oversold), above "
                                f"{rsi.HI:g} mostly rising (overbought).",
                     "formula": f"100 - 100 / (1 + average gain / average loss), Wilder averages (weight 1/{rsi.PERIOD})"
                                f" of the changes of {unit} closes, one series running across days (regular "
                                f"session only; live it starts {LIVE_LOOKBACK} sessions back)"},
                ],
                "params": params, "source": src}
    return None


# ---------------------------------------------------------------- per-strategy computation

def _pts(day, idx, vals, n=4):
    out = []
    for i, v in zip(idx, vals):
        f = _f(v, n)
        if f is not None:
            out.append({"t": _unix(day, i), "v": f})
    return out


def _held(day, bars, raw_target, last_i, complete, n_bars):
    """Position the rule wants after each bar: its targets carried forward (flat before the first)."""
    cur = 0.0
    out = []
    for i in bars:
        v = raw_target.get(i)
        if v is not None and np.isfinite(v):
            cur = float(v)
        if complete and i == n_bars - 1:
            cur = 0.0
        out.append({"t": _unix(day, i), "v": round(cur, 4)})
    return out


def compute(strategy_id: str, params: dict, s: ib.Session, d: int, last_i: int, complete: bool) -> dict:
    day = s.dates[d]
    n = int(s.n_bars[d])
    bars = list(range(0, last_i + 1))
    price = s.price[d]
    vw = s.session_vwap()[d]
    series: dict[str, list] = {"price": _pts(day, bars, price[bars]), "vwap": _pts(day, bars, vw[bars])}
    levels: dict[str, list] = {}
    extra: dict = {"step": 1, "n_bars": n}
    raw: dict[int, float] = {}
    if strategy_id == "noise_area_momentum":
        name = params.get("variant", "vwap")
        kw = nam.VARIANTS[name][1]
        lev = float(params.get("leverage", 1.0))
        idx, p, ub, lb = nam.bands(s)
        upper_ref = np.fmax(s.day_open[d], s.prev_close[d] - s.dividend[d])
        sig = ub[d] / upper_ref - 1.0
        if kw["variant"] == "vwap":
            vwk = vw[idx]
            up, dn = np.fmax(ub[d], vwk), np.fmin(lb[d], vwk)
        else:
            up, dn = ub[d], lb[d]
        tgt = nam.rule(**kw)(s)[0][d]
        seen = [j for j, k in enumerate(idx) if k <= last_i]
        ks = [int(idx[j]) for j in seen]
        series.update({"ub": _pts(day, ks, ub[d][seen]), "lb": _pts(day, ks, lb[d][seen]),
                       "upper": _pts(day, ks, up[seen]), "lower": _pts(day, ks, dn[seen]),
                       "sigma": _pts(day, ks, sig[seen] * 100, 5),
                       "check_price": _pts(day, ks, p[d][seen])})
        for k in ks:
            if np.isfinite(tgt[k]):
                raw[k] = float(tgt[k]) * lev
        extra.update({"checks": [int(k) for k in idx if k <= n - 31],
                      "bands": [{"k": int(k), "label": ib.bar_label(int(k) + 1), "ub": _f(ub[d][j]),
                                 "lb": _f(lb[d][j]), "sigma_pct": _f(sig[j] * 100, 5)}
                                for j, k in enumerate(idx) if k <= n - 31],
                      "day_open": _f(s.day_open[d]), "prev_close": _f(s.prev_close[d] - s.dividend[d]),
                      "variant": kw["variant"], "leverage": lev, "voltarget": bool(kw.get("voltarget"))})
        extra["state_last"] = None
        for j in seen:
            extra["state_last"] = {"k": int(idx[j]), "label": ib.bar_label(int(idx[j]) + 1), "price": _f(p[d][j]),
                                   "upper": _f(up[j]), "lower": _f(dn[j]), "ub": _f(ub[d][j]), "lb": _f(lb[d][j]),
                                   "vwap": _f(vw[idx[j]]), "target": _f(tgt[idx[j]] * lev)}
    elif strategy_id == "vwap_trend":
        t = vwt.target(s)[d]
        with np.errstate(invalid="ignore", divide="ignore"):
            dist = (price / vw - 1) * 1e4
        series["dist_bp"] = _pts(day, bars, dist[bars], 3)
        levels["dist_bp"] = [0.0]
        for i in bars:
            if np.isfinite(t[i]):
                raw[i] = float(t[i])
    elif strategy_id == "rsi_scalp":
        step = _rsi_step(params)
        extra["step"] = step
        R = rsi.rsi_minutes(s, step)
        sb = [i for i in bars if step == 1 or i % step == step - 1]
        series["rsi"] = _pts(day, sb, R[d][sb], 3)
        series["price"] = _pts(day, sb, price[sb])
        levels["rsi"] = [rsi.LO, rsi.MID, rsi.HI]
        decide = rsi.rule(step)(s)
        want = np.zeros(len(s.dates))
        for i in range(0, min(last_i + 1, n)):
            dec = decide(i, want)
            if dec is not None and np.isfinite(dec[0][d]) and i < n - 1:
                want[d] = dec[0][d]
                raw[i] = float(dec[0][d])
    else:
        return {"series": series, "levels": levels, "target": [], "extra": extra}
    target = _held(day, bars, raw, last_i, complete, n)
    extra["raw_target"] = {int(k): v for k, v in raw.items()}
    return {"series": series, "levels": levels, "target": target, "extra": extra}


# ---------------------------------------------------------------- database pieces

def _db(engine, book_id: str, sym: str, day: date):
    T = S.metadata.tables
    B, ST, D, F, ES = T["book"], T["strategy"], T["decision"], T["fill"], T["equity_snapshot"]
    a, b = _ny_bounds(day)
    signed = case((F.c.side == "buy", F.c.qty), else_=-F.c.qty)
    with engine.connect() as c:
        bk = c.execute(select(B).where(B.c.id == book_id)).mappings().first()
        if bk is None:
            return None
        bk = dict(bk)
        st = c.execute(select(ST).where(ST.c.id == bk["strategy_id"])).mappings().first()
        decs = [dict(r) for r in c.execute(select(D).where(D.c.book_id == book_id, D.c.ts >= a, D.c.ts < b)
                                           .order_by(D.c.ts, D.c.id)).mappings()]
        q0 = c.execute(select(func.sum(signed)).where(F.c.book_id == book_id, F.c.symbol == sym, F.c.ts < a)).scalar()
        fills = [dict(r) for r in c.execute(select(F.c.ts, F.c.side, F.c.qty, F.c.price)
                                            .where(F.c.book_id == book_id, F.c.symbol == sym, F.c.ts >= a,
                                                   F.c.ts < b).order_by(F.c.ts, F.c.id)).mappings()]
        eq = [tuple(r) for r in c.execute(select(ES.c.ts, ES.c.equity).where(ES.c.book_id == book_id, ES.c.ts < b)
                                          .where(ES.c.ts >= a).order_by(ES.c.ts))]
        eq_prev = c.execute(select(ES.c.equity).where(ES.c.book_id == book_id, ES.c.ts < a)
                            .order_by(ES.c.ts.desc()).limit(1)).scalar()
    return bk, (dict(st) if st else None), decs, float(q0 or 0.0), fills, eq, eq_prev


def _decode(v):
    if isinstance(v, str):
        try:
            return json.loads(v)
        except ValueError:
            return v
    return v


def _actual(day, bars, price, q0, fills, eq, eq0):
    """Signed position value / book equity after each 1-minute bar (fills counted in the minute they happen)."""
    f_t = [(_iso_unix(f["ts"]), (1 if f["side"] == "buy" else -1) * float(f["qty"])) for f in fills]
    e_t = [(_iso_unix(t), float(v)) for t, v in eq]
    out, qty, fi, ei, equity = [], q0, 0, 0, eq0
    for i in bars:
        end = _unix(day, i) + 60
        while fi < len(f_t) and f_t[fi][0] < end:
            qty += f_t[fi][1]
            fi += 1
        while ei < len(e_t) and e_t[ei][0] < end:
            equity = e_t[ei][1]
            ei += 1
        px = price[i]
        v = qty * px / equity if equity and np.isfinite(px) else 0.0
        out.append({"t": _unix(day, i), "v": round(float(v), 4), "qty": qty})
    return out


def _evaluations(data_dir: Path, book_id: str, day: date) -> list[dict]:
    f = data_dir / "live" / "inputs" / book_id / f"{day.isoformat()}.jsonl"
    rows = []
    try:
        text = f.read_text()
    except OSError:
        return rows
    for line in text.splitlines():
        try:
            r = json.loads(line)
            t = _iso_unix(r.get("bar_ts") or r["ts"])
        except (ValueError, KeyError, TypeError):
            continue
        rows.append({"ts": r.get("ts"), "bar_ts": r.get("bar_ts"), "t": t, "symbol": r.get("symbol"),
                     "exposure": r.get("exposure"), "reason": r.get("reason"),
                     "inputs": {k: v for k, v in r.items()
                                if k not in ("ts", "bar_ts", "symbol", "exposure", "reason")}})
    return rows[::-1]


# ---------------------------------------------------------------- now

def _side(e) -> str:
    return "long" if e and e > 0 else "short" if e and e < 0 else "flat"


def _now(strategy_id, params, comp, s, d, last_i, complete, actual) -> dict:
    day = s.dates[d]
    price = float(s.price[d, last_i])
    vw = float(s.session_vwap()[d, last_i])
    tgt = comp["target"][-1]["v"] if comp["target"] else 0.0
    pos = actual[-1] if actual else {"v": 0.0, "qty": 0.0}
    out = {"t": _unix(day, last_i), "bar": ib.bar_label(last_i), "asof": ib.bar_label(last_i + 1), "complete": complete, "price": _f(price),
           "vwap": _f(vw), "target": tgt, "position_qty": pos["qty"], "position_exposure": pos["v"],
           "values": {}, "sentence": "", "triggers": []}
    if strategy_id == "vwap_trend":
        dist = (price / vw - 1) * 1e4
        out["values"] = {"price": _f(price), "vwap": _f(vw), "dist_bp": _f(dist, 2)}
        side = "long" if dist > 0 else "short" if dist < 0 else "unchanged"
        out["sentence"] = (f"Price {price:.2f} is {abs(dist):.0f} bp {'above' if dist >= 0 else 'below'} the "
                           f"session VWAP {vw:.2f}: {side}.")
        if not complete:
            if tgt >= 0:
                out["triggers"].append(f"Goes short when a 1-minute close is below {vw:.2f} "
                                       f"({_pct(vw, price):+.2f}% from {price:.2f}); the VWAP moves with every trade.")
            if tgt <= 0:
                out["triggers"].append(f"Goes long when a 1-minute close is above {vw:.2f} "
                                       f"({_pct(vw, price):+.2f}% from {price:.2f}).")
            out["triggers"].append(f"Next decision at {ib.bar_label(last_i + 2)}, on the close of the "
                                   f"{ib.bar_label(last_i + 1)}-{ib.bar_label(last_i + 2)} minute.")
    elif strategy_id == "noise_area_momentum":
        ex = comp["extra"]
        st = ex.get("state_last")
        nxt = next((b for b in ex.get("bands", []) if b["k"] > last_i), None)
        if st:
            out["values"] = {"price": st["price"], "ub": st["ub"], "lb": st["lb"], "vwap": st["vwap"],
                             "upper": st["upper"], "lower": st["lower"]}
            where = ("above the long level" if st["price"] > st["upper"] else
                     "below the short level" if st["price"] < st["lower"] else "inside")
            out["sentence"] = (f"At the {st['label']} check, price {st['price']:.2f} was {where} "
                               f"[{st['lower']:.2f}, {st['upper']:.2f}]: {_side(st['target'])}. "
                               f"Now {price:.2f}, VWAP {vw:.2f}.")
        else:
            out["sentence"] = (f"No check yet today (first at 10:00). Price {price:.2f}, VWAP {vw:.2f}, "
                               f"open {ex.get('day_open')}.")
        if nxt and not complete and nxt["ub"] is not None:
            vwap_txt = ex.get("variant") == "vwap"
            up = max(nxt["ub"], vw) if vwap_txt else nxt["ub"]
            dn = min(nxt["lb"], vw) if vwap_txt else nxt["lb"]
            out["values"].update({"next_ub": nxt["ub"], "next_lb": nxt["lb"], "next_sigma_pct": nxt["sigma_pct"]})
            out["triggers"] += [
                f"Next check at {nxt['label']}.",
                f"Long then if the price is above {up:.2f} ({_pct(up, price):+.2f}% from {price:.2f})"
                + (f" = max(UB {nxt['ub']:.2f}, VWAP now {vw:.2f})." if vwap_txt else f" (UB)."),
                f"Short then if below {dn:.2f} ({_pct(dn, price):+.2f}%)"
                + (f" = min(LB {nxt['lb']:.2f}, VWAP now {vw:.2f})." if vwap_txt else " (LB)."),
                f"Flat otherwise. Noise width at that check: {nxt['sigma_pct']:.3f}%.",
            ]
        elif not complete:
            out["triggers"].append("No check left today: the position is closed at the session close.")
    elif strategy_id == "rsi_scalp":
        step = comp["extra"]["step"]
        R = rsi.rsi_minutes(s, step)[d]
        k = last_i if (step == 1 or last_i % step == step - 1) else last_i - (last_i % step) - 1
        r = float(R[k]) if k >= 0 and np.isfinite(R[k]) else float("nan")
        out["values"] = {"price": _f(s.price[d, k] if k >= 0 else price), "rsi": _f(r, 2)}
        held = np.sign(pos["v"]) if pos["v"] else np.sign(tgt)
        rtxt = f"{r:.1f}" if np.isfinite(r) else "n/a"
        bar_txt = ib.bar_label(k + 1) if k >= 0 else "-"
        out["sentence"] = (f"RSI({rsi.PERIOD}) on the {bar_txt} close is {rtxt}: "
                           + ("flat, waiting for an extreme." if held == 0 else
                              f"{_side(held)}, waiting for RSI to reach {rsi.MID:g}."))
        if not complete:
            nk = last_i + 1 + ((step - 1 - (last_i + 1) % step) % step)
            if held == 0:
                out["triggers"] += [f"Long entry needs RSI below {rsi.LO:g}, now {rtxt}.",
                                    f"Short entry needs RSI above {rsi.HI:g}, now {rtxt}."]
            elif held > 0:
                out["triggers"].append(f"Long exit needs RSI at or above {rsi.MID:g}, now {rtxt}.")
            else:
                out["triggers"].append(f"Short exit needs RSI at or below {rsi.MID:g}, now {rtxt}.")
            if nk < int(s.n_bars[d]):
                out["triggers"].append(f"Next RSI value on the {ib.bar_label(nk + 1)} close.")
    if complete:
        out["sentence"] += " Session over: flat at the close."
    return out


# ---------------------------------------------------------------- entry point

_cache: OrderedDict = OrderedDict()
_lock = threading.Lock()


def _empty(book, strategy_row, day, sym, g) -> dict:
    return {"book_id": book["id"], "strategy_id": book["strategy_id"], "symbol": sym,
            "day": day.isoformat() if day else None, "days": {"prev": None, "next": None}, "guide": g,
            "series": {}, "levels": {}, "target": [], "actual": [], "decisions": [], "evaluations": [],
            "now": None, "checks": []}


def explain(engine, data_dir, book_id: str, day: str | None = None, symbol: str | None = None,
            today: date | None = None) -> dict | None:
    """The explanation of one book on one session (None when the book does not exist)."""
    data_dir = Path(data_dir)
    T = S.metadata.tables
    with engine.connect() as c:
        bk = c.execute(select(T["book"]).where(T["book"].c.id == book_id)).mappings().first()
    if bk is None:
        return None
    bk = dict(bk)
    syms = _decode(bk["symbols"]) or []
    sym = (symbol or (syms[0] if syms else "")).upper()
    params = _decode(bk["params"]) or {}
    d = date.fromisoformat(day) if day else (latest_day(data_dir, sym) if sym else None)
    got = _db(engine, book_id, sym, d) if d else None
    strategy_row = got[1] if got else None
    if strategy_row is None:
        with engine.connect() as c:
            r = c.execute(select(T["strategy"]).where(T["strategy"].c.id == bk["strategy_id"])).mappings().first()
            strategy_row = dict(r) if r else None
    g = guide(bk["strategy_id"], params, strategy_row)
    out = _empty(bk, strategy_row, d, sym, g)
    if d is None or not sym:
        return out
    days = available_days(data_dir, sym, d)
    out["days"] = {"prev": next((x.isoformat() for x in reversed(days) if x < d), None),
                   "next": next((x.isoformat() for x in days if x > d), None)}
    _, _, decs, q0, fills, eq, eq_prev = got
    out["decisions"] = [{**{k: _decode(v) if k == "inputs" else v for k, v in r.items()},
                         "t": _iso_unix(r["bar_ts"] or r["ts"]) // 60 * 60} for r in decs]
    out["evaluations"] = _evaluations(data_dir, book_id, d)
    known = bk["strategy_id"] in REGISTRY and g is not None
    lookback = 0 if bk["strategy_id"] == "vwap_trend" else LIVE_LOOKBACK
    today = today or _ny_today()
    sig = files_signature(data_dir, sym, d, lookback)
    key = (book_id, bk["strategy_id"], json.dumps(params, sort_keys=True), sym, d, sig, d >= today)
    with _lock:
        hit = _cache.get(key)
        if hit is not None:
            _cache.move_to_end(key)
    if hit is None:
        built = build_session(data_dir, sym, d, lookback, today)
        if built is None:
            hit = (None,)
        else:
            s, di, last_i, complete = built
            comp = compute(bk["strategy_id"] if known else "", params, s, di, last_i, complete)
            hit = (s, di, last_i, complete, comp)
        with _lock:
            _cache[key] = hit
            while len(_cache) > 24:
                _cache.popitem(last=False)
    if hit[0] is None:
        return out
    s, di, last_i, complete, comp = hit
    bars = list(range(0, last_i + 1))
    actual = _actual(s.dates[di], bars, s.price[di], q0, fills, eq,
                     eq_prev if eq_prev is not None else float(bk["capital"]))
    out.update({"series": comp["series"], "levels": comp["levels"], "target": comp["target"],
                "actual": [{"t": a["t"], "v": a["v"]} for a in actual],
                "checks": [_unix(s.dates[di], k) for k in comp["extra"].get("checks", [])]})
    if known:
        out["now"] = _now(bk["strategy_id"], params, comp, s, di, last_i, complete, actual)
    return out
