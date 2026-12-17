"""Point-in-time fundamentals for S&P 500 members, from SEC XBRL company facts.

    external/sec_companyfacts/CIK##########.json.gz   input: every fact each company filed
    external/sp500_constituents/cik_map.parquet       membership ticker -> Alpaca symbol -> CIK
    derived/fundamentals/sp500.parquet                output: one row per (cik, period_end, form)
    derived/fundamentals/earnings_dates.parquet       8-K item 2.02 (results of operations) dates

Point in time: a row is the 10-Q/10-K that first reported a fiscal period, dated by its `filed`
date, and every value in the row is built only from facts filed on or before that date (the
earliest filing of each fact wins, so later restatements never replace a first-reported value).
A row filed on day t is usable from day t+1: `asof(table, date)` takes rows with filed < date.

Flow items (income and cash-flow statement) come as year-to-date figures in 10-Qs and as the
full year in 10-Ks. `<item>_q` is the single quarter (a 3-month fact when the filing has one,
else YTD minus the previous YTD of the same fiscal year, so Q4 = FY - 9 months) and
`<item>_ttm` the sum of the last four quarters (the 12-month figure itself on 10-K rows).
Balance-sheet items are the value at period_end. `<item>_tag` names the XBRL tag used: the first
tag of the item's list that the company reported for that period.
"""

from __future__ import annotations

import gzip
import json
import logging
import re
from pathlib import Path

import numpy as np
import pandas as pd

log = logging.getLogger(__name__)

# Ordered tag lists: the first tag with a value for the period is used.
FLOW_ITEMS: dict[str, list[str]] = {
    "revenue": ["Revenues", "RevenueFromContractWithCustomerExcludingAssessedTax",
                "RevenueFromContractWithCustomerIncludingAssessedTax", "SalesRevenueNet",
                "SalesRevenueGoodsNet", "SalesRevenueServicesNet", "RevenuesNetOfInterestExpense",
                "TotalRevenuesNetOfInterestExpense", "RegulatedAndUnregulatedOperatingRevenue",
                "ElectricUtilityRevenue", "RealEstateRevenueNet", "OperatingLeasesIncomeStatementLeaseRevenue",
                "InterestAndDividendIncomeOperating"],
    "gross_profit": ["GrossProfit"],
    # for gross profit = revenue - cost of revenue when GrossProfit is not tagged (most filers)
    "cost_of_revenue": ["CostOfRevenue", "CostOfGoodsAndServicesSold", "CostOfGoodsSold", "CostOfServices",
                        "CostOfGoodsAndServiceExcludingDepreciationDepletionAndAmortization",
                        "CostOfGoodsSoldExcludingDepreciationDepletionAndAmortization"],
    "operating_income": ["OperatingIncomeLoss"],
    "net_income": ["NetIncomeLoss", "NetIncomeLossAvailableToCommonStockholdersBasic", "ProfitLoss"],
    "operating_cash_flow": ["NetCashProvidedByUsedInOperatingActivities",
                            "NetCashProvidedByUsedInOperatingActivitiesContinuingOperations"],
    "capex": ["PaymentsToAcquirePropertyPlantAndEquipment", "PaymentsToAcquireProductiveAssets",
              "PaymentsForCapitalImprovements", "PaymentsToAcquireRealEstate"],
}
# Per-share and share-count durations: not additive across quarters in general; EPS quarters and
# TTM are still derived by subtraction / summing (a close approximation), weighted shares are not.
EPS_ITEMS: dict[str, list[str]] = {
    "eps_diluted": ["EarningsPerShareDiluted", "EarningsPerShareBasicAndDiluted"],
}
SHARE_DURATION_ITEMS: dict[str, list[str]] = {
    "diluted_shares": ["WeightedAverageNumberOfDilutedSharesOutstanding",
                       "WeightedAverageNumberOfShareOutstandingBasicAndDiluted"],
}
INSTANT_ITEMS: dict[str, list[str]] = {
    "total_assets": ["Assets"],
    "total_liabilities": ["Liabilities"],
    "equity": ["StockholdersEquity", "StockholdersEquityIncludingPortionAttributableToNoncontrollingInterest"],
    "cash": ["CashAndCashEquivalentsAtCarryingValue", "CashCashEquivalentsRestrictedCashAndRestrictedCashEquivalents",
             "Cash", "CashAndDueFromBanks"],
    "long_term_debt": ["LongTermDebtNoncurrent", "LongTermDebtAndCapitalLeaseObligations", "LongTermDebt",
                       "LongTermDebtAndCapitalLeaseObligationsIncludingCurrentMaturities", "LongTermNotesPayable",
                       "SeniorNotes", "UnsecuredDebt", "OtherLongTermDebtNoncurrent"],
    # helpers for total_liabilities when the company does not tag Liabilities
    "_liab_and_equity": ["LiabilitiesAndStockholdersEquity"],
    "_equity_incl_nci": ["StockholdersEquityIncludingPortionAttributableToNoncontrollingInterest", "StockholdersEquity"],
}
ROW_FORMS = {"10-Q", "10-K", "10-KT"}
FACT_FORMS = ROW_FORMS | {"10-Q/A", "10-K/A", "10-KT/A"}
UNITS = {"USD", "USD/shares", "shares"}

