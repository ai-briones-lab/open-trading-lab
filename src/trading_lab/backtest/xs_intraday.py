"""Cross-sectional intraday portfolios on the S&P 500 (long top decile, short bottom decile).

Data model
----------
:func:`build_cache` turns the regular-session 5-minute bars (``intraday_panel``) into three
dense float32 arrays of shape (days, 78 slots, symbols), stored as ``.npy`` files under
``<data>/derived/intraday/xs/`` and opened as memory maps:

``open``    the bar's open; NaN where the slot had no trade (nothing can fill there).
``xclose``  the price an exit "at the close of slot b" gets: the bar's close if the bar
            exists, else the open of the next existing bar of the same session, else the
            last close of the session (a stale price, only when nothing traded after b).
``pclose``  the last close at or before slot b in the same session (NaN before the first
            trade); used for signals, never for fills.

On early-close days (13:00) every slot from 42 on is blanked before the three are derived,
so a 30-minute period that starts after 12:55 is not traded there and a hold "to the close"
exits at the 12:55 bar.

:func:`daily_maps` gives, per (day, symbol), the universe flag (``in_index`` of the daily
S&P 500 panel) and the adjustment factor ``adj_close / close``; multiply raw prices of a
day by that day's factor before taking a return across a night (splits, dividends). When
two companies of the panel carry the same ticker on a day, the one whose close is nearest
to the intraday close of that ticker is taken (the intraday files are per ticker).

Portfolio model (:func:`simulate`)
----------------------------------
A strategy is a sequence of periods p. For each: a score per symbol (known at the decision
time, before the entry), an entry price (NaN = not tradable: no bar at the entry slot), an
exit price, and the universe flag. Among eligible symbols (in universe, finite score, finite
entry and exit price) the top ``frac`` by score are held long and the bottom ``frac`` short,
each leg equal weight with total weight 1 (so +1 long, -1 short, dollar neutral). A leg needs
at least ``min_names`` eligible stocks, else the period is flat.

Returns: ``exit / entry - 1`` per stock. ``ls = long - short`` is the return per period on 1
dollar long and 1 dollar short.

Netting: if period p starts where period p-1 ended (``contiguous[p]``, same session, entry
bar right after the exit bar) a stock that stays in the same leg is not traded; its return in
p is then measured from the previous exit price (it really was held across the boundary),
and only the weight changes are traded. Turnover of period p = trades at its start
(sum |w_p - w_{p-1}| if contiguous, else sum |w_p|) + trades at its end if the next period
is not contiguous (sum |w_p|). Without any netting a period trades 4 (in and out of both
legs). Cost of a period = cost per side x turnover, so the break-even cost per side is
gross / turnover.

The legs are also measured against the equal-weight return of all eligible stocks of the
period (``univ``): long leg ``long - univ``, short leg ``univ - short``.
"""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path

import numpy as np
import pandas as pd

from .. import intraday_panel
from .intraday import early_close_days

NSLOT = 78
EARLY_SLOTS = 42
DEV = ("2016-01-01", "2022-12-31")
HOLDOUT_START = "2023-01-01"
COSTS = (0.0, 1.0, 2.0, 5.0)
TRADING_DAYS = 252


# --- price derivation (pure) -------------------------------------------------------

def _ffill_axis1(a: np.ndarray) -> np.ndarray:
    """Forward fill NaN along axis 1 of a (days, slots, n) array, within each day."""
    out = a.copy()
    for j in range(1, out.shape[1]):
        m = np.isnan(out[:, j])
        out[:, j][m] = out[:, j - 1][m]
    return out


def _bfill_axis1(a: np.ndarray) -> np.ndarray:
    out = a.copy()
    for j in range(out.shape[1] - 2, -1, -1):
        m = np.isnan(out[:, j])
        out[:, j][m] = out[:, j + 1][m]
    return out


def derive_prices(open_: np.ndarray, close: np.ndarray) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    """(open, close) with NaN for missing bars -> (open, xclose, pclose), see module doc."""
    pclose = _ffill_axis1(close)
    nxt_open = np.full_like(open_, np.nan)
    nxt_open[:, :-1] = _bfill_axis1(open_)[:, 1:]
    xclose = np.where(np.isnan(close), nxt_open, close)
    xclose = np.where(np.isnan(xclose), pclose, xclose)
    return open_, xclose.astype(open_.dtype), pclose.astype(open_.dtype)


# --- cache -------------------------------------------------------------------------

def cache_root(data_dir: Path | str) -> Path:
    return intraday_panel.root(data_dir) / "xs"


