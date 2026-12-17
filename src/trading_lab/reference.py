"""Security table: one row per company-period (listing) found in the whole-market daily bars.

Written to `<data>/reference/securities.parquet` by `build_securities(data_dir)` (offline, about a
minute; rerun it whenever the daily bars or corporate actions change).

Columns:
    sid            the ticker, or `TICKER@YYYY` (year of the first bar) for each listing of a ticker that
                   carried two companies between 2016 and now; the same naming as `panel.assign_sids`
    symbol         the ticker as Alpaca serves its bars
    first_date, last_date, n_bars   New York session dates of the first and last daily bar, number of bars
    names          names seen in Alpaca's asset list (`TICKER` for the latest listing, `TICKER_DELISTED`
                   for an earlier one), joined with " | "
    cusips         CUSIPs the corporate actions give for the ticker during the listing, comma separated
    exchange, asset_status   from the asset list (latest listing only)
    ending         listed | cash_merger | stock_merger | renamed | worthless | to_otc_or_unknown
    end_date       date of the corporate action used as evidence (NaT for listed / to_otc_or_unknown)
    end_action_type, end_action_id   that corporate action
    successor      acquirer (mergers) or new symbol (renamed)
    rate           cash per share (cash_merger), acquirer shares per share (stock_merger)
    cash_rate      cash per share paid alongside the shares (stock and cash mergers)

A listing is `listed` when its last bar is within `LISTED_WITHIN` sessions of the last session in the data.
Otherwise the nearest corporate action that ends the ticker decides (see `ENDING_RULES`); with none the
ending is `to_otc_or_unknown`: we have no exit price for it. Alpaca's corporate actions start in 2019-2020
(mergers, name changes) and 2023 (worthless removals), so earlier endings are mostly unknown.

Reused tickers: a gap of more than `GAP_SESSIONS` sessions in a ticker's bars starts a new listing when the
corporate actions show another company: an action that ends the ticker (merger, rename, worthless,
redemption) or gives it to another company (rename to it, unit split, spin-off) between the two bars, or
CUSIPs of different issuers (first 6 characters) before and after; or, without such evidence (the
corporate actions start in 2019-2020), a gap of more than `LONG_GAP_SESSIONS` sessions (Dow Chemical ->
Dow Inc., Sanchez Energy -> SharkNinja, Chesapeake's bankruptcy under EXE). Shorter gaps without evidence
(halts, thinly traded funds) stay one listing. Every gap is listed in `reference/securities_gaps.csv`.

Bars with zero volume are left out everywhere: Alpaca fills the gaps of a symbol's history with them
(close repeated, no trades), which would hide every gap.

A listing still unexplained whose last bar (date, close, volume) is also a bar of another symbol that trades
on is `renamed` to it (`end_action_type` = `same_bars`): Alpaca serves a company's whole history under its
current ticker, so the old ticker's bars reappear there (FB in META, Q in IQV). For the same reason the
history before a rename is in the daily bars twice, under the old and the new ticker.
"""

from __future__ import annotations

import logging
from pathlib import Path

import numpy as np
import pandas as pd

from .bars import NY
from .market import LISTED_SYMBOL, daily_groups, load_corporate_actions

log = logging.getLogger(__name__)

GAP_SESSIONS = 40           # as panel.GAP_SESSIONS
SAME_LISTING_GAPS = {"SMCI"}  # as panel.SAME_LISTING_GAPS
LONG_GAP_SESSIONS = 120     # a gap this long starts a new listing even without corporate-action evidence
LISTED_WITHIN = 10          # sessions before the data end

ENDINGS = ["listed", "cash_merger", "stock_merger", "renamed", "worthless", "to_otc_or_unknown"]

# How a corporate action ends a ticker: ending, days before / after the last bar in which it is accepted,
# priority on equal distance (lower wins).
ENDING_RULES = {
    "cash_mergers": ("cash_merger", 10, 90, 0),
    "stock_mergers": ("stock_merger", 10, 90, 0),
    "stock_and_cash_mergers": ("stock_merger", 10, 90, 0),
    "name_changes": ("renamed", 10, 45, 1),
    "unit_splits": ("renamed", 10, 45, 1),
    "reverse_splits": ("renamed", 10, 45, 1),   # only those that change the symbol
    "forward_splits": ("renamed", 10, 45, 1),
    "redemptions": ("cash_merger", 10, 180, 2),
    "worthless_removals": ("worthless", 10, 1100, 3),
}