QUARTER = (75, 120)       # days in a single fiscal quarter (12 to 16 weeks in 52/53-week years)
YEAR = (350, 380)


# --- reading company facts ------------------------------------------------------------------

def load_facts(path: Path) -> tuple[pd.DataFrame, pd.DataFrame]:
    """(facts, shares_outstanding) of one company, restricted to the tags this module uses."""
    with gzip.open(path) as f:
        d = json.load(f)
    gaap = d.get("facts", {}).get("us-gaap", {})
    order = {}
    for items in (FLOW_ITEMS, EPS_ITEMS, SHARE_DURATION_ITEMS, INSTANT_ITEMS):
        for item, tags in items.items():
            for prio, tag in enumerate(tags):
                order.setdefault(tag, []).append((item, prio))
    rows = []
    for tag, uses in order.items():
        if tag not in gaap:
            continue
        for unit, facts in gaap[tag]["units"].items():
            if unit not in UNITS:
                continue
            for x in facts:
                if x.get("form") not in FACT_FORMS:
                    continue
                for item, prio in uses:
                    rows.append((item, prio, tag, x.get("start"), x["end"], x["val"], x["filed"], x["accn"],
                                 x["form"], x.get("fy"), x.get("fp")))
    facts = pd.DataFrame(rows, columns=["item", "prio", "tag", "start", "end", "val", "filed", "accn", "form", "fy", "fp"])
    for c in ("start", "end", "filed"):
        facts[c] = pd.to_datetime(facts[c])
    so = d.get("facts", {}).get("dei", {}).get("EntityCommonStockSharesOutstanding", {}).get("units", {}).get("shares", [])
    shares = pd.DataFrame([(x["end"], x["val"], x["accn"]) for x in so], columns=["end", "val", "accn"])
    return facts, shares


def _filings(facts: pd.DataFrame) -> pd.DataFrame:
    """One row per original 10-Q/10-K: its period end is the latest fact end on or before the filing date."""
    f = facts[facts["form"].isin(ROW_FORMS) & (facts["end"] <= facts["filed"])]
    if f.empty:
        return pd.DataFrame(columns=["accn", "form", "filed", "fy", "fp", "period_end"])
    g = f.groupby("accn").agg(form=("form", "first"), filed=("filed", "min"), fy=("fy", "first"),
                              fp=("fp", "first"), period_end=("end", "max")).reset_index()
    # the first filing for a period defines the row; later ones for the same period are amendments in effect
    g = g.sort_values(["period_end", "filed"]).drop_duplicates(["period_end", "form"], keep="first")
    # a 10-Q and a 10-K for the same period end: keep the earlier
    g = g.drop_duplicates(["period_end"], keep="first")
    return g.reset_index(drop=True)


# --- building the table ---------------------------------------------------------------------------

