"""Free data that does not come from Alpaca.

Everything lands under `<data>/external/<source>/`, kept as published (plus a
parsed Parquet where that is cheap), so a rerun replaces it with the latest copy.

- constituents: S&P 500 membership history (github.com/fja05680/sp500)
- factors:      Fama-French 5 factors and momentum, daily (Kenneth French data library)
- vix:          Cboe volatility indices, daily (VIX, VIX9D, VIX3M, VIX6M, VVIX, SKEW)
- sec-facts:    SEC XBRL company facts (all reported fundamentals) per company, by CIK
"""

from __future__ import annotations

import gzip
import os
import io
import json
import logging
import threading
import time
import re
import zipfile
from concurrent.futures import ThreadPoolExecutor
from html.parser import HTMLParser
from urllib.parse import urlparse
from pathlib import Path

import pandas as pd
import requests

log = logging.getLogger(__name__)

# Generic client name for every source. SEC hosts (sec.gov and its subdomains) ask automated
# clients for a contact: set TRADING_LAB_USER_AGENT to one and it is sent to those hosts only,
# never to any other source. Without it, data.sec.gov and efts.sec.gov answer the generic name;
# www.sec.gov refuses it (403).
USER_AGENT = "trading-lab research downloader"
SEC_MAX_PER_SECOND = 8.0
_sec_last = 0.0
_sec_lock = threading.Lock()


def _is_sec(url: str) -> bool:
    host = urlparse(url).hostname or ""
    return host == "sec.gov" or host.endswith(".sec.gov")


def user_agent(url: str) -> str:
    if _is_sec(url):
        return os.environ.get("TRADING_LAB_USER_AGENT") or USER_AGENT
    return USER_AGENT


def _get(url: str, retries: int = 4, **kw) -> requests.Response:
    """GET with retries. SEC requests are spaced to stay under SEC_MAX_PER_SECOND and back off on 429/403."""
    global _sec_last
    sec = _is_sec(url)
    for attempt in range(retries + 1):
        if sec:  # shared by threads: requests start at most SEC_MAX_PER_SECOND times a second
            with _sec_lock:
                wait = _sec_last + 1.0 / SEC_MAX_PER_SECOND - time.monotonic()
                if wait > 0:
                    time.sleep(wait)
                _sec_last = time.monotonic()
        try:
            r = requests.get(url, headers={"User-Agent": user_agent(url)}, timeout=120, **kw)
            if r.status_code == 429 or r.status_code >= 500 or (sec and r.status_code == 403):
                raise requests.HTTPError(f"{r.status_code}", response=r)
            r.raise_for_status()
            return r
        except requests.RequestException as e:
            status = e.response.status_code if isinstance(e, requests.HTTPError) and e.response is not None else None
            if attempt == retries or (status is not None and 400 <= status < 500 and status not in (429, 403)) \
                    or (status == 403 and (not sec or attempt >= 1)):
                raise
            time.sleep(2 ** (attempt + 1) * (5 if status in (429, 403) else 1))
    raise AssertionError