COLUMNS = ["sid", "symbol", "first_date", "last_date", "n_bars", "names", "cusips", "exchange", "asset_status",
           "ending", "end_date", "end_action_type", "end_action_id", "successor", "rate", "cash_rate"]


def _action_date(ca: pd.DataFrame) -> pd.Series:
    d = pd.Series(pd.NaT, index=ca.index, dtype="datetime64[ns]")
    for col in ("effective_date", "process_date", "ex_date"):
        if col in ca.columns:
            d = d.fillna(pd.to_datetime(ca[col], errors="coerce"))
    return d


def ending_actions(ca: pd.DataFrame) -> pd.DataFrame:
    """Corporate actions that end a ticker: (symbol, cusip, date, type, id, ending, successor, rate, cash_rate,
    before, after, priority). The symbol is the one that stops trading."""
    if ca.empty:
        return pd.DataFrame(columns=["symbol", "cusip", "date", "type", "id", "ending", "successor", "rate",
                                     "cash_rate", "before", "after", "priority"])
    ca = ca.copy()
    ca["date"] = _action_date(ca)
    g = lambda c: ca[c] if c in ca.columns else pd.Series(np.nan, index=ca.index)  # noqa: E731
    out = []
    for kind, (ending, before, after, prio) in ENDING_RULES.items():
        x = ca[ca["type"] == kind]
        if x.empty:
            continue
        gx = lambda c: g(c).loc[x.index]  # noqa: E731
        if kind in ("cash_mergers", "stock_mergers", "stock_and_cash_mergers"):
            sym, cusip, succ = gx("acquiree_symbol"), gx("acquiree_cusip"), gx("acquirer_symbol")
            if kind == "cash_mergers":
                rate, cash = pd.to_numeric(gx("rate"), errors="coerce"), np.nan
            else:
                rate = pd.to_numeric(gx("acquirer_rate"), errors="coerce") / pd.to_numeric(
                    gx("acquiree_rate"), errors="coerce").replace(0, np.nan)
                cash = pd.to_numeric(gx("cash_rate"), errors="coerce") if kind == "stock_and_cash_mergers" else np.nan
        elif kind in ("name_changes", "unit_splits"):
            sym, cusip, succ, rate, cash = gx("old_symbol"), gx("old_cusip"), gx("new_symbol"), np.nan, np.nan
        elif kind in ("reverse_splits", "forward_splits"):
            new = gx("new_symbol")
            keep = new.notna() & (new.astype(str) != "") & (new != gx("symbol"))
            x = x[keep]
            sym, cusip, succ, rate, cash = (g("symbol").loc[x.index], g("old_cusip").loc[x.index],
                                            g("new_symbol").loc[x.index], np.nan, np.nan)
        else:  # redemptions, worthless_removals
            sym, cusip, succ = gx("symbol"), gx("cusip"), np.nan
            rate = pd.to_numeric(gx("rate"), errors="coerce") if kind == "redemptions" else np.nan
            cash = np.nan
        out.append(pd.DataFrame({"symbol": sym, "cusip": cusip, "date": x["date"], "type": kind, "id": x["id"],
                                 "ending": ending, "successor": succ, "rate": rate, "cash_rate": cash,
                                 "before": before, "after": after, "priority": prio}))
    e = pd.concat(out, ignore_index=True)
    e = e[e["date"].notna()]
    e["symbol"] = e["symbol"].fillna("").astype(str)
    e["cusip"] = e["cusip"].fillna("").astype(str)
    e["successor"] = e["successor"].where(e["successor"].notna() & (e["successor"] != ""), None)
    return e.reset_index(drop=True)


