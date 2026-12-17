"""Live 1-minute bars: local history + SIP older than 16 minutes + IEX for the last minutes.

The free data plan gives SIP (every US trade) only for data older than 15 minutes, and IEX (one
exchange, a few percent of the volume) in real time. For each symbol the feed keeps:

- history: the ``lookback_days`` sessions before today, from the local raw files
  (``bars/1Min/raw``), completed from SIP REST when the files end before yesterday;
- today: SIP bars up to ``now - 16 min`` (fetched incrementally), and IEX bars after that.

Merged bars: SIP where SIP is allowed, IEX after it. A minute without an IEX trade has no bar
(the engines carry the price). IEX volume is scaled by the SIP/IEX volume ratio measured on
the minutes both feeds have (today once 30 regular minutes overlap, else the previous session),
so the IEX minutes keep about their weight in the session VWAP. Only bars whose minute has
ended are kept.

After each update, today's merged bars are written to
``<data>/live/bars/1Min/<SYMBOL>/<YYYY-MM-DD>.parquet`` (atomic rename) for the dashboard, in
the column format of :func:`trading_lab.bars.load`.
"""

from __future__ import annotations

import json
import logging
import os
from datetime import timedelta
from pathlib import Path

import numpy as np
import pandas as pd
import pyarrow as pa
import pyarrow.parquet as pq

from .. import bars as B
from ..backtest import intraday as ib

log = logging.getLogger(__name__)

NY = "America/New_York"
EMBARGO = timedelta(minutes=16)
IEX_OVERLAP = timedelta(minutes=30)   # IEX is refetched from this long before the SIP cut
MIN_OVERLAP = 30                      # regular minutes needed to trust today's volume ratio
COLS = B.SCHEMA.names[1:]


def _iso(ts: pd.Timestamp) -> str:
    return pd.Timestamp(ts).tz_convert("UTC").strftime("%Y-%m-%dT%H:%M:%SZ")


def _empty() -> pd.DataFrame:
    return pd.DataFrame({c: pd.Series(dtype="int64" if c == "trade_count" else float) for c in COLS},
                        index=pd.DatetimeIndex([], tz="UTC", name="timestamp"))


_EMPTY = _empty()


def to_frame(raw: list[dict]) -> pd.DataFrame:
    """Alpaca bar dicts -> frame in the format of ``bars.load`` (UTC index ``timestamp``)."""
    if not raw:
        return _EMPTY.copy()
    df = pd.DataFrame(raw).rename(columns=B._RENAME)
    df["timestamp"] = pd.to_datetime(df["timestamp"], utc=True, format="ISO8601").astype("datetime64[ns, UTC]")
    df = df.drop_duplicates("timestamp").sort_values("timestamp").set_index("timestamp")
    df = df.reindex(columns=COLS)
    for c in COLS:
        df[c] = df[c].fillna(0).astype("int64") if c == "trade_count" else df[c].astype(float)
    return df


def regular(df: pd.DataFrame) -> pd.Series:
    """Mask of the rows inside 09:30-16:00 New York."""
    t = df.index.tz_convert(NY)
    m = t.hour * 60 + t.minute - 570
    return pd.Series((m >= 0) & (m < ib.NBARS), index=df.index)


def volume_ratio(sip: pd.DataFrame, iex: pd.DataFrame) -> tuple[float, int]:
    """SIP volume / IEX volume over the regular minutes both have; (ratio, minutes)."""
    both = sip.index.intersection(iex.index)
    if not len(both):
        return np.nan, 0
    s, x = sip.loc[both], iex.loc[both]
    keep = regular(s).to_numpy()
    vs, vx = s["volume"].to_numpy()[keep].sum(), x["volume"].to_numpy()[keep].sum()
    n = int(keep.sum())
    return (float(vs / vx) if vx > 0 else np.nan), n


def merge_bars(sip: pd.DataFrame, iex: pd.DataFrame, sip_until: pd.Timestamp, now: pd.Timestamp,
               ratio: float = 1.0) -> pd.DataFrame:
    """SIP bars before ``sip_until``, IEX bars from it on whose minute has ended by ``now``.

    IEX volume is multiplied by ``ratio`` (NaN -> 1)."""
    ratio = 1.0 if ratio is None or not np.isfinite(ratio) else float(ratio)
    a = sip[sip.index < sip_until]
    b = iex[(iex.index >= sip_until) & (iex.index + pd.Timedelta(minutes=1) <= now)].copy()
    b["volume"] = b["volume"] * ratio
    out = pd.concat([a, b]) if len(b) else a.copy()
    out = out[~out.index.duplicated(keep="first")].sort_index()
    out.index.name = "timestamp"
    return out