class _Facts:
    """First-reported facts of one company, indexed for lookups as of a filing date.

    Only the earliest filing of each (item, tag, start, end) is kept: if that one is after the date
    asked, no filing before it had the fact either, so cutting at a date needs nothing more."""

    def __init__(self, facts: pd.DataFrame):
        first = facts.sort_values("filed").drop_duplicates(["item", "tag", "start", "end"], keep="first")
        self.by_end: dict = {}
        self.by_start: dict = {}
        for r in first.itertuples(index=False):
            start = None if pd.isna(r.start) else r.start
            rec = (r.prio, r.filed, r.tag, start, r.end, r.val)
            self.by_end.setdefault((r.item, r.end), []).append(rec)
            if start is not None:
                self.by_start.setdefault((r.item, start), []).append(rec)

    @staticmethod
    def _best(recs):
        """Preferred tag first, then the earliest filing: (value, tag, filed) or None."""
        if not recs:
            return None
        r = min(recs, key=lambda x: (x[0], x[1]))
        return r[5], r[2], r[1]

    def at(self, item, end, filed, days=None):
        """Facts of `item` ending at `end`, known by `filed`; durations within `days` (None: instants)."""
        recs = [r for r in self.by_end.get((item, end), ()) if r[1] <= filed]
        if days is None:
            return [r for r in recs if r[3] is None]
        return [r for r in recs if r[3] is not None and days[0] <= (r[4] - r[3]).days <= days[1]]

    def quarter(self, item, end, filed):
        """Single-quarter value: a 3-month fact, else year-to-date minus the previous year-to-date."""
        direct = self._best(self.at(item, end, filed, QUARTER))
        if direct is not None:
            return direct
        for y in sorted(self.at(item, end, filed, (QUARTER[1] + 1, YEAR[1])), key=lambda x: (x[0], x[1])):
            prev = []
            for shift in range(-3, 4):
                for r in self.by_start.get((item, y[3] + pd.Timedelta(days=shift)), ()):
                    if r[1] <= filed and QUARTER[0] <= (y[4] - r[4]).days <= QUARTER[1]:
                        prev.append(r)
            if prev:  # same tag as the year-to-date figure if it has one (companies switch tags)
                p = min(prev, key=lambda x: (x[2] != y[2], x[0], x[1]))
                return y[5] - p[5], y[2], max(y[1], p[1])
        return None


def build_company(facts: pd.DataFrame, shares: pd.DataFrame) -> pd.DataFrame:
    """Point-in-time rows of one company (no symbol/cik columns)."""
    filings = _filings(facts)
    fx = _Facts(facts)
    so_by_accn = shares.drop_duplicates().groupby("accn")["val"].sum()  # several share classes: summed
    out = []
    for fil in filings.itertuples(index=False):
        E, F = fil.period_end, fil.filed
        row = {"period_end": E, "fiscal_year": fil.fy, "fiscal_period": "FY" if fil.form != "10-Q" else fil.fp,
               "form": fil.form,
               "filed": F, "accn": fil.accn}
        for item in list(FLOW_ITEMS) + list(EPS_ITEMS):
            q = fx.quarter(item, E, F)
            row[f"{item}_q"], row[f"{item}_tag"] = (q[0], q[1]) if q else (np.nan, None)
            if fil.form != "10-Q":
                y = fx._best(fx.at(item, E, F, YEAR))
                row[f"{item}_fy"] = y[0] if y else np.nan
        for item in SHARE_DURATION_ITEMS:
            p = fx._best(fx.at(item, E, F, QUARTER if fil.form == "10-Q" else YEAR))
            row[item] = p[0] if p else np.nan
        for item in INSTANT_ITEMS:
            p = fx._best(fx.at(item, E, F))
            row[item], row[f"{item}_tag"] = (p[0], p[1]) if p else (np.nan, None)
        if np.isnan(row["total_liabilities"]) and not np.isnan(row["_liab_and_equity"]) \
                and not np.isnan(row["_equity_incl_nci"]):
            row["total_liabilities"] = row["_liab_and_equity"] - row["_equity_incl_nci"]
            row["total_liabilities_tag"] = f"LiabilitiesAndStockholdersEquity-{row['_equity_incl_nci_tag']}"
        row["shares_outstanding"] = so_by_accn.get(fil.accn, np.nan)
        out.append(row)
    df = pd.DataFrame(out)
    if df.empty:
        return df
    df = df.drop(columns=[c for c in df.columns if c.startswith("_")])
    return add_ttm(df)