def starting_actions(ca: pd.DataFrame) -> pd.DataFrame:
    """(symbol, date): a ticker given to a company by a rename, a unit split or a spin-off."""
    if ca.empty:
        return pd.DataFrame(columns=["symbol", "date"])
    ca = ca.copy()
    ca["date"] = _action_date(ca)
    x = ca[ca["type"].isin(["name_changes", "unit_splits", "spin_offs"])]
    sym = x["new_symbol"].dropna().astype(str).str.removesuffix(".WI")
    return pd.DataFrame({"symbol": sym, "date": x.loc[sym.index, "date"]}).dropna()


def cusip_mentions(ca: pd.DataFrame) -> pd.DataFrame:
    """(symbol, cusip, date) for every symbol / CUSIP pair the corporate actions name."""
    if ca.empty:
        return pd.DataFrame(columns=["symbol", "cusip", "date"])
    date = _action_date(ca)
    parts = []
    for s_col, c_col in [("symbol", "cusip"), ("old_symbol", "old_cusip"), ("new_symbol", "new_cusip"),
                         ("acquiree_symbol", "acquiree_cusip"), ("acquirer_symbol", "acquirer_cusip"),
                         ("source_symbol", "source_cusip"), ("alternate_symbol", "alternate_cusip")]:
        if s_col in ca.columns and c_col in ca.columns:
            parts.append(pd.DataFrame({"symbol": ca[s_col], "cusip": ca[c_col], "date": date}))
    m = pd.concat(parts, ignore_index=True).dropna()
    m = m[(m["cusip"].astype(str).str.len() == 9) & m["symbol"].astype(str).map(lambda s: bool(LISTED_SYMBOL.fullmatch(s)))]
    return m.drop_duplicates().reset_index(drop=True)


def _segments(code: np.ndarray, pos: np.ndarray, gap_sessions: int) -> tuple[np.ndarray, np.ndarray]:
    """Start and end row of each run of a symbol's bars (rows sorted by code, session position `pos`)
    without a gap longer than `gap_sessions` sessions."""
    new_sym = np.r_[True, code[1:] != code[:-1]]
    gap = np.r_[0, np.diff(pos)]
    starts = np.flatnonzero(new_sym | (gap > gap_sessions))
    return starts, np.r_[starts[1:], len(code)] - 1


def _bar_groups(data_dir: Path, bars: pd.DataFrame | None):
    """Traded daily bars (symbol, date as New York session, close, volume), one batch of symbols at a time."""
    if bars is not None:
        b = bars[bars["volume"] > 0]
        yield pd.DataFrame({"symbol": b["symbol"].astype(str).to_numpy(),
                            "date": pd.to_datetime(b["date"]).to_numpy().astype("datetime64[ns]"),
                            "close": b["close"].to_numpy(), "volume": b["volume"].to_numpy()})
        return
    for g in daily_groups(data_dir, columns=["symbol", "timestamp", "close", "volume"], traded_only=True):
        g["date"] = g.pop("timestamp").dt.tz_convert(NY).dt.tz_localize(None).dt.normalize().astype("datetime64[ns]")
        g["symbol"] = g["symbol"].astype(str)
        yield g


def _runs(data_dir: Path, bars: pd.DataFrame | None, gap_sessions: int) -> tuple[pd.DataFrame, np.ndarray]:
    """(runs of bars: symbol, first, last, n, last_close, last_volume; the session calendar)."""
    sessions = np.unique(np.concatenate([np.unique(g["date"].to_numpy()) for g in _bar_groups(data_dir, bars)]))
    out = []
    for g in _bar_groups(data_dir, bars):
        g = g.sort_values(["symbol", "date"]).drop_duplicates(["symbol", "date"])
        sym = g["symbol"].to_numpy()
        code = np.r_[0, np.cumsum(sym[1:] != sym[:-1])]
        date = g["date"].to_numpy()
        st, en = _segments(code, np.searchsorted(sessions, date), gap_sessions)
        out.append(pd.DataFrame({"symbol": sym[st], "first": date[st], "last": date[en], "n": en - st + 1,
                                 "last_close": g["close"].to_numpy()[en], "last_volume": g["volume"].to_numpy()[en]}))
    seg = pd.concat(out, ignore_index=True).sort_values(["symbol", "first"], ignore_index=True)
    return seg, sessions


