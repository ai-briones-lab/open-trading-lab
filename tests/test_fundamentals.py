import numpy as np
import pandas as pd
import pytest

from trading_lab.fundamentals import asof, build_company, name_fits

COLS = ["item", "prio", "tag", "start", "end", "val", "filed", "accn", "form", "fy", "fp"]


def _facts(rows):
    df = pd.DataFrame(rows, columns=COLS)
    for c in ("start", "end", "filed"):
        df[c] = pd.to_datetime(df[c])
    return df


def _flow(item, start, end, val, filed, accn, form, fp, tag="Revenues", prio=0):
    return (item, prio, tag, start, end, val, filed, accn, form, 2023, fp)


def _company():
    """Fiscal year Jan-Dec 2023 reported YTD only (like most cash-flow statements), and the Q1-Q3 of 2024,
    plus a restatement of FY2023 in the 2024 10-K... the 2024 Q3 10-Q restates the 9-month 2023 figure."""
    f = []
    # 2022 10-K (for the TTM of 2023 Q1..Q3 we need 2022 quarters too)
    f.append(_flow("revenue", "2022-01-01", "2022-12-31", 400.0, "2023-02-15", "k22", "10-K", "FY"))
    for q, (end, ytd, filed) in enumerate([("2022-03-31", 100.0, "2022-05-01"), ("2022-06-30", 200.0, "2022-08-01"),
                                           ("2022-09-30", 300.0, "2022-11-01")], start=1):
        f.append(_flow("revenue", "2022-01-01", end, ytd, filed, f"q{q}_22", "10-Q", f"Q{q}"))
    # 2023: Q1 110, Q2 120, Q3 130, Q4 140 (FY 500)
    f.append(_flow("revenue", "2023-01-01", "2023-03-31", 110.0, "2023-05-01", "q1_23", "10-Q", "Q1"))
    f.append(_flow("revenue", "2023-01-01", "2023-06-30", 230.0, "2023-08-01", "q2_23", "10-Q", "Q2"))
    f.append(_flow("revenue", "2023-01-01", "2023-09-30", 360.0, "2023-11-01", "q3_23", "10-Q", "Q3"))
    f.append(_flow("revenue", "2023-01-01", "2023-12-31", 500.0, "2024-02-15", "k23", "10-K", "FY"))
    # a later filing restates 9-month 2023 to 999: must not change the 2023 rows
    f.append(_flow("revenue", "2023-01-01", "2023-09-30", 999.0, "2024-11-01", "q3_24", "10-Q", "Q3"))
    f.append(_flow("revenue", "2024-01-01", "2024-09-30", 450.0, "2024-11-01", "q3_24", "10-Q", "Q3"))
    f.append(_flow("revenue", "2024-01-01", "2024-06-30", 300.0, "2024-08-01", "q2_24", "10-Q", "Q2"))
    f.append(_flow("revenue", "2024-01-01", "2024-03-31", 150.0, "2024-05-01", "q1_24", "10-Q", "Q1"))
    # balance sheet: equity at each period end; the 2023-09-30 figure is restated later
    for end, filed, accn, v in [("2023-09-30", "2023-11-01", "q3_23", 50.0), ("2023-12-31", "2024-02-15", "k23", 55.0),
                                ("2023-09-30", "2024-11-01", "q3_24", 77.0)]:
        f.append(("equity", 0, "StockholdersEquity", None, end, v, filed, accn, "10-Q", 2023, "Q3"))
    shares = pd.DataFrame({"end": ["2023-10-20"], "val": [10.0], "accn": ["q3_23"]})
    return build_company(_facts(f), shares)


def test_quarters_from_ytd_and_q4_from_fy():
    df = _company().set_index("period_end")
    q = df["revenue_q"]
    assert q["2023-03-31"] == 110 and q["2023-06-30"] == 120 and q["2023-09-30"] == 130
    assert q["2023-12-31"] == 140  # Q4 = FY - 9 months
    assert q["2022-12-31"] == 100  # 400 - 300
    assert df.loc["2023-12-31", "fiscal_period"] == "FY" and df.loc["2023-12-31", "form"] == "10-K"


def test_ttm():
    df = _company().set_index("period_end")
    ttm = df["revenue_ttm"]
    assert ttm["2023-12-31"] == 500  # the 10-K's own 12 months
    assert ttm["2023-03-31"] == 110 + 100 + 100 + 100  # Q1'23 + Q4, Q3, Q2 of 2022
    assert ttm["2023-09-30"] == 110 + 120 + 130 + 100
    assert ttm["2024-09-30"] == 150 + 150 + 150 + 140
    assert np.isnan(ttm["2022-03-31"])  # not four quarters yet


def test_restatement_does_not_replace_first_report():
    df = _company().set_index("period_end")
    assert df.loc["2023-09-30", "equity"] == 50  # not the 77 filed a year later
    assert df.loc["2023-09-30", "revenue_q"] == 130  # not from the restated 999
    assert df.loc["2023-09-30", "filed"] == pd.Timestamp("2023-11-01")
    assert df.loc["2023-09-30", "shares_outstanding"] == 10
    # 2024 Q3: 9 months 450 minus 6 months 300, unaffected by the restated prior-year figure
    assert df.loc["2024-09-30", "revenue_q"] == 150


def test_asof_strictly_before():
    df = _company().assign(symbol="X", cik=1)
    assert asof(df, "2023-11-01").loc["X", "period_end"] == pd.Timestamp("2023-06-30")  # filed that day: not yet
    assert asof(df, "2023-11-02").loc["X", "period_end"] == pd.Timestamp("2023-09-30")
    assert asof(df, "2023-11-02").loc["X", "revenue_ttm"] == 460
    assert asof(df, "2022-01-01").empty


def test_asof_never_returns_future_rows():
    df = _company().assign(symbol="X", cik=1)
    other = df.assign(symbol="Y", filed=df["filed"] + pd.Timedelta(days=17))
    both = pd.concat([df, other], ignore_index=True)
    for date in pd.date_range("2022-01-01", "2025-01-01", freq="7D"):
        got = asof(both, date)
        assert (got["filed"] < date).all()
        for sym, r in got.iterrows():
            known = both[(both["symbol"] == sym) & (both["filed"] < date)]
            assert r["period_end"] == known["period_end"].max()


@pytest.mark.parametrize("a,b,ok", [("Altaba Inc.", "ALTABA INC.", True), ("Apple Inc.", "APPLE INC", True),
                                     ("First Republic Bank", "FIRST HORIZON CORP", False),
                                     ("Bank of America", "BANK OF AMERICA CORP /DE/", True),
                                     ("Exxon Mobil", "EXXON MOBIL CORP", True)])
def test_name_fits(a, b, ok):
    assert name_fits(a, b) is ok


def test_asof_max_age():
    df = _company().assign(symbol="X", cik=1)
    assert asof(df, "2026-01-01").loc["X", "period_end"] == pd.Timestamp("2024-09-30")
    assert asof(df, "2026-01-01", max_age_days=200).empty
