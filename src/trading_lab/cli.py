"""Command line: `trading-lab account | bars | market | reference | fetch | live` (see `--help`)."""

from __future__ import annotations

import argparse
import logging
import os
from datetime import date
from pathlib import Path

import pandas as pd

from . import bars
from .alpaca import AlpacaClient
from .config import DATA_ENV, Settings


def read_symbols(args: argparse.Namespace) -> list[str]:
    syms: list[str] = []
    if args.symbols:
        syms += [s.strip().upper() for s in args.symbols.split(",") if s.strip()]
    if args.universe:
        for line in Path(args.universe).read_text().splitlines():
            line = line.split("#", 1)[0].strip()
            if line:
                syms.append(line.upper())
    if not syms:
        raise SystemExit("Give --symbols or --universe")
    return list(dict.fromkeys(syms))


def run_fetch(args: argparse.Namespace) -> None:
    from . import external

    data = args.data_dir or os.environ.get(DATA_ENV)
    if not data:
        raise SystemExit(f"Set {DATA_ENV} (or pass --data-dir)")
    data_dir = Path(data)
    for src in args.sources:
        if src == "constituents":
            external.fetch_constituents(data_dir)
        elif src == "factors":
            external.fetch_factors(data_dir)
        elif src == "vix":
            external.fetch_vix(data_dir)
        elif src == "sec-facts":
            current = data_dir / "external" / "sp500_constituents" / "current.csv"
            if not current.exists():
                external.fetch_constituents(data_dir)
            external.fetch_sec_facts(data_dir, external.ciks_from_csv(current))


