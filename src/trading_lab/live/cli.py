"""`trading-lab live ...`: commands of the live platform.

To add a command, write ``configure(parser)`` and ``run(args)`` and add them to ``COMMANDS``
(``live run``, ``live serve`` ...). ``args`` carries ``env_file`` and ``data_dir`` of the main parser.
"""

from __future__ import annotations

import argparse
import time
import tomllib
from pathlib import Path

EXAMPLE_BOOKS = Path(__file__).with_name("books.example.toml")


def _ledger():
    from . import schema
    from .ledger import Ledger
    return Ledger(schema.engine())


def _broker(args):
    from .broker import AlpacaBroker
    return AlpacaBroker.from_env(args.env_file, args.data_dir)


# --- init --------------------------------------------------------------------
def configure_init(p: argparse.ArgumentParser) -> None:
    p.add_argument("--books", default=str(EXAMPLE_BOOKS), help="TOML file of strategies and books "
                   "(default: the example with the three first books)")


def run_init(args) -> None:
    from . import schema
    from .ledger import Ledger

    eng = schema.engine()
    schema.metadata.create_all(eng)
    added = schema.add_missing_columns(eng)
    if added:
        print("added columns:", ", ".join(added))
    led = Ledger(eng)
    cfg = tomllib.loads(Path(args.books).read_text())
    for sid, s in (cfg.get("strategies") or {}).items():
        led.upsert_strategy(sid, s["title"], s.get("description"), s.get("module"), s.get("research_ref"))
        print(f"strategy {sid}")
    for b in cfg.get("books") or []:
        if led.book(b["id"]):
            print(f"book {b['id']}: exists, skipped")
            continue
        led.create_book(b["id"], b["strategy"], b["title"], b["symbols"], b.get("params") or {}, b["mode"],
                        b["capital"], max_leverage=b.get("max_leverage", 1.0),
                        max_daily_loss_pct=b.get("max_daily_loss_pct", 3.0),
                        max_orders_per_day=b.get("max_orders_per_day", 200), note=b.get("note"))
        print(f"book {b['id']}: created, {b['mode']}, {b['capital']:,.0f} on {','.join(b['symbols'])}")


# --- status ------------------------------------------------------------------
def configure_status(p: argparse.ArgumentParser) -> None:
    p.add_argument("--all", action="store_true", help="also closed books")
    p.add_argument("--no-quotes", action="store_true", help="value positions at average cost, ask no broker")


def run_status(args) -> None:
    led = _ledger()
    books = [b for b in led.books(status=None) if args.all or b["status"] != "closed"]
    syms = sorted({r["symbol"] for r in led.positions()})
    prices: dict[str, float] = {}
    if syms and not args.no_quotes:
        try:
            for s, q in _broker(args).quotes(syms).items():
                px = q.get("last") or q.get("bid") or q.get("ask")
                if px:
                    prices[s] = px
        except (Exception, SystemExit) as e:
            print(f"(no quotes: {e}; positions at average cost)")
    print(f"{'book':10} {'mode':7} {'status':7} {'capital':>10} {'cash':>11} {'equity':>11} {'pnl':>9} "
          f"{'orders':>6} {'open':>4}  positions")
    for b in books:
        pos = led.positions(b["id"])
        eq = led.equity(b["id"], prices)
        ptxt = " ".join(f"{r['symbol']} {r['qty']:+g}@{r['avg_price']:.2f}" for r in pos) or "-"
        print(f"{b['id']:10} {b['mode']:7} {b['status']:7} {b['capital']:>10,.0f} {led.cash(b['id']):>11,.2f} "
              f"{eq:>11,.2f} {eq - b['capital']:>+9,.2f} {led.orders_today(b['id']):>6} "
              f"{len(led.open_orders(b['id'])):>4}  {ptxt}")
    for a in reversed(led.alerts(limit=5)):
        print(f"alert {a['ts']} {a['level']:7} {a['kind']}: {a['message']}")