def build_cache(data_dir: Path | str, chunk: int = 48) -> Path:
    data_dir = Path(data_dir)
    out = cache_root(data_dir)
    out.mkdir(parents=True, exist_ok=True)
    rth = pd.read_parquet(intraday_panel.root(data_dir) / "daily_rth.parquet", columns=["symbol", "date"])
    dates = pd.DatetimeIndex(np.sort(rth["date"].unique()))
    files = sorted((intraday_panel.root(data_dir) / "5Min").glob("*.parquet"))
    symbols = [f.stem for f in files]
    D, N = len(dates), len(symbols)
    early = np.isin(dates, pd.DatetimeIndex(sorted(early_close_days(data_dir))))
    mm = {k: np.lib.format.open_memmap(out / f"{k}.npy", "w+", np.float32, (D, NSLOT, N))
          for k in ("open", "xclose", "pclose")}
    for s0 in range(0, N, chunk):
        syms = symbols[s0:s0 + chunk]
        o = np.full((D, NSLOT, len(syms)), np.nan, np.float32)
        c = np.full_like(o, np.nan)
        for j, s in enumerate(syms):
            d = intraday_panel.load(data_dir, s)
            di = dates.get_indexer(d["date"])
            o[di, d["slot"].to_numpy(), j] = d["open"].to_numpy()
            c[di, d["slot"].to_numpy(), j] = d["close"].to_numpy()
        o[early, EARLY_SLOTS:] = np.nan
        c[early, EARLY_SLOTS:] = np.nan
        o, x, p = derive_prices(o, c)
        mm["open"][:, :, s0:s0 + len(syms)] = o
        mm["xclose"][:, :, s0:s0 + len(syms)] = x
        mm["pclose"][:, :, s0:s0 + len(syms)] = p
    for a in mm.values():
        a.flush()
    np.save(out / "dates.npy", dates.values.astype("datetime64[ns]"))
    (out / "symbols.json").write_text(json.dumps(symbols))
    np.save(out / "early.npy", early)
    return out


@dataclass
class Cache:
    dates: pd.DatetimeIndex
    symbols: list[str]
    early: np.ndarray
    open: np.ndarray
    xclose: np.ndarray
    pclose: np.ndarray


def load_cache(data_dir: Path | str) -> Cache:
    r = cache_root(data_dir)
    arr = {k: np.load(r / f"{k}.npy", mmap_mode="r") for k in ("open", "xclose", "pclose")}
    return Cache(pd.DatetimeIndex(np.load(r / "dates.npy")), json.loads((r / "symbols.json").read_text()),
                 np.load(r / "early.npy"), **arr)


def daily_maps(data_dir: Path | str, dates: pd.DatetimeIndex, symbols: list[str],
               panel: pd.DataFrame | None = None, max_gap: float = 0.10):
    """(universe bool (D, N), adjustment factor (D, N), resolved ambiguous rows, ok (D, N)).

    ``ok`` is False where the intraday bars disagree with the daily panel: the last
    regular-session close and the panel's close differ by more than ``max_gap`` in log terms
    (the intraday file then holds another security's prints, e.g. PARA on some 2024-2025 days,
    or an unadjusted corporate action, e.g. DD 2019-05-31)."""
    if panel is None:
        from .engine import load_panel
        panel = load_panel("sp500")
    p = panel.loc[panel["symbol"].isin(symbols), ["date", "sid", "symbol", "close", "adj_close", "in_index"]]
    rth = pd.read_parquet(intraday_panel.root(data_dir) / "daily_rth.parquet", columns=["symbol", "date", "close"])
    p = p.merge(rth.rename(columns={"close": "rth_close"}), on=["symbol", "date"], how="left")
    p["gap"] = np.abs(np.log(p["close"] / p["rth_close"])).fillna(np.inf)
    dup = p.duplicated(["symbol", "date"], keep=False)
    resolved = p[dup].sort_values("gap").drop_duplicates(["symbol", "date"])
    p = pd.concat([p[~dup], resolved])
    di = dates.get_indexer(p["date"])
    si = pd.Index(symbols).get_indexer(p["symbol"])
    ok = (di >= 0) & (si >= 0)
    U = np.zeros((len(dates), len(symbols)), bool)
    A = np.full((len(dates), len(symbols)), np.nan, np.float64)
    U[di[ok], si[ok]] = p["in_index"].to_numpy()[ok]
    A[di[ok], si[ok]] = (p["adj_close"] / p["close"]).to_numpy()[ok]
    good = np.zeros((len(dates), len(symbols)), bool)
    good[di[ok], si[ok]] = (p["gap"] <= max_gap).to_numpy()[ok]
    return U, A, resolved.groupby(["symbol", "sid"]).size().rename("days").reset_index(), good