def _real_break(prev: pd.Series, nxt: pd.Series, ends: pd.DataFrame, starts: pd.DataFrame,
                cus: pd.DataFrame) -> str | None:
    """Evidence that the listing after a gap is another company, or None."""
    lo, hi = prev["last"] - pd.Timedelta(days=5), nxt["first"] + pd.Timedelta(days=5)
    e = ends[(ends["date"] >= lo) & (ends["date"] <= hi)]
    if len(e):
        return f"ending:{e.iloc[0]['type']}"
    st = starts[(starts["date"] > prev["last"]) & (starts["date"] <= hi)]
    if len(st):
        return "new symbol given"
    before = cus[(cus["date"] >= prev["first"] - pd.Timedelta(days=30)) & (cus["date"] <= prev["last"] + pd.Timedelta(days=5))]
    after = cus[(cus["date"] >= nxt["first"] - pd.Timedelta(days=5)) & (cus["date"] <= nxt["last"] + pd.Timedelta(days=30))]
    b6, a6 = set(before["cusip"].str[:6]), set(after["cusip"].str[:6])
    if b6 and a6 and not (b6 & a6):
        return "cusip issuer changed"
    return None


def classify_endings(sec: pd.DataFrame, ends: pd.DataFrame, data_end: pd.Timestamp,
                     sessions: np.ndarray, listed_within: int = LISTED_WITHIN) -> pd.DataFrame:
    """Fill ending columns of `sec` (one row per listing with symbol, last_date, cusips)."""
    sec = sec.copy()
    for c in ("end_action_type", "end_action_id", "successor"):
        sec[c] = None
    sec["end_date"] = pd.NaT
    sec["rate"] = np.nan
    sec["cash_rate"] = np.nan
    i_end = np.searchsorted(sessions, np.datetime64(data_end))
    last_pos = np.searchsorted(sessions, sec["last_date"].to_numpy().astype("datetime64[ns]"))
    listed = (i_end - last_pos) <= listed_within
    sec["ending"] = np.where(listed, "listed", "to_otc_or_unknown")

    by_sym = {k: v for k, v in ends.groupby("symbol")} if len(ends) else {}
    by_cusip = {k: v for k, v in ends[ends["type"] == "worthless_removals"].groupby("cusip")} if len(ends) else {}
    for i in np.flatnonzero(~listed):
        row = sec.iloc[i]
        cand = [by_sym.get(row["symbol"])]
        for c in str(row.get("cusips") or "").split(","):
            if c and c in by_cusip:
                cand.append(by_cusip[c])
        cand = [c for c in cand if c is not None]
        if not cand:
            continue
        c = pd.concat(cand).drop_duplicates("id")
        delta = (c["date"] - row["last_date"]).dt.days
        ok = (delta >= -c["before"]) & (delta <= c["after"])
        c = c[ok].assign(dist=delta[ok].abs())
        if c.empty:
            continue
        best = c.sort_values(["dist", "priority"]).iloc[0]
        j = sec.index[i]
        sec.loc[j, ["ending", "end_date", "end_action_type", "end_action_id", "successor", "rate", "cash_rate"]] = [
            best["ending"], best["date"], best["type"], best["id"], best["successor"], best["rate"], best["cash_rate"]]
    return sec


def match_successors(sec: pd.DataFrame, data_dir: Path, bars: pd.DataFrame | None) -> pd.DataFrame:
    """`renamed` for a listing still `to_otc_or_unknown` whose last bar (date, close, volume) is also a bar of
    another symbol that trades on afterwards: Alpaca serves a company's whole history under its current
    ticker, so the old ticker's bars reappear there (FB in META). Evidence type `same_bars`."""
    unk = sec[sec["ending"] == "to_otc_or_unknown"]
    if unk.empty:
        return sec
    keys = pd.DataFrame({"i": unk.index, "old": unk["symbol"].to_numpy(), "date": unk["last_date"].to_numpy(),
                         "close": unk["last_close"].to_numpy(), "volume": unk["last_volume"].to_numpy()})
    dates = set(keys["date"])
    hits = []
    for g in _bar_groups(data_dir, bars):
        g = g[g["date"].isin(dates)]
        if len(g):
            hits.append(g.merge(keys, on=["date", "close", "volume"]))
    same = pd.concat(hits, ignore_index=True)
    same = same[same["symbol"] != same["old"]]
    span = sec[["symbol", "first_date", "last_date"]]
    same = same.merge(span, on="symbol")
    same = same[(same["first_date"] <= same["date"]) & (same["last_date"] > same["date"] + pd.Timedelta(days=5))]
    if same.empty:
        return sec
    best = same.sort_values(["i", "last_date"]).groupby("i").tail(1)
    sec = sec.copy()
    sec.loc[best["i"], "ending"] = "renamed"
    sec.loc[best["i"], "end_action_type"] = "same_bars"
    sec.loc[best["i"], "successor"] = best["symbol"].to_numpy()
    return sec