def write_day(path: Path, df: pd.DataFrame, meta: dict) -> None:
    table = pa.Table.from_pandas(df.reset_index()[B.SCHEMA.names], schema=B.SCHEMA, preserve_index=False)
    table = table.replace_schema_metadata({B.META_KEY: json.dumps(meta).encode()})
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.parent / f".{path.name}.tmp{os.getpid()}"
    pq.write_table(table, tmp, compression="zstd")
    os.replace(tmp, path)


class BarFeed:
    def __init__(self, client, symbols, data_dir, lookback_days: int = 20, *, out_dir: Path | None = None,
                 write: bool = True):
        self.client = client
        self.symbols = list(dict.fromkeys(symbols))
        self.data_dir = Path(data_dir)
        self.lookback_days = lookback_days
        self.out_dir = Path(out_dir) if out_dir else self.data_dir / "live" / "bars" / "1Min"
        self.write = write
        self.day: pd.Timestamp | None = None          # New York date (naive) of the state below
        self.calendar: pd.DataFrame | None = None
        self.early: frozenset = frozenset()
        self.history: dict[str, pd.DataFrame] = {}
        self.sip: dict[str, pd.DataFrame] = {}
        self.iex: dict[str, pd.DataFrame] = {}
        self.sip_until: dict[str, pd.Timestamp] = {}
        self.base_ratio: dict[str, float] = {}
        self.ratio: dict[str, float] = {}
        self.dividends: dict[str, pd.Series] = {}
        self.splits: dict[str, pd.Series] = {}
        self.bars: dict[str, pd.DataFrame] = {}
        self._sessions: dict[str, ib.Session] = {}
        self._hist_ny: dict[str, pd.DataFrame] = {}

    # --- fetching -------------------------------------------------------------
    def _fetch(self, symbol: str, start: pd.Timestamp, end: pd.Timestamp, feed: str) -> pd.DataFrame:
        if end <= start:
            return to_frame([])
        raw = list(self.client.stock_bars(symbol, "1Min", _iso(start), _iso(end - pd.Timedelta(seconds=1)),
                                          adjustment="raw", feed=feed))
        return to_frame(raw)

    def _load_calendar(self, day: pd.Timestamp) -> None:
        first = (day - pd.Timedelta(days=int(self.lookback_days * 1.6) + 10)).date()
        rows = self.client.calendar(first.isoformat(), day.date().isoformat())
        cal = pd.DataFrame(rows)
        cal["date"] = pd.to_datetime(cal["date"])
        self.calendar = cal
        self.early = frozenset(pd.Timestamp(d) for d, c in zip(cal["date"], cal["close"]) if str(c)[:5] == "13:00")

    def _actions(self, symbol: str, day: pd.Timestamp) -> None:
        div, split = ib.corporate_actions(self.data_dir, symbol)
        settings = getattr(self.client, "settings", None)
        if settings is not None:   # today's ex-dates may be newer than the local file
            try:
                body = self.client.get(f"{settings.data_url}/v1/corporate-actions", {
                    "symbols": symbol, "start": (day - pd.Timedelta(days=7)).date().isoformat(),
                    "end": day.date().isoformat(), "types": "cash_dividend,forward_split,reverse_split"})
                ca = body.get("corporate_actions") or {}
                for it in ca.get("cash_dividends") or []:
                    div.loc[pd.Timestamp(it["ex_date"])] = float(it["rate"])
                for kind in ("forward_splits", "reverse_splits"):
                    for it in ca.get(kind) or []:
                        split.loc[pd.Timestamp(it["ex_date"])] = float(it["new_rate"]) / float(it["old_rate"])
            except Exception as e:  # the local file still holds every older action
                log.warning("corporate actions %s: %s", symbol, e)
        self.dividends[symbol] = div.groupby(level=0).last().sort_index()
        self.splits[symbol] = split.groupby(level=0).last().sort_index()

    def _start_day(self, day: pd.Timestamp, now: pd.Timestamp) -> None:
        self.day = day
        self._load_calendar(day)
        cal_days = [d for d in self.calendar["date"] if d < day]
        want = cal_days[-self.lookback_days:]
        day_start = day.tz_localize(NY).tz_convert("UTC")
        for sym in self.symbols:
            start = want[0] if want else day - pd.Timedelta(days=40)
            hist = B.load(self.data_dir, sym, adjustment="raw", start=start.date().isoformat(),
                          end=(day - pd.Timedelta(days=1)).date().isoformat())
            hist = hist.reindex(columns=COLS)
            hist.index = hist.index.astype("datetime64[ns, UTC]")
            have = set(hist.index.tz_convert(NY).tz_localize(None).normalize()) if len(hist) else set()
            missing = [d for d in want if d not in have]
            if missing:   # local files end early: complete from SIP (in memory only)
                a = missing[0].tz_localize(NY).tz_convert("UTC")
                extra = self._fetch(sym, a, min(day_start, now - EMBARGO), "sip")
                hist = pd.concat([hist[hist.index < a], extra])
                log.info("%s: %d history bars fetched from SIP (%s on)", sym, len(extra), missing[0].date())
            if want and len(hist):   # exactly the calendar's sessions
                hd = hist.index.tz_convert(NY).tz_localize(None).normalize()
                hist = hist[hd.isin(pd.DatetimeIndex(want))]
            self.history[sym] = hist
            # base volume ratio from the previous session, where both feeds are complete
            self.base_ratio[sym] = np.nan
            if want:
                p0 = want[-1].tz_localize(NY).tz_convert("UTC")
                prev = hist[(hist.index >= p0) & (hist.index < p0 + pd.Timedelta(days=1))]
                try:
                    iex_prev = self._fetch(sym, p0, p0 + pd.Timedelta(days=1), "iex")
                    self.base_ratio[sym] = volume_ratio(prev, iex_prev)[0]
                except Exception as e:
                    log.warning("%s: IEX of the previous session: %s", sym, e)
            self.sip[sym] = to_frame([])
            self.iex[sym] = to_frame([])
            self.sip_until[sym] = day_start
            self._actions(sym, day)
        self._sessions = {}
        self._hist_ny = {}

    # --- update ---------------------------------------------------------------
    def update(self, now) -> dict[str, pd.DataFrame]:
        now = pd.Timestamp(now).tz_convert("UTC")
        day = now.tz_convert(NY).tz_localize(None).normalize()
        if day != self.day:
            self._start_day(day, now)
        day_start = day.tz_localize(NY).tz_convert("UTC")
        cut = (now - EMBARGO).floor("min")
        for sym in self.symbols:
            try:
                if cut > self.sip_until[sym]:
                    new = self._fetch(sym, self.sip_until[sym], cut, "sip")
                    self.sip[sym] = pd.concat([self.sip[sym][self.sip[sym].index < self.sip_until[sym]], new])
                    self.sip_until[sym] = cut
                a = max(day_start, self.sip_until[sym] - IEX_OVERLAP) if len(self.iex[sym]) else day_start
                fresh = self._fetch(sym, a, now.floor("min"), "iex")
                old = self.iex[sym]
                self.iex[sym] = pd.concat([old[old.index < a], fresh])
            except Exception as e:  # keep the last good bars; the trader decides on what it has
                log.error("feed %s: %s", sym, e)
            r, n = volume_ratio(self.sip[sym], self.iex[sym])
            self.ratio[sym] = r if n >= MIN_OVERLAP and np.isfinite(r) else self.base_ratio.get(sym, np.nan)
            self.bars[sym] = merge_bars(self.sip[sym], self.iex[sym], self.sip_until[sym], now, self.ratio[sym])
            if self.write:
                try:
                    write_day(self.out_dir / sym / f"{day.date()}.parquet", self.bars[sym], {
                        "symbol": sym, "date": str(day.date()), "sip_until": _iso(self.sip_until[sym]),
                        "updated_at": _iso(now), "iex_volume_ratio": self.ratio[sym], "feed": "sip+iex"})
                except OSError as e:
                    log.error("write bars %s: %s", sym, e)
        self._sessions = {}
        return self.bars

    # --- sessions -------------------------------------------------------------
    def frame(self, symbol: str) -> pd.DataFrame:
        """History and today's merged bars, New York index."""
        if symbol not in self._hist_ny:
            h = self.history.get(symbol, _EMPTY)
            self._hist_ny[symbol] = h.set_axis(h.index.tz_convert(NY))
        h = self._hist_ny[symbol]
        today = self.bars.get(symbol, _EMPTY)
        today = today.set_axis(today.index.tz_convert(NY))
        return pd.concat([h[h.index < today.index[0]], today]) if len(today) else h

    def session(self, symbol: str) -> ib.Session:
        if symbol not in self._sessions:
            self._sessions[symbol] = ib.session_from_bars(
                self.frame(symbol)[["open", "high", "low", "close", "volume", "vwap"]], symbol, self.early,
                self.dividends.get(symbol), self.splits.get(symbol))
        return self._sessions[symbol]

    def sessions(self) -> dict[str, ib.Session]:
        return {s: self.session(s) for s in self.symbols}

    def prices(self) -> dict[str, float]:
        """Last traded price per symbol (today's merged bars, else the last history close)."""
        out = {}
        for s in self.symbols:
            df = self.bars.get(s)
            if df is None or not len(df):
                df = self.history.get(s)
            if df is not None and len(df):
                out[s] = float(df["close"].iloc[-1])
        return out

    def is_trading_day(self, day: pd.Timestamp) -> bool:
        return self.calendar is not None and day in set(self.calendar["date"])