def spike_days(open_: np.ndarray, pclose: np.ndarray, threshold: float = 0.10) -> np.ndarray:
    """(days, N) True where some 5-minute close-to-close return beyond ``threshold`` is
    followed by one beyond it in the other direction: a print far off the market that comes
    straight back (bad prints, e.g. JWN 2018-03-26 alternating between 47 and 64). Such a
    (day, stock) is taken out of the universe for the whole day. Arrays (days, slots, N)."""
    base = np.concatenate([open_[:, :1], pclose[:, :-1]], axis=1)
    with np.errstate(invalid="ignore", divide="ignore"):
        r = np.nan_to_num(pclose / base - 1)
    a, b = r[:, :-1], r[:, 1:]
    return ((np.abs(a) > threshold) & (np.abs(b) > threshold) & (np.sign(a) != np.sign(b))).any(axis=1)


# --- portfolio simulation (pure) ---------------------------------------------------

def decile_weights(score: np.ndarray, eligible: np.ndarray, frac: float = 0.1,
                   min_names: int = 5) -> np.ndarray:
    """(P, N) weights: +1/n on the top ``frac`` of eligible scores, -1/n on the bottom."""
    s = np.where(eligible, score, np.nan).astype(np.float64)
    n = eligible.sum(1)
    k = np.floor(n * frac).astype(int)
    # rank within row: ties broken by column order (deterministic)
    order = np.argsort(np.where(np.isnan(s), np.inf, s), axis=1, kind="stable")
    ranks = np.empty_like(order)
    rows = np.arange(s.shape[0])[:, None]
    ranks[rows, order] = np.arange(s.shape[1])[None, :]
    ok = k >= min_names
    low = (ranks < k[:, None]) & ok[:, None]
    high = (ranks >= (n - k)[:, None]) & (ranks < n[:, None]) & ok[:, None]
    kk = np.maximum(k, 1)[:, None].astype(np.float64)
    return np.where(high, 1.0 / kk, np.where(low, -1.0 / kk, 0.0))


@dataclass
class SimResult:
    day: np.ndarray        # (P,) day index of the period
    tag: np.ndarray        # (P,) label of the period within the day (e.g. entry slot)
    ls: np.ndarray         # (P,) long - short return, with netting basis (what the book earns)
    ls_clean: np.ndarray   # (P,) long - short, every stock measured from its entry price
    long: np.ndarray
    short: np.ndarray
    univ: np.ndarray
    turnover: np.ndarray   # (P,) both legs, per side, in units of one leg's capital
    to_long: np.ndarray
    to_short: np.ndarray
    n_long: np.ndarray


def simulate(score, entry, exit_, universe, contiguous, day, tag=None, frac: float = 0.1,
             min_names: int = 5) -> SimResult:
    """Long top / short bottom ``frac`` of ``score`` per period; see the module doc.

    score, entry, exit_, universe: (P, N); contiguous, day, tag: (P,). Periods must be in
    time order. Prices are on one basis (apply the adjustment factor across nights).
    """
    score = np.asarray(score, np.float64)
    entry = np.asarray(entry, np.float64)
    exit_ = np.asarray(exit_, np.float64)
    contiguous = np.asarray(contiguous, bool).copy()
    contiguous[0] = False
    with np.errstate(invalid="ignore", divide="ignore"):
        r = exit_ / entry - 1.0
    eligible = universe & np.isfinite(score) & np.isfinite(r)
    w = decile_weights(score, eligible, frac, min_names)
    P = len(w)
    r0 = np.where(eligible, r, 0.0)
    univ = np.where(eligible.sum(1) > 0, r0.sum(1) / np.maximum(eligible.sum(1), 1), np.nan)

    # netting basis: stock in the same leg as in the previous contiguous period
    wprev = np.zeros_like(w)
    wprev[1:] = w[:-1]
    xprev = np.full_like(exit_, np.nan)
    xprev[1:] = exit_[:-1]
    kept = contiguous[:, None] & (np.sign(w) == np.sign(wprev)) & (w != 0) & np.isfinite(xprev)
    with np.errstate(invalid="ignore", divide="ignore"):
        r_held = np.where(kept, exit_ / xprev - 1.0, r0)
    r_held = np.where(w != 0, r_held, 0.0)

    wl, ws = np.clip(w, 0, None), np.clip(-w, 0, None)
    long_ = (wl * r_held).sum(1)
    short = (ws * r_held).sum(1)
    long_c = (wl * r0).sum(1)
    short_c = (ws * r0).sum(1)

    def turnover(x):
        xp = np.zeros_like(x)
        xp[1:] = x[:-1]
        start = np.where(contiguous, np.abs(x - xp).sum(1), np.abs(x).sum(1))
        nxt_contig = np.zeros(P, bool)
        nxt_contig[:-1] = contiguous[1:]
        end = np.where(nxt_contig, 0.0, np.abs(x).sum(1))
        return start + end

    tl, ts = turnover(wl), turnover(ws)
    return SimResult(day=np.asarray(day), tag=np.asarray(tag if tag is not None else np.zeros(P)),
                     ls=long_ - short, ls_clean=long_c - short_c, long=long_, short=short, univ=univ,
                     turnover=tl + ts, to_long=tl, to_short=ts, n_long=(w > 0).sum(1))