def add_ttm(df: pd.DataFrame) -> pd.DataFrame:
    """Trailing twelve months per row: the 12-month figure on 10-K rows, else the sum of this and the
    three previous quarters, if those are consecutive (first to last quarter end 8-10 months apart)."""
    df = df.sort_values("period_end").reset_index(drop=True)
    ends = df["period_end"]
    span = (ends - ends.shift(3)).dt.days
    consecutive = span.between(250, 310) & (ends - ends.shift(1)).dt.days.between(*QUARTER) \
        & (ends.shift(1) - ends.shift(2)).dt.days.between(*QUARTER)
    for item in list(FLOW_ITEMS) + list(EPS_ITEMS):
        q = df[f"{item}_q"]
        ttm = q.rolling(4, min_periods=4).sum().where(consecutive)
        fy = df.get(f"{item}_fy")
        if fy is not None:
            ttm = fy.where(fy.notna(), ttm)
        df[f"{item}_ttm"] = ttm
    return df.drop(columns=[c for c in df.columns if c.endswith("_fy")])


def build(data_dir: Path, since: str = "2009-01-01", out: Path | None = None) -> Path:
    """Build derived/fundamentals/sp500.parquet from cik_map.parquet and the company facts.

    Rows are per Alpaca symbol: a symbol whose ticker passed from one CIK to another (holding-company
    reorganisations, mergers) takes each CIK's rows filed while it held the ticker (valid_from ..
    valid_to in the map). Share classes that trade separately (GOOGL, GOOG) each get the rows."""
    cmap = pd.read_parquet(data_dir / "external" / "sp500_constituents" / "cik_map.parquet").dropna(subset=["cik"])
    cmap = cmap.drop_duplicates(["symbol", "cik", "valid_from", "valid_to"])
    src = data_dir / "external" / "sec_companyfacts"
    cache: dict[int, pd.DataFrame] = {}
    frames, missing = [], []
    for symbol, cik, valid_from, valid_to in cmap[["symbol", "cik", "valid_from", "valid_to"]].itertuples(index=False):
        cik = int(cik)
        if cik not in cache:
            path = src / f"CIK{cik:010d}.json.gz"
            cache[cik] = build_company(*load_facts(path)) if path.exists() else pd.DataFrame()
        df = cache[cik]
        if df.empty:
            missing.append((symbol, cik))
            continue
        keep = df["period_end"] >= since
        if pd.notna(valid_from):
            keep &= df["filed"] >= valid_from
        if pd.notna(valid_to):
            keep &= df["filed"] < valid_to
        frames.append(df[keep].assign(symbol=symbol, cik=cik))
    table = pd.concat(frames, ignore_index=True)
    # two CIKs reporting the same period around a hand-over: the first filed
    table = table.sort_values(["symbol", "period_end", "filed"]).drop_duplicates(["symbol", "period_end"])
    first = ["symbol", "cik", "period_end", "fiscal_year", "fiscal_period", "form", "filed", "accn"]
    table = table[first + [c for c in table.columns if c not in first]].reset_index(drop=True)
    table["fiscal_year"] = table["fiscal_year"].astype("Int64")
    out = out or data_dir / "derived" / "fundamentals" / "sp500.parquet"
    out.parent.mkdir(parents=True, exist_ok=True)
    table.to_parquet(out, index=False)
    log.info("fundamentals: %d rows, %d symbols, %d CIKs; without usable facts: %s", len(table),
             table["symbol"].nunique(), table["cik"].nunique(), missing)
    return out


# --- CIK map -----------------------------------------------------------------------------------------

_SUFFIXES = {"inc", "incorporated", "corp", "corporation", "co", "company", "companies", "ltd", "limited", "plc",
             "the", "holdings", "holding", "group", "sa", "nv", "llc", "lp", "de", "new", "trust", "international",
             "intl", "class", "a", "b", "c", "com", "and", "of"}


def name_tokens(name: str) -> set[str]:
    words = re.sub(r"[^a-z0-9 ]", " ", str(name).lower().replace("&", " and ").replace("'", "")).split()
    return {w for w in words if w not in _SUFFIXES}