def main(argv: list[str] | None = None) -> None:
    p = argparse.ArgumentParser(prog="trading-lab")
    p.add_argument("--env-file", help="file with APCA_API_KEY_ID / APCA_API_SECRET_KEY (or set ALPACA_ENV_FILE)")
    p.add_argument("--data-dir", help="where data is stored (or set TRADING_LAB_DATA)")
    p.add_argument("-v", "--verbose", action="store_true")
    sub = p.add_subparsers(dest="cmd", required=True)

    sub.add_parser("account", help="check the keys against the account")

    b = sub.add_parser("bars", help="historical stock bars").add_subparsers(dest="bars_cmd", required=True)
    for name in ("download", "check"):
        q = b.add_parser(name)
        q.add_argument("--symbols", help="comma separated, e.g. SPY,QQQ")
        q.add_argument("--universe", help="file with one symbol per line")
        q.add_argument("--timeframe", default="1Min", help="1Min, 5Min, 15Min, 1Hour, 1Day ...")
        q.add_argument("--adjustment", default="all", choices=["raw", "split", "dividend", "all"])
        q.add_argument("--start", default="2016-01", help="first month, YYYY-MM")
        q.add_argument("--end", default=None, help="last month, YYYY-MM (default: this month)")
        if name == "download":
            q.add_argument("--feed", default="sip", choices=["sip", "iex"])
            q.add_argument("--workers", type=int, default=4)
            q.add_argument("--per-minute", type=float, default=190, help="request budget (plan limit is 200)")

    m = sub.add_parser("market", help="whole-market data from Alpaca").add_subparsers(dest="market_cmd", required=True)
    m.add_parser("assets", help="snapshot the asset list")
    q = m.add_parser("nightly", help="after the close: asset list, corporate actions, daily bars of this year, "
                                     "1-minute bars of the month so far for every live symbol, new listings")
    q.add_argument("--per-minute", type=float, default=190, help="request budget (plan limit is 200)")
    q.add_argument("--workers", type=int, default=4)
    for name in ("daily", "hourly", "minute", "extend", "corp-actions"):
        q = m.add_parser(name, help={"daily": "daily bars of every symbol set (universe and extensions)",
                                     "hourly": "hourly bars, extended hours included, of every symbol with daily bars",
                                     "minute": "1-minute raw bars, extended hours included, of every symbol with daily "
                                               "bars (skips symbol-months already held)",
                                     "extend": "add delisted / OTC symbols from the corporate actions as a new "
                                               "extension of the daily universe and fetch them",
                                     "corp-actions": "corporate actions"}[name])
        q.add_argument("--start", type=int, default=2016, help="first year")
        q.add_argument("--end", type=int, default=None, help="last year (default: this year)")
        q.add_argument("--per-minute", type=float, default=190, help="request budget (plan limit is 200)")
        if name == "minute":
            q.add_argument("--workers", type=int, default=4)
        if name in ("daily", "hourly", "extend"):
            q.add_argument("--adjustment", default="raw", choices=["raw", "split", "dividend", "all"])
            q.add_argument("--workers", type=int, default=4)
        if name == "extend":
            q.add_argument("--batch-size", type=int, default=100, help="symbols per request (fixed per extension)")
            q.add_argument("--limit", type=int, default=None, help="only the first N new candidates (for a test)")

    r = sub.add_parser("reference", help="reference tables").add_subparsers(dest="ref_cmd", required=True)
    r.add_parser("securities", help="build reference/securities.parquet from the daily bars and corporate actions")

    f = sub.add_parser("fetch", help="free data from outside Alpaca (no keys needed)")
    f.add_argument("sources", nargs="+", choices=["constituents", "factors", "vix", "sec-facts"])

    from .live import cli as live_cli
    live_cli.add_parser(sub)

    args = p.parse_args(argv)
    logging.basicConfig(
        level=logging.DEBUG if args.verbose else logging.INFO,
        format="%(asctime)s %(levelname)s %(message)s",
        datefmt="%H:%M:%S",
    )
    if args.cmd == "fetch":
        run_fetch(args)
        return
    if args.cmd == "live":
        live_cli.main(args)
        return
    if args.cmd == "reference":
        from . import reference

        data = args.data_dir or os.environ.get(DATA_ENV)
        if not data:
            raise SystemExit(f"Set {DATA_ENV} (or pass --data-dir)")
        reference.build_securities(Path(data))
        return
    settings = Settings.from_env(args.env_file, args.data_dir)

    if args.cmd == "account":
        a = AlpacaClient(settings).account()
        print({k: a.get(k) for k in ("status", "currency", "account_blocked", "trading_blocked", "crypto_status")})
        return

    if args.cmd == "market":
        from . import market

        client = AlpacaClient(settings, per_minute=getattr(args, "per_minute", 190))
        if args.market_cmd == "assets":
            market.snapshot_assets(client, settings.data_dir)
            return
        if args.market_cmd == "nightly":
            if market.nightly_update(client, settings.data_dir, workers=args.workers):
                raise SystemExit(1)
            return
        if args.market_cmd == "daily":
            failed = market.download_daily(client, settings.data_dir, args.start, args.end,
                                           adjustment=args.adjustment, workers=args.workers)
        elif args.market_cmd == "hourly":
            failed = market.download_hourly(client, settings.data_dir, args.start, args.end,
                                            adjustment=args.adjustment, workers=args.workers)
        elif args.market_cmd == "minute":
            failed = market.download_minute(client, settings.data_dir, args.start, args.end, workers=args.workers)
        elif args.market_cmd == "extend":
            failed = market.extend_daily(client, settings.data_dir, args.start, args.end, adjustment=args.adjustment,
                                         workers=args.workers, batch_size=args.batch_size, limit=args.limit)
        else:
            failed = market.download_corporate_actions(client, settings.data_dir, args.start, args.end)
        if failed:
            raise SystemExit(1)
        return

    symbols = read_symbols(args)
    first = bars.parse_month(args.start)
    last = bars.parse_month(args.end) if args.end else date.today().replace(day=1)

    if args.bars_cmd == "download":
        client = AlpacaClient(settings, per_minute=args.per_minute)
        failed = bars.download(client, settings.data_dir, symbols, args.timeframe, args.adjustment, first, last,
                               feed=args.feed, workers=args.workers)
        if failed:
            raise SystemExit(1)
    else:
        client = AlpacaClient(settings)
        end_month = bars.month_range(last, last)[0]
        cal = bars.trading_calendar(client, first, (pd.Timestamp(end_month) + pd.offsets.MonthEnd(0)).date())
        rows = []
        for sym in symbols:
            df = bars.load(settings.data_dir, sym, args.timeframe, args.adjustment,
                           start=f"{first:%Y-%m-%d}", end=f"{(pd.Timestamp(end_month) + pd.offsets.MonthEnd(0)).date()}")
            rows.append({"symbol": sym, **bars.check_symbol(df, cal, args.timeframe)})
        with pd.option_context("display.width", 200, "display.max_columns", 20, "display.max_rows", 1000):
            print(pd.DataFrame(rows).set_index("symbol").fillna(""))


if __name__ == "__main__":
    main()