def build_securities(data_dir: Path, out: Path | None = None, gap_sessions: int = GAP_SESSIONS,
                     long_gap_sessions: int = LONG_GAP_SESSIONS,
                     same_listing: set[str] = SAME_LISTING_GAPS, listed_within: int = LISTED_WITHIN,
                     bars: pd.DataFrame | None = None, ca: pd.DataFrame | None = None,
                     assets: pd.DataFrame | None = None) -> pd.DataFrame:
    """Build (and, unless `bars` is given for a test, write) the security table."""
    data_dir = Path(data_dir)
    write = bars is None or out is not None
    if ca is None:
        ca = load_corporate_actions(data_dir)
    if assets is None:
        f = data_dir / "alpaca" / "assets.parquet"
        assets = pd.read_parquet(f, columns=["symbol", "name", "exchange", "status"]) if f.exists() else \
            pd.DataFrame(columns=["symbol", "name", "exchange", "status"])
    ends = ending_actions(ca)
    starts = starting_actions(ca)
    cus = cusip_mentions(ca)
    seg, sessions = _runs(data_dir, bars, gap_sessions)
    data_end = pd.Timestamp(sessions[-1])
    log.info("securities: %d symbols, %d runs of bars, data end %s", seg["symbol"].nunique(), len(seg), data_end.date())

    # Merge the runs of a symbol whose gap shows no change of company.
    ends_by = {k: v for k, v in ends.groupby("symbol")}
    starts_by = {k: v for k, v in starts.groupby("symbol")}
    cus_by = {k: v for k, v in cus.groupby("symbol")}
    empty_e, empty_s, empty_c = ends.iloc[:0], starts.iloc[:0], cus.iloc[:0]
    multi = seg["symbol"].duplicated(keep=False)
    listing = np.arange(len(seg))
    kept_gaps, reused = [], []
    for sym, g in seg[multi].groupby("symbol", sort=False):
        idx = g.index.to_list()
        for a, b in zip(idx[:-1], idx[1:]):
            why = None if sym in same_listing else _real_break(
                seg.loc[a], seg.loc[b], ends_by.get(sym, empty_e), starts_by.get(sym, empty_s), cus_by.get(sym, empty_c))
            n_gap = int(np.searchsorted(sessions, seg.loc[b, "first"].to_datetime64())
                        - np.searchsorted(sessions, seg.loc[a, "last"].to_datetime64())) - 1
            if why is None and sym not in same_listing and n_gap > long_gap_sessions:
                why = f"gap of {n_gap} sessions"
            if why:
                reused.append({"symbol": sym, "gap_from": seg.loc[a, "last"], "gap_to": seg.loc[b, "first"], "evidence": why})
            else:
                listing[b] = listing[a]
                kept_gaps.append({"symbol": sym, "gap_from": seg.loc[a, "last"], "gap_to": seg.loc[b, "first"]})
    seg["listing"] = listing
    sec = seg.groupby("listing", sort=True).agg(symbol=("symbol", "first"), first_date=("first", "first"),
                                                last_date=("last", "last"), n_bars=("n", "sum"),
                                                last_close=("last_close", "last"),
                                                last_volume=("last_volume", "last")).reset_index(drop=True)
    nlist = sec.groupby("symbol")["symbol"].transform("size")
    sec["sid"] = np.where(nlist > 1, sec["symbol"] + "@" + sec["first_date"].dt.year.astype(str), sec["symbol"])
    dup = sec["sid"].duplicated(keep=False)
    if dup.any():  # two listings of one ticker starting in the same year: add the month
        sec.loc[dup, "sid"] = sec.loc[dup, "symbol"] + "@" + sec.loc[dup, "first_date"].dt.strftime("%Y-%m")
    log.info("securities: %d listings; %d reused-ticker gaps, %d long gaps kept as one listing",
             len(sec), len(reused), len(kept_gaps))
    for r in reused:
        log.info("reused ticker %s: no bars %s..%s (%s)", r["symbol"], r["gap_from"].date(), r["gap_to"].date(), r["evidence"])

    # CUSIPs seen during each listing.
    m = sec[["symbol", "first_date", "last_date"]].reset_index().merge(cus, on="symbol")
    m = m[(m["date"] >= m["first_date"] - pd.Timedelta(days=30)) & (m["date"] <= m["last_date"] + pd.Timedelta(days=90))]
    sec["cusips"] = m.groupby("index")["cusip"].agg(lambda s: ",".join(sorted(set(s)))).reindex(sec.index)

    # Names from the asset list: TICKER for the latest listing, TICKER_DELISTED for earlier ones.
    a = assets.drop_duplicates("symbol").set_index("symbol")
    latest = ~sec.duplicated("symbol", keep="last")
    key = np.where(latest, sec["symbol"], sec["symbol"] + "_DELISTED")
    sec["names"] = pd.Series(key, index=sec.index).map(a["name"]).replace("", None)
    sec["exchange"] = pd.Series(np.where(latest, sec["symbol"], None), index=sec.index).map(a["exchange"])
    sec["asset_status"] = pd.Series(np.where(latest, sec["symbol"], None), index=sec.index).map(a["status"])

    sec = classify_endings(sec, ends, data_end, sessions, listed_within)
    sec = match_successors(sec, data_dir, bars)
    sec["first_date"] = sec["first_date"].dt.date
    sec["last_date"] = sec["last_date"].dt.date
    sec["end_date"] = pd.to_datetime(sec["end_date"]).dt.date
    sec = sec[COLUMNS].sort_values(["symbol", "first_date"], ignore_index=True)
    if write:
        out = out or data_dir / "reference" / "securities.parquet"
        out.parent.mkdir(parents=True, exist_ok=True)
        tmp = out.parent / f".{out.name}.tmp"
        sec.to_parquet(tmp, index=False)
        tmp.replace(out)
        gaps = pd.DataFrame(reused + kept_gaps, columns=["symbol", "gap_from", "gap_to", "evidence"])
        gaps["split"] = gaps["evidence"].notna()
        gtmp = out.parent / ".gaps.csv.tmp"
        gaps.sort_values(["symbol", "gap_from"]).to_csv(gtmp, index=False)
        gtmp.replace(out.parent / "securities_gaps.csv")
        log.info("securities: wrote %s; endings %s", out, sec["ending"].value_counts().to_dict())
    return sec


def load_securities(data_dir: Path) -> pd.DataFrame:
    return pd.read_parquet(Path(data_dir) / "reference" / "securities.parquet")


def sid_of(df: pd.DataFrame, sec: pd.DataFrame, date_col: str = "date") -> pd.Series:
    """sid of each (symbol, date) row of `df`: the listing of that symbol whose bars span the date
    (or, between two listings, the earlier one); the symbol itself when the table has no row."""
    s = sec[["symbol", "sid", "first_date"]].copy()
    s["first_date"] = pd.to_datetime(s["first_date"]).astype("datetime64[ns]")
    left = pd.DataFrame({"symbol": df["symbol"].astype(str).to_numpy(),
                         "d": pd.to_datetime(df[date_col]).to_numpy().astype("datetime64[ns]"), "i": np.arange(len(df))})
    m = pd.merge_asof(left.sort_values("d"), s.sort_values("first_date"), left_on="d", right_on="first_date",
                      by="symbol", direction="backward")
    m = m.sort_values("i")
    out = m["sid"].where(m["sid"].notna(), m["symbol"])
    return pd.Series(out.to_numpy(), index=df.index, name="sid")