def name_fits(a: str, b: str) -> bool:
    """Same company name up to legal suffixes: one token set inside the other, or half of the words shared."""
    ta, tb = name_tokens(a), name_tokens(b)
    if not ta or not tb:
        return False
    ja, jb = "".join(sorted(ta, key=str(a).lower().find)), "".join(sorted(tb, key=str(b).lower().find))
    return ta <= tb or tb <= ta or len(ta & tb) / max(len(ta), len(tb)) >= 0.5 or ja in jb or jb in ja


def _norm_ticker(t: str) -> str:
    return str(t).upper().replace("-", ".").replace("/", ".")


def _renames(data_dir: Path) -> dict[str, str]:
    """old ticker -> latest ticker, following Alpaca's name_changes chains."""
    cols = ["type", "process_date", "old_symbol", "new_symbol"]
    frames = [df[cols] for f in sorted((data_dir / "corporate_actions").glob("*.parquet"))
              if set(cols) <= set((df := pd.read_parquet(f)).columns)]
    if not frames:
        return {}
    n = pd.concat(frames)
    n = n[n["type"] == "name_changes"].dropna(subset=["old_symbol", "new_symbol"]).sort_values("process_date")
    step = dict(zip(n["old_symbol"], n["new_symbol"]))
    out = {}
    for old in step:
        new, seen = old, set()
        while new in step and new not in seen:
            seen.add(new)
            new = step[new]
        if new != old:
            out[old] = new
    return out


PERIODIC = ["10-K", "10-Q", "10-K405", "10-KT"]


def _periods(ticker, found, wiki, first, last, data_dir):
    """When a ticker passed from one company (CIK) to another, the dates each one held it.

    Wikipedia's half-yearly lists say which CIKs held the ticker, in which order; its CIK column was
    often updated a year or two late, so the change is dated from SEC filings: a new CIK (first
    10-Q/10-K less than two years before the list names it: a holding-company reorganisation, a
    merger into a new company) takes over at its first periodic filing; an older company takes over
    at its first periodic filing between the last list naming the previous CIK and the first naming
    it (else the midpoint), or the day after the previous CIK's last periodic filing if earlier. A
    CIK without periodic filings while it held the ticker is dropped (a stale list entry).
    valid_from of the first and valid_to of the last are open (NaT)."""
    from trading_lab import external as ext

    if len(found) <= 1:
        return [(*f, pd.NaT, pd.NaT) for f in found]
    k = _norm_ticker(ticker)
    w = wiki[wiki["key"] == k]
    spans = {c: (w.loc[w["cik"] == c, "snapshot"].min(), w.loc[w["cik"] == c, "snapshot"].max()) for c, *_ in found}
    periodic = {}
    for c, *_ in found:
        f = ext.read_submissions(data_dir, c)[1]
        periodic[c] = f.loc[f["form"].isin(PERIODIC), "filingDate"].sort_values().reset_index(drop=True)
    # a CIK not in any list for this ticker (today's constituents, a rename) comes after the listed ones
    order = sorted(found, key=lambda x: (pd.isna(spans[x[0]][0]), spans[x[0]][0]))
    for _ in range(len(order)):
        bounds = [pd.NaT]
        for prev, cur in zip(order, order[1:]):
            p_new, p_old = periodic[cur[0]], periodic[prev[0]]
            listed = spans[cur[0]][0] if pd.notna(spans[cur[0]][0]) else last
            if len(p_new) and p_new.iloc[0] >= listed - pd.Timedelta(days=730):
                cut = p_new.iloc[0]
            else:
                lo = spans[prev[0]][1] if pd.notna(spans[prev[0]][1]) else first
                hi = listed if listed > lo else lo + pd.Timedelta(days=183)
                inside = p_new[(p_new > lo) & (p_new <= hi)]
                cut = inside.iloc[0] if len(inside) else lo + (hi - lo) / 2
                if len(p_old) and p_old.iloc[-1] + pd.Timedelta(days=1) < cut:
                    cut = p_old.iloc[-1] + pd.Timedelta(days=1)
            bounds.append(max(cut, bounds[-1]) if pd.notna(bounds[-1]) else cut)
        bounds.append(pd.NaT)
        out = [(*f, bounds[i], bounds[i + 1]) for i, f in enumerate(order)]
        keep = []
        for f in out:
            p = periodic[f[0]]
            lo = max(f[4], first) if pd.notna(f[4]) else first
            hi = f[5] if pd.notna(f[5]) else last
            if lo <= last and ((p >= lo - pd.Timedelta(days=120)) & (p < hi + pd.Timedelta(days=120))).any():
                keep.append(f)
        if len(keep) == len(out) or not keep:
            return out
        order = [f[:4] for f in keep]
    return out