def concat(results: list[SimResult]) -> SimResult:
    return SimResult(**{f: np.concatenate([getattr(r, f) for r in results]) for f in SimResult.__dataclass_fields__})


# --- statistics --------------------------------------------------------------------

def _daily(values: np.ndarray, day: np.ndarray, ndays: int) -> np.ndarray:
    return np.bincount(day, weights=np.nan_to_num(values), minlength=ndays)


def stats(res: SimResult, dates: pd.DatetimeIndex, start: str, end: str | None = None,
          costs=COSTS) -> dict:
    """Headline numbers of one span. Per-period means are over traded periods; Sharpe and
    annual return come from daily sums of period returns (one book traded all day)."""
    dsel = (dates >= pd.Timestamp(start)) & ((dates <= pd.Timestamp(end)) if end else True)
    days_in = np.flatnonzero(dsel)
    traded = (res.n_long > 0) & np.isin(res.day, days_in)
    d = res.day[traded]
    D = len(dates)
    active = np.zeros(D, bool)
    active[d] = True
    active &= dsel
    nd = active.sum()

    def ann(x_period):
        x = _daily(x_period[traded], d, D)[active]
        m, s = x.mean(), x.std(ddof=1)
        return dict(sharpe=m / s * np.sqrt(TRADING_DAYS) if s > 0 else np.nan, annual=m * TRADING_DAYS,
                    t=m / s * np.sqrt(len(x)) if s > 0 else np.nan)

    out = dict(days=int(nd), periods_per_day=traded.sum() / max(nd, 1),
               gross_bp=res.ls[traded].mean() * 1e4, clean_bp=res.ls_clean[traded].mean() * 1e4,
               t=ann(res.ls)["t"], turnover=res.turnover[traded].mean(),
               n_leg=res.n_long[traded].mean())
    out["breakeven_bp"] = out["gross_bp"] / out["turnover"]
    for c in costs:
        a = ann(res.ls - c * 1e-4 * res.turnover)
        out[f"sharpe_{c:g}"], out[f"annual_{c:g}"] = a["sharpe"], a["annual"]
    lx = res.long - res.univ
    sx = res.univ - res.short
    out["long_bp"], out["long_t"] = lx[traded].mean() * 1e4, ann(lx)["t"]
    out["short_bp"], out["short_t"] = sx[traded].mean() * 1e4, ann(sx)["t"]
    out["long_turnover"], out["short_turnover"] = res.to_long[traded].mean(), res.to_short[traded].mean()
    for c in costs:
        out[f"long_sharpe_{c:g}"] = ann(lx - c * 1e-4 * res.to_long)["sharpe"]
        out[f"short_sharpe_{c:g}"] = ann(sx - c * 1e-4 * res.to_short)["sharpe"]
    return out


def by_tag(res: SimResult, dates: pd.DatetimeIndex, start: str, end: str | None = None) -> pd.DataFrame:
    dsel = (dates >= pd.Timestamp(start)) & ((dates <= pd.Timestamp(end)) if end else True)
    traded = (res.n_long > 0) & dsel[res.day]
    df = pd.DataFrame({"tag": res.tag[traded], "ls": res.ls[traded] * 1e4,
                       "long": (res.long - res.univ)[traded] * 1e4, "short": (res.univ - res.short)[traded] * 1e4,
                       "turnover": res.turnover[traded]})
    g = df.groupby("tag")
    out = g.mean()
    out["t"] = g["ls"].mean() / g["ls"].std() * np.sqrt(g.size())
    out["n"] = g.size()
    return out


def daily_series(res: SimResult, dates: pd.DatetimeIndex, cost_bp: float = 0.0) -> pd.Series:
    traded = res.n_long > 0
    x = res.ls - cost_bp * 1e-4 * res.turnover
    return pd.Series(_daily(x[traded], res.day[traded], len(dates)), index=dates)
