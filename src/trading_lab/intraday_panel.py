"""Regular-session intraday bars for many symbols, aggregated once from the raw 1-minute bars.

    <data>/derived/intraday/5Min/<SYMBOL>.parquet   one row per (date, slot) that had a trade
    <data>/derived/intraday/daily_rth.parquet       one row per (symbol, date)
    <data>/derived/intraday/_DONE                   written when a build has finished

5-minute file: `date` (New York session date), `slot` (0 = 09:30-09:35 ... 77 = 15:55-16:00),
`open high low close volume vwap` (RAW prices: no split or dividend adjustment), `n` (minutes
with a trade in the slot). A slot without a trade has no row: a missing bar is not a zero
return. Only 09:30-15:59 New York time is used; on half days (13:00 close) the slots from 42
on hold after-hours prints and must be dropped by the reader (see
`trading_lab.backtest.intraday.early_close_days`).

Daily file: `open` (first regular-session minute's open), `close` (last regular-session
minute's close, normally the 15:59 bar), `auction_close` (open of the 16:00 bar, where the
closing auction print usually lands; NaN if there is none), `high low volume n_minutes`.

`load_wide(data_dir, column, symbols)` returns a (date, slot) x symbol matrix.
"""

from __future__ import annotations

import logging
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

import numpy as np
import pandas as pd

from . import bars

log = logging.getLogger(__name__)
OPEN_MIN, CLOSE_MIN = 9 * 60 + 30, 16 * 60


def root(data_dir: Path | str) -> Path:
    return Path(data_dir) / "derived" / "intraday"


def aggregate(df: pd.DataFrame, minutes: int = 5) -> tuple[pd.DataFrame, pd.DataFrame]:
    """1-minute bars indexed by UTC timestamp -> (intraday bars, daily regular-session rows)."""
    ny = df.index.tz_convert(bars.NY)
    mins = (ny.hour * 60 + ny.minute).to_numpy()
    date = ny.tz_localize(None).normalize()
    d = df.assign(date=date, minute=mins)
    d["dollar"] = d["vwap"].fillna(d["close"]) * d["volume"]
    auction = d.loc[d["minute"] == CLOSE_MIN].groupby("date")["open"].first()
    d = d.loc[(d["minute"] >= OPEN_MIN) & (d["minute"] < CLOSE_MIN)]
    d = d.assign(slot=((d["minute"] - OPEN_MIN) // minutes).astype("int16"))
    agg = dict(open=("open", "first"), high=("high", "max"), low=("low", "min"), close=("close", "last"),
               volume=("volume", "sum"), dollar=("dollar", "sum"), n=("close", "size"))
    intra = d.groupby(["date", "slot"], sort=True).agg(**agg).reset_index()
    intra["vwap"] = np.where(intra["volume"] > 0, intra["dollar"] / intra["volume"].replace(0, np.nan), intra["close"])
    intra["n"] = intra["n"].astype("int8")
    intra = intra[["date", "slot", "open", "high", "low", "close", "volume", "vwap", "n"]]
    daily = d.groupby("date", sort=True).agg(open=("open", "first"), high=("high", "max"), low=("low", "min"),
                                             close=("close", "last"), volume=("volume", "sum"),
                                             n_minutes=("close", "size")).reset_index()
    daily["auction_close"] = daily["date"].map(auction)
    return intra, daily


def _build_one(args: tuple[str, str, int]) -> pd.DataFrame | None:
    data_dir, symbol, minutes = args
    df = bars.load(Path(data_dir), symbol, "1Min", "raw")
    if df.empty:
        return None
    intra, daily = aggregate(df, minutes)
    out = root(data_dir) / f"{minutes}Min" / f"{symbol}.parquet"
    out.parent.mkdir(parents=True, exist_ok=True)
    tmp = out.with_suffix(".tmp")
    intra.to_parquet(tmp, index=False)
    tmp.replace(out)
    daily.insert(0, "symbol", symbol)
    return daily


def build(data_dir: Path | str, symbols: list[str], minutes: int = 5, workers: int = 4) -> Path:
    r = root(data_dir)
    r.mkdir(parents=True, exist_ok=True)
    (r / "_DONE").unlink(missing_ok=True)
    days, missing = [], []
    with ProcessPoolExecutor(workers) as pool:
        for sym, daily in zip(symbols, pool.map(_build_one, [(str(data_dir), s, minutes) for s in symbols], chunksize=4)):
            if daily is None:
                missing.append(sym)
            else:
                days.append(daily)
    pd.concat(days, ignore_index=True).to_parquet(r / "daily_rth.parquet", index=False)
    (r / "_DONE").write_text(f"{len(days)} symbols, {minutes}Min; no 1-minute bars: {' '.join(missing) or '-'}\n")
    log.info("intraday panel: %d symbols, %d without bars", len(days), len(missing))
    return r


def load(data_dir: Path | str, symbol: str, minutes: int = 5) -> pd.DataFrame:
    return pd.read_parquet(root(data_dir) / f"{minutes}Min" / f"{symbol}.parquet")


def load_wide(data_dir: Path | str, column: str, symbols: list[str], minutes: int = 5,
              dtype: str = "float32") -> pd.DataFrame:
    """(date, slot) x symbol matrix of one column; NaN where a symbol had no trade in the slot."""
    cols = {}
    for s in symbols:
        f = root(data_dir) / f"{minutes}Min" / f"{s}.parquet"
        if f.exists():
            d = pd.read_parquet(f, columns=["date", "slot", column])
            cols[s] = d.set_index(["date", "slot"])[column].astype(dtype)
    return pd.DataFrame(cols).sort_index()