# Names to search EDGAR with, for members Wikipedia's tables do not name (or name differently).
EXTRA_NAMES = {
    "AABA": ["Altaba"],
    "WYND": ["Travel + Leisure Co.", "Wyndham Worldwide"],
    "CCEP": ["Coca-Cola Europacific Partners"],
    "GGP": ["Brookfield Property REIT", "General Growth Properties"],
    "BNY": ["Bank of New York Mellon"],
}


def build_cik_map(data_dir: Path, since: str = "2016-01-01") -> pd.DataFrame:
    """CIK of every S&P 500 member since `since`: membership ticker, Alpaca symbol, cik, SEC name, how.

    Sources, in order: today's constituents (current.csv), Wikipedia's list as it stood every half
    year (wiki_members.parquet), Alpaca renames to a ticker found by those, EDGAR company search by the
    name Wikipedia gives. Every CIK is checked against its SEC submissions: the SEC name (or a former
    name) must fit the listed name when one is known, and the company must have filed a 10-K while
    it was a member (or within a year after joining or leaving)."""
    from trading_lab import external as ext

    sc = data_dir / "external" / "sp500_constituents"
    m = pd.read_parquet(sc / "membership.parquet")
    m = m[m["date"] >= since]
    span = m.groupby("ticker")["date"].agg(first_member="min", last_member="max").reset_index()
    cur = pd.read_csv(sc / "current.csv")
    cur_cik = {_norm_ticker(t): (int(c), n) for t, c, n in zip(cur["Symbol"], cur["CIK"], cur["Security"])}
    cur_sym: dict[int, list[str]] = {}
    for t, (c, _) in cur_cik.items():
        cur_sym.setdefault(c, []).append(t)
    wiki = pd.read_parquet(sc / "wiki_members.parquet")
    wiki["key"] = wiki["symbol"].map(_norm_ticker)
    changes = pd.read_parquet(sc / "wiki_changes.parquet")
    changes["key"] = changes["ticker"].map(_norm_ticker)
    renames = {_norm_ticker(k): _norm_ticker(v) for k, v in _renames(data_dir).items()}

    cands = []  # (ticker, cik, listed name, how)
    for t, first, last in span.itertuples(index=False):
        k = _norm_ticker(t)
        if k in cur_cik:
            cands.append((t, *cur_cik[k], "current_constituents"))
        # every CIK the list gave this ticker while it was a member: a ticker can pass from one
        # company to its successor (holding-company reorganisations, spin-offs, mergers)
        w = wiki[(wiki["key"] == k) & wiki["cik"].notna() & (wiki["snapshot"] >= first - pd.Timedelta(days=183))
                 & (wiki["snapshot"] <= last + pd.Timedelta(days=183))]
        for cik, g in w.groupby("cik", sort=False):
            cands.append((t, int(cik), g["security"].iloc[-1], "wikipedia_list"))
        if k in renames and renames[k] in cur_cik:
            cands.append((t, *cur_cik[renames[k]], f"rename_to_{renames[k]}"))
    cands = pd.DataFrame(cands, columns=["ticker", "cik", "listed_name", "how"])

    def names_of(t):
        k = _norm_ticker(t)
        names = EXTRA_NAMES.get(t, []) + list(cands.loc[cands["ticker"] == t, "listed_name"]) + \
            list(changes.loc[changes["key"] == k, "security"]) + list(wiki.loc[wiki["key"] == k, "security"])
        return [n for n in dict.fromkeys(names) if isinstance(n, str) and n]

    ext.fetch_sec_submissions(data_dir, cands["cik"].unique().tolist())

    def check(t, cik, first, last, names):
        sub = ext.read_submissions(data_dir, cik)
        if sub is None:
            return None, "no submissions", None
        head, filings = sub
        sec_names = [head["name"]] + [f["name"] for f in head.get("formerNames") or []]
        if names and not any(name_fits(a, b) for a in names for b in sec_names):
            return head["name"], f"name mismatch {names[:2]} vs {sec_names[:3]}", None
        k = filings[filings["form"].isin(["10-K", "10-K405", "10-KT"])]["filingDate"]
        k = k[k.between(first - pd.Timedelta(days=400), last + pd.Timedelta(days=400))]
        if k.empty:
            return head["name"], "no 10-K while member", None
        return head["name"], None, k.max()

    rows, unmatched = [], []
    for t, first, last in span.itertuples(index=False):
        names = names_of(t)
        tried = []
        found = []
        for c in cands[cands["ticker"] == t].itertuples(index=False):
            if c.cik in [x[0] for x in tried]:
                continue
            sec_name, problem, last_10k = check(t, c.cik, first, last, names)
            tried.append((c.cik, problem))
            if problem is None:
                found.append((c.cik, sec_name, c.how, last_10k))
        if not found:
            for name in names[:3]:
                try:
                    hits = ext.edgar_entity_search(name)[:5]
                except Exception as e:  # noqa: BLE001 - search is best effort
                    log.warning("edgar search %s: %s", name, e)
                    continue
                for cik, _ in hits:
                    if cik in [x[0] for x in tried]:
                        continue
                    ext.fetch_sec_submissions(data_dir, [cik])
                    sec_name, problem, last_10k = check(t, cik, first, last, names)
                    tried.append((cik, problem))
                    if problem is None:
                        found.append((cik, sec_name, "edgar_name_search", last_10k))
                        break
                if found:
                    break
        for cik, sec_name, how, last_10k, valid_from, valid_to in _periods(t, found, wiki, first, last, data_dir):
            rows.append((t, cik, sec_name, how, first, last, last_10k, valid_from, valid_to))
        if not found:
            rows.append((t, None, None, "unmatched", first, last, pd.NaT, pd.NaT, pd.NaT))
            unmatched.append((t, names[:1], tried[:3]))
    out = pd.DataFrame(rows, columns=["ticker", "cik", "name", "how", "first_member", "last_member",
                                      "last_10k_while_member", "valid_from", "valid_to"])
    out["cik"] = out["cik"].astype("Int64")
    # Alpaca symbol, one per company: today's constituent symbol, else SEC's current ticker for the CIK,
    # else the ticker of its latest membership (delisted companies keep their last ticker at Alpaca).
    # A share class that still trades keeps its ticker (GOOGL and GOOG); otherwise the class that was
    # in the index longest.
    out["days"] = (out["last_member"] - out["first_member"]).dt.days
    primary = out.sort_values("last_10k_while_member").drop_duplicates("ticker", keep="last")
    ranked = primary.dropna(subset=["cik"]).sort_values("days", ascending=False)
    member_tickers = ranked.groupby("cik")["ticker"].apply(lambda x: [_norm_ticker(t) for t in x]).to_dict()
    latest = primary.sort_values("last_member").drop_duplicates("cik", keep="last").set_index("cik")["ticker"]
    out = out.drop(columns="days")

    def symbol_of(cik, ticker):
        if pd.isna(cik):
            return _norm_ticker(ticker)
        sub = ext.read_submissions(data_dir, cik)
        live = set(cur_sym.get(cik, [])) | {_norm_ticker(x) for x in ((sub[0].get("tickers") or []) if sub else [])}
        if _norm_ticker(ticker) in live:  # still trades under this ticker (each share class keeps its own)
            return _norm_ticker(ticker)
        for t in member_tickers[cik]:
            if t in live:
                return t
        if cik in cur_sym:
            return cur_sym[cik][0]
        if sub and sub[0].get("tickers"):
            return _norm_ticker(sub[0]["tickers"][0])
        return _norm_ticker(latest[cik])

    # all rows of a ticker get the symbol of its primary company: the one that filed a 10-K last
    sym = {t: symbol_of(c, t) for t, c in zip(primary["ticker"], primary["cik"])}
    out.insert(1, "symbol", out["ticker"].map(sym))
    out.to_parquet(sc / "cik_map.parquet", index=False)
    log.info("cik map: %d of %d tickers matched (%d CIKs); unmatched: %s", out.dropna(subset=["cik"])["ticker"].nunique(),
             out["ticker"].nunique(), out["cik"].nunique(), unmatched)
    return out