# --- flatten -----------------------------------------------------------------
def configure_flatten(p: argparse.ArgumentParser) -> None:
    p.add_argument("--book", help="one book (default: all)")
    p.add_argument("--now", action="store_true",
                   help="send the orders from this process (only when no trader runs); default: queue a "
                        "`flatten` control that the running trader executes within a minute")
    p.add_argument("--wait", type=float, default=30, help="with --now: seconds to wait for the fills")


def run_flatten(args) -> None:
    led = _ledger()
    if not args.now:
        cid = led.add_control("flatten", args.book, note="cli")
        print(f"control {cid}: flatten {args.book or 'all books'} queued for the trader")
        return
    from .router import Router
    router = Router(led, _broker(args))
    router.flatten(args.book, reason="cli")
    deadline = time.monotonic() + args.wait
    while time.monotonic() < deadline:
        router.poll()
        if not router.pending() and not led.open_orders(args.book):
            break
        time.sleep(1)
    left = led.positions(args.book)
    print("flat" if not left else "still open: " + ", ".join(f"{r['book_id']} {r['symbol']} {r['qty']:+g}"
                                                              for r in left))


# --- run ---------------------------------------------------------------------
def configure_run(p: argparse.ArgumentParser) -> None:
    p.add_argument("--dry-run", action="store_true", help="print decisions; no orders, no database writes")
    p.add_argument("--minutes", type=float, default=None, help="stop after this many minutes (default: run on)")


def run_run(args) -> None:
    from datetime import timedelta

    from ..alpaca import AlpacaClient
    from ..config import Settings
    from . import trader as T
    from .feed import BarFeed

    settings = Settings.from_env(args.env_file, args.data_dir)
    client = AlpacaClient(settings)
    T.setup_logging(settings.data_dir)
    until = T.utcnow() + timedelta(minutes=args.minutes) if args.minutes else None
    if args.dry_run:
        books, pos = T.dry_run_books()
        ledger = T.MemoryLedger(books, pos=pos, out=lambda m: print(m, flush=True))
        symbols = sorted({s for b in books for s in b["symbols"]})
        feed = BarFeed(client, symbols, settings.data_dir)
        router = T.PrintRouter(ledger, feed.prices)
        broker = T.ReadOnlyBroker(client)
        print(f"dry run: books {', '.join(b['id'] for b in books)}; symbols {symbols}; "
              "no orders, no database writes", flush=True)
    else:
        from .broker import AlpacaBroker
        from .router import Router

        ledger = _ledger()
        broker = AlpacaBroker(client)
        router = Router(ledger, broker)
        symbols = sorted({s for b in T.trader_books(ledger) for s in b["symbols"]})
        feed = BarFeed(client, symbols, settings.data_dir)
    inputs_dir = None if args.dry_run else settings.data_dir / "live" / "inputs"
    T.Trader(ledger, router, broker, feed, inputs_dir=inputs_dir).run(until=until)


# --- serve -------------------------------------------------------------------
def configure_serve(p: argparse.ArgumentParser) -> None:
    p.add_argument("--host", default="127.0.0.1")
    p.add_argument("--port", type=int, default=8000)


def run_serve(args) -> None:
    import os

    import uvicorn

    from .api import create_app
    if args.data_dir:
        os.environ["TRADING_LAB_DATA"] = args.data_dir
    uvicorn.run(create_app(), host=args.host, port=args.port, log_level="info")


COMMANDS = {
    "serve": ("the dashboard: API under /api and the built app on /", configure_serve, run_serve),
    "init": ("create the tables, strategies and books from a TOML file", configure_init, run_init),
    "status": ("books: cash, positions, equity, orders today", configure_status, run_status),
    "flatten": ("bring books to flat", configure_flatten, run_flatten),
    "run": ("the trading loop: bars, strategies, orders (sleeps outside the session)", configure_run, run_run),
}


def add_parser(sub) -> None:
    live = sub.add_parser("live", help="live trading: paper books, ledger, trader, dashboard")
    lsub = live.add_subparsers(dest="live_cmd", required=True)
    for name, (help_, configure, run) in COMMANDS.items():
        p = lsub.add_parser(name, help=help_)
        configure(p)
        p.set_defaults(live_func=run)


def main(args) -> None:
    args.live_func(args)