def _write(path: Path, data: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_bytes(data)
    tmp.replace(path)


# --- S&P 500 membership --------------------------------------------------------

SP500_REPO = "https://raw.githubusercontent.com/fja05680/sp500/master/"
SP500_FILES = ["S&P 500 Historical Components & Changes (Updated).csv", "sp500_ticker_start_end.csv"]
# Current members with sector and SEC CIK (github.com/datasets/s-and-p-500-companies).
SP500_CURRENT = "https://raw.githubusercontent.com/datasets/s-and-p-500-companies/main/data/constituents.csv"


def fetch_constituents(data_dir: Path) -> Path:
    out = data_dir / "external" / "sp500_constituents"
    for name in SP500_FILES:
        _write(out / name, _get(SP500_REPO + requests.utils.quote(name)).content)
    _write(out / "current.csv", _get(SP500_CURRENT).content)
    hist = pd.read_csv(out / SP500_FILES[0])
    hist["date"] = pd.to_datetime(hist["date"])
    members = hist.assign(ticker=hist["tickers"].str.split(",")).explode("ticker")[["date", "ticker"]]
    members["ticker"] = members["ticker"].str.strip()
    members.to_parquet(out / "membership.parquet", index=False)
    since = members[members["date"] >= "2016-01-01"]["ticker"].unique()
    log.info("constituents: %d snapshots %s..%s, %d distinct tickers since 2016",
             hist["date"].nunique(), hist["date"].min().date(), hist["date"].max().date(), len(since))
    return out


# --- Fama-French -----------------------------------------------------------------

FF_BASE = "https://mba.tuck.dartmouth.edu/pages/faculty/ken.french/ftp/"
FF_FILES = {
    "ff5_daily": "F-F_Research_Data_5_Factors_2x3_daily_CSV.zip",
    "momentum_daily": "F-F_Momentum_Factor_daily_CSV.zip",
}


def _parse_french_csv(text: str) -> pd.DataFrame:
    """The library's CSVs have prose around one table whose rows start with YYYYMMDD."""
    lines = text.splitlines()
    head = next(i for i, l in enumerate(lines) if l.count(",") >= 1 and l.split(",")[0].strip() == ""
                and i + 1 < len(lines) and lines[i + 1].split(",")[0].strip().isdigit())
    rows = []
    for l in lines[head + 1:]:
        key = l.split(",")[0].strip()
        if not (key.isdigit() and len(key) == 8):
            break
        rows.append(l)
    df = pd.read_csv(io.StringIO("\n".join([lines[head]] + rows)), skipinitialspace=True)
    df = df.rename(columns={df.columns[0]: "date"})
    df["date"] = pd.to_datetime(df["date"].astype(str), format="%Y%m%d")
    df.columns = [c.strip() for c in df.columns]
    return df.set_index("date") / 100.0  # percent -> fraction


def fetch_factors(data_dir: Path) -> Path:
    out = data_dir / "external" / "fama_french"
    frames = []
    for name, fname in FF_FILES.items():
        blob = _get(FF_BASE + fname).content
        _write(out / fname, blob)
        with zipfile.ZipFile(io.BytesIO(blob)) as z:
            text = z.read(z.namelist()[0]).decode("latin-1")
        frames.append(_parse_french_csv(text))
    df = frames[0].join(frames[1], how="left")
    df.to_parquet(out / "factors_daily.parquet")
    log.info("factors: %s, %s..%s", list(df.columns), df.index.min().date(), df.index.max().date())
    return out


# --- Cboe volatility indices ---------------------------------------------------------

CBOE_BASE = "https://cdn.cboe.com/api/global/us_indices/daily_prices/"
CBOE_INDICES = ["VIX", "VIX9D", "VIX3M", "VIX6M", "VVIX", "SKEW"]


def fetch_vix(data_dir: Path) -> Path:
    out = data_dir / "external" / "cboe"
    for name in CBOE_INDICES:
        try:
            blob = _get(f"{CBOE_BASE}{name}_History.csv").content
        except requests.RequestException as e:
            log.warning("cboe %s: %s", name, e)
            continue
        _write(out / f"{name}_History.csv", blob)
        df = pd.read_csv(io.BytesIO(blob))
        df.columns = [c.strip().lower() for c in df.columns]
        df["date"] = pd.to_datetime(df["date"], format="%m/%d/%Y")
        df.set_index("date").to_parquet(out / f"{name}.parquet")
        log.info("cboe %s: %d days %s..%s", name, len(df), df["date"].min().date(), df["date"].max().date())
    return out


# --- SEC company facts ----------------------------------------------------------------

SEC_FACTS = "https://data.sec.gov/api/xbrl/companyfacts/CIK{cik:010d}.json"


def fetch_sec_facts(data_dir: Path, ciks: dict[str, int], per_second: float = 5.0, refresh: bool = False) -> Path:
    """One gzipped JSON per company: every XBRL fact it ever filed. SEC allows 10 requests/s."""
    out = data_dir / "external" / "sec_companyfacts"
    done = missing = 0
    for ticker, cik in sorted(ciks.items()):
        path = out / f"CIK{cik:010d}.json.gz"
        if path.exists() and not refresh:
            continue
        t0 = time.monotonic()
        try:
            _write(path, gzip.compress(_get(SEC_FACTS.format(cik=cik)).content))
            done += 1
        except requests.HTTPError as e:
            missing += 1
            log.warning("sec %s (CIK %d): %s", ticker, cik, e)
        time.sleep(max(0.0, 1.0 / per_second - (time.monotonic() - t0)))
    pd.Series(ciks, name="cik").rename_axis("ticker").reset_index().to_csv(out / "tickers.csv", index=False)
    log.info("sec facts: %d fetched, %d not found, %d companies listed", done, missing, len(ciks))
    return out


def ciks_from_csv(path: Path, ticker_col: str = "Symbol", cik_col: str = "CIK") -> dict[str, int]:
    df = pd.read_csv(path)
    return {str(t).strip().upper(): int(c) for t, c in zip(df[ticker_col], df[cik_col]) if pd.notna(c)}


# --- S&P 500 names and CIKs from Wikipedia's list, as it stood over the years -------------------------

WIKI_PAGE = "https://en.wikipedia.org/w/index.php?title=List_of_S%26P_500_companies"


class _Tables(HTMLParser):
    """All <table>s of an HTML page as lists of rows of cell texts."""

    def __init__(self):
        super().__init__()
        self.tables: list[list[list[str]]] = []
        self.row: list[str] | None = None
        self.cell: list[str] | None = None

    def handle_starttag(self, tag, attrs):
        if tag == "table":
            self.tables.append([])
        elif tag == "tr" and self.tables:
            self.row = []
            self.tables[-1].append(self.row)
        elif tag in ("td", "th") and self.row is not None:
            self.cell = []

    def handle_endtag(self, tag):
        if tag in ("td", "th") and self.cell is not None and self.row is not None:
            self.row.append(" ".join("".join(self.cell).split()))
            self.cell = None

    def handle_data(self, data):
        if self.cell is not None:
            self.cell.append(data)


def parse_wiki_sp500(html: str) -> tuple[pd.DataFrame, pd.DataFrame]:
    """(members: symbol, security, cik; removed: date, ticker, security) of one revision of the page."""
    p = _Tables()
    p.feed(html)
    members, removed = [], []
    for t in p.tables:
        if not t:
            continue
        head = [h.lower() for h in t[0]]
        if "symbol" in " ".join(head[:2]) or "ticker symbol" in head:
            i_sym = next(i for i, h in enumerate(head) if "symbol" in h)
            i_sec = next((i for i, h in enumerate(head) if "security" in h or "company" in h), i_sym + 1)
            i_cik = next((i for i, h in enumerate(head) if h == "cik"), None)
            for r in t[1:]:
                if len(r) > max(i_sym, i_sec):
                    cik = r[i_cik] if i_cik is not None and len(r) > i_cik else ""
                    members.append((r[i_sym], r[i_sec], int(cik) if cik.isdigit() else None))
        elif head[:3] == ["date", "added", "removed"]:
            for r in t[2:]:
                if len(r) == 6:
                    removed.append((r[0], r[3], r[4]))
                    removed.append((r[0], r[1], r[2]))  # names of added companies too
    m = pd.DataFrame(members, columns=["symbol", "security", "cik"])
    m["symbol"] = m["symbol"].str.replace(r"\[.*\]", "", regex=True).str.strip()
    rem = pd.DataFrame(removed, columns=["date", "ticker", "security"])
    rem = rem[rem["ticker"].str.len() > 0]
    rem["security"] = rem["security"].str.replace(r"\[.*?\]", "", regex=True).str.strip()
    return m, rem


def fetch_wiki_sp500(data_dir: Path, first_year: int = 2015, pause: float = 3.0) -> Path:
    """Two revisions a year (1 Jan, 1 Jul) of Wikipedia's S&P 500 list: members with security name and
    CIK at the time, and the 'selected changes' table with names of removed companies."""
    out = data_dir / "external" / "sp500_constituents" / "wikipedia"
    hist = _get(WIKI_PAGE + "&action=history&limit=5000").text
    revs = [(int(i), pd.to_datetime(d, format="%H:%M, %d %B %Y"))
            for i, d in re.findall(r'oldid=(\d+)" class="mw-changeslist-date"[^>]*>([^<]*)<', hist)]
    today = pd.Timestamp.today()
    members, removed = [], []
    for year in range(first_year, today.year + 1):
        for month in (1, 7):
            when = pd.Timestamp(year, month, 1)
            before = [r for r in revs if r[1] < when]
            if when > today or not before:
                continue
            revid = max(before, key=lambda r: r[1])[0]
            path = out / f"{when.date()}_{revid}.html"
            if not path.exists():
                time.sleep(pause)
                _write(path, _get(f"{WIKI_PAGE}&oldid={revid}").content)
            m, rem = parse_wiki_sp500(path.read_text())
            members.append(m.assign(snapshot=when))
            removed.append(rem.assign(snapshot=when))
    m = pd.concat(members, ignore_index=True)
    m.to_parquet(out.parent / "wiki_members.parquet", index=False)
    rem = pd.concat(removed, ignore_index=True).drop_duplicates(["ticker", "security"])
    rem.to_parquet(out.parent / "wiki_changes.parquet", index=False)
    log.info("wikipedia: %d snapshots, %d symbols with CIK, %d named changes", m["snapshot"].nunique(),
             m.dropna(subset=["cik"])["symbol"].nunique(), len(rem))
    return out


# --- SEC submissions (filing index per company) and EDGAR entity search ---------------------------------

SEC_SUBMISSIONS = "https://data.sec.gov/submissions/"
EDGAR_ENTITY_SEARCH = "https://efts.sec.gov/LATEST/search-index"
FILING_COLS = ["accessionNumber", "filingDate", "reportDate", "acceptanceDateTime", "form", "items"]


def fetch_sec_submissions(data_dir: Path, ciks: list[int], refresh: bool = False, threads: int = 6) -> Path:
    """Per company: the submissions JSON (names, tickers, recent filings) with the older filing pages
    merged into `filings.recent`, gzipped under external/sec_submissions/."""
    out = data_dir / "external" / "sec_submissions"

    def one(cik: int) -> None:
        path = out / f"CIK{cik:010d}.json.gz"
        if path.exists() and not refresh:
            return
        try:
            d = _get(f"{SEC_SUBMISSIONS}CIK{cik:010d}.json").json()
            recent = d["filings"]["recent"]
            for extra in d["filings"].get("files", []):
                page = _get(SEC_SUBMISSIONS + extra["name"]).json()
                for k in recent:
                    recent[k] = recent[k] + page.get(k, [None] * len(page["accessionNumber"]))
        except requests.HTTPError as e:
            log.warning("sec submissions CIK %d: %s", cik, e)
            return
        d["filings"]["files"] = []
        _write(path, gzip.compress(json.dumps(d).encode()))

    with ThreadPoolExecutor(threads) as pool:
        list(pool.map(one, sorted(set(int(c) for c in ciks))))
    return out


def read_submissions(data_dir: Path, cik: int) -> tuple[dict, pd.DataFrame] | None:
    """(company header, filings table) from the cached submissions file, or None."""
    path = data_dir / "external" / "sec_submissions" / f"CIK{int(cik):010d}.json.gz"
    if not path.exists():
        return None
    with gzip.open(path) as f:
        d = json.load(f)
    filings = pd.DataFrame({k: d["filings"]["recent"].get(k) for k in FILING_COLS})
    filings["filingDate"] = pd.to_datetime(filings["filingDate"])
    head = {k: d.get(k) for k in ("cik", "name", "tickers", "formerNames", "sic", "sicDescription",
                                  "fiscalYearEnd")}
    return head, filings


def edgar_entity_search(name: str) -> list[tuple[int, str]]:
    """EDGAR's company-name lookup: [(cik, entity name)], best first."""
    r = _get(EDGAR_ENTITY_SEARCH, params={"keysTyped": name})
    return [(int(h["_id"]), h["_source"]["entity"]) for h in r.json()["hits"]["hits"]]