# --- earnings release dates ---------------------------------------------------------------------------

def build_earnings_dates(data_dir: Path) -> Path:
    """8-K filings with item 2.02 (Results of Operations) per company, from the cached SEC submissions.

    release_date and session come from the 8-K's acceptance time (EDGAR gives UTC; converted to New York time):
    before_open (< 9:30), during_session (< 16:00), after_close. period_end links the release to the
    latest fiscal period in sp500.parquet that ended before it, at most 100 days earlier;
    first_for_period marks the first such 8-K (later ones are mostly corrections or pre-announcements
    of the next period)."""
    from trading_lab import external as ext

    table = pd.read_parquet(data_dir / "derived" / "fundamentals" / "sp500.parquet",
                            columns=["symbol", "cik", "period_end"])
    out = []
    for cik, g in table.groupby("cik"):
        sub = ext.read_submissions(data_dir, cik)
        if sub is None:
            continue
        _, filings = sub
        k = filings[(filings["form"] == "8-K") & filings["items"].fillna("").str.contains(r"\b2\.02\b")].copy()
        if k.empty:
            continue
        acc = pd.to_datetime(k["acceptanceDateTime"], errors="coerce", utc=True)
        acc = acc.dt.tz_convert("America/New_York").dt.tz_localize(None)
        k["accepted_et"] = acc
        k["release_date"] = acc.dt.normalize().fillna(k["filingDate"])
        minutes = acc.dt.hour * 60 + acc.dt.minute
        k["session"] = np.select([minutes < 570, minutes < 960], ["before_open", "during_session"], "after_close")
        k.loc[acc.isna(), "session"] = None
        periods = np.sort(g["period_end"].unique())
        idx = np.searchsorted(periods, k["release_date"].to_numpy(), side="left") - 1
        pe = pd.Series(pd.NaT, index=k.index, dtype="datetime64[ns]")
        ok = idx >= 0
        pe[ok] = periods[idx[ok]]
        pe[(k["release_date"] - pe).dt.days > 100] = pd.NaT
        k["period_end"] = pe
        k["symbol"] = g["symbol"].iloc[-1]
        k["cik"] = cik
        out.append(k.rename(columns={"accessionNumber": "accn", "filingDate": "filed"}))
    df = pd.concat(out, ignore_index=True)
    df = df.sort_values(["cik", "release_date", "accepted_et"]).reset_index(drop=True)
    df["first_for_period"] = df["period_end"].notna() & ~df.duplicated(["cik", "period_end"])
    df = df[["symbol", "cik", "period_end", "release_date", "accepted_et", "session", "filed", "accn", "items",
             "first_for_period"]]
    path = data_dir / "derived" / "fundamentals" / "earnings_dates.parquet"
    df.to_parquet(path, index=False)
    log.info("earnings dates: %d 8-K item 2.02 filings, %d companies, %.0f%% linked to a period", len(df),
             df["cik"].nunique(), 100 * df["period_end"].notna().mean())
    return path


# --- point-in-time access --------------------------------------------------------------------------

def asof(table: pd.DataFrame, date, max_age_days: int | None = None) -> pd.DataFrame:
    """Per symbol, the latest period known before `date`: rows filed strictly before it (a figure
    filed on day t is usable from day t+1). Carries the trailing-twelve-month columns.
    max_age_days drops symbols whose latest known period ended longer ago than that (stale: a
    company that stopped filing, or a gap in the CIK map)."""
    date = pd.Timestamp(date)
    known = table[table["filed"] < date]
    known = known.sort_values(["period_end", "filed"])
    out = known.groupby("symbol", sort=True).tail(1).set_index("symbol").sort_index()
    if max_age_days is not None:
        out = out[(date - out["period_end"]).dt.days <= max_age_days]
    return out
