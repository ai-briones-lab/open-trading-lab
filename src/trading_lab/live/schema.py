"""Tables of the live database (SQLAlchemy Core; SQLite today, any SQL server later).

Rules
-----
- Times are UTC, stored as ISO-8601 text with a ``Z`` (``2026-12-08T14:31:00Z``): sortable,
  readable in any SQL client, the same on every engine.
- Money and prices are floats; quantities are floats (fractional shares are allowed),
  signed where said (+ long / buy, - short / sell).
- The trader is the only writer of the trading tables. The API writes only ``control`` and
  ``saved_query``.
- A *book* is one strategy with frozen parameters and its own capital inside the one
  broker account. ``book_id`` ``ACCOUNT`` in ``equity_snapshot`` is the broker account itself.
- Strings have a length (64, titles 200) because SQL Server cannot index or key a
  ``VARCHAR(max)``; free text and JSON are ``UnicodeText``.
"""

from __future__ import annotations

import os
from pathlib import Path

from sqlalchemy import (Column, Float, ForeignKey, Index, Integer, MetaData, String, Table, UnicodeText,
                        UniqueConstraint, create_engine, event, text)
from sqlalchemy.engine import Engine

DB_URL_ENV = "TRADING_LAB_DB_URL"
metadata = MetaData()
ACCOUNT = "ACCOUNT"

strategy = Table(
    "strategy", metadata,
    Column("id", String(64), primary_key=True),              # e.g. noise_area_momentum
    Column("title", String(200), nullable=False),
    Column("description", UnicodeText),
    Column("module", String(64)),                            # trading_lab.strategies.<x>
    Column("research_ref", String(64)),                      # folder under results/, e.g. intraday
)

book = Table(
    "book", metadata,
    Column("id", String(64), primary_key=True),              # short slug, [a-z0-9]{2,12}: prefix of order ids
    Column("strategy_id", String(64), ForeignKey("strategy.id"), nullable=False),
    Column("title", String(200), nullable=False),
    Column("symbols", UnicodeText, nullable=False),             # JSON list
    Column("params", UnicodeText, nullable=False),              # JSON object, frozen
    Column("mode", String(64), nullable=False),              # shadow | paper | delayed
    Column("status", String(64), nullable=False),            # active | paused | closed
    Column("capital", Float, nullable=False),            # allocated at creation (also first cash_ledger row)
    Column("max_leverage", Float, nullable=False, default=1.0),
    Column("max_daily_loss_pct", Float, nullable=False, default=3.0),
    Column("max_orders_per_day", Integer, nullable=False, default=200),
    Column("created_at", String(64), nullable=False),
    Column("note", UnicodeText),
)

decision = Table(
    "decision", metadata,
    Column("id", Integer, primary_key=True, autoincrement=True),
    Column("book_id", String(64), ForeignKey("book.id"), nullable=False),
    Column("ts", String(64), nullable=False),                # when decided
    Column("bar_ts", String(64)),                            # start of the bar the decision used
    Column("symbol", String(64), nullable=False),
    Column("target_exposure", Float),                    # fraction of book equity, signed
    Column("target_qty", Float),                         # signed shares wanted after the decision
    Column("price", Float),                              # price the decision saw
    Column("reason", UnicodeText),                              # one human sentence
    Column("inputs", UnicodeText),                              # JSON: the numbers behind it (bounds, vwap, rsi...)
    Index("ix_decision_book_ts", "book_id", "ts"),
)

order_ = Table(
    "order_", metadata,
    Column("id", String(64), primary_key=True),              # client_order_id = <book>-<yyyymmdd>-<n>
    Column("book_id", String(64), ForeignKey("book.id"), nullable=False),
    Column("decision_id", Integer, ForeignKey("decision.id")),
    Column("broker_order_id", String(64)),
    Column("symbol", String(64), nullable=False),
    Column("side", String(64), nullable=False),              # buy | sell
    Column("qty", Float, nullable=False),                # positive
    Column("type", String(64), nullable=False),              # market | limit | stop ...
    Column("limit_price", Float),
    Column("stop_price", Float),
    Column("tif", String(64), nullable=False),               # day | cls | opg ...
    Column("status", String(64), nullable=False),            # new | accepted | partially_filled | filled | canceled | rejected | expired | blocked
    Column("created_at", String(64), nullable=False),
    Column("submitted_at", String(64)),
    Column("updated_at", String(64)),
    Column("filled_qty", Float, nullable=False, default=0.0),
    Column("filled_avg_price", Float),
    Column("ref_price", Float),                          # price at decision time, for slippage
    Column("ref_bid", Float),
    Column("ref_ask", Float),
    Column("reason", UnicodeText),                              # why blocked or rejected
    Index("ix_order_book_created", "book_id", "created_at"),
    Index("ix_order_symbol", "symbol", "created_at"),
)

order_event = Table(
    "order_event", metadata,
    Column("id", Integer, primary_key=True, autoincrement=True),
    Column("order_id", String(64), ForeignKey("order_.id"), nullable=False),
    Column("ts", String(64), nullable=False),
    Column("event", String(64), nullable=False),             # created | submitted | fill | partial_fill | canceled | rejected | blocked ...
    Column("status", String(64)),
    Column("payload", UnicodeText),                             # JSON from the broker
    Index("ix_order_event_order", "order_id"),
)

fill = Table(
    "fill", metadata,
    Column("id", Integer, primary_key=True, autoincrement=True),
    Column("order_id", String(64), ForeignKey("order_.id"), nullable=False),
    Column("book_id", String(64), ForeignKey("book.id"), nullable=False),
    Column("broker_exec_id", String(64)),                    # unique per execution; null in shadow mode
    Column("ts", String(64), nullable=False),
    Column("symbol", String(64), nullable=False),
    Column("side", String(64), nullable=False),              # buy | sell
    Column("qty", Float, nullable=False),                # positive
    Column("price", Float, nullable=False),
    Column("fee", Float, nullable=False, default=0.0),
    Column("ref_price", Float),                          # copied from the order
    Column("slippage_bps", Float),                       # signed cost vs ref_price: + is worse
    # unique where set: SQL Server would otherwise allow only one NULL (shadow fills have none)
    Index("uq_fill_exec", "broker_exec_id", unique=True,
          mssql_where=text("broker_exec_id IS NOT NULL")),
    Index("ix_fill_book_ts", "book_id", "ts"),
    Index("ix_fill_symbol_ts", "symbol", "ts"),
)

cash_ledger = Table(
    "cash_ledger", metadata,
    Column("id", Integer, primary_key=True, autoincrement=True),
    Column("book_id", String(64), ForeignKey("book.id"), nullable=False),
    Column("ts", String(64), nullable=False),
    Column("kind", String(64), nullable=False),              # allocation | fill | fee | dividend | borrow | transfer | adjustment
    Column("amount", Float, nullable=False),             # signed: + cash in
    Column("fill_id", Integer, ForeignKey("fill.id")),
    Column("note", UnicodeText),
    Index("ix_cash_book_ts", "book_id", "ts"),
)

position = Table(
    "position", metadata,                                # current state, one row per book and symbol
    Column("book_id", String(64), ForeignKey("book.id"), primary_key=True),
    Column("symbol", String(64), primary_key=True),
    Column("qty", Float, nullable=False),                # signed
    Column("avg_price", Float),
    Column("realized_pnl", Float, nullable=False, default=0.0),
    Column("updated_at", String(64), nullable=False),
)

trade = Table(
    "trade", metadata,                                   # round trips: opened by a fill from flat, closed back to flat
    Column("id", Integer, primary_key=True, autoincrement=True),
    Column("book_id", String(64), ForeignKey("book.id"), nullable=False),
    Column("symbol", String(64), nullable=False),
    Column("side", String(64), nullable=False),              # long | short
    Column("qty", Float, nullable=False),                # largest absolute size held
    Column("entry_ts", String(64), nullable=False),
    Column("entry_price", Float, nullable=False),        # average
    Column("exit_ts", String(64)),                           # null while open
    Column("exit_price", Float),
    Column("pnl", Float),                                # net of fees
    Column("return_bps", Float),
    Column("entry_decision_id", Integer, ForeignKey("decision.id")),
    Column("exit_decision_id", Integer, ForeignKey("decision.id")),
    Column("entry_qty", Float),                          # total shares entered (sum over adding fills)
    Column("exit_qty", Float),                           # total shares exited so far
    Column("fees", Float),                               # fees of the trade's fills so far
    Index("ix_trade_book_entry", "book_id", "entry_ts"),
)

equity_snapshot = Table(
    "equity_snapshot", metadata,
    Column("book_id", String(64), primary_key=True),         # a book id, or ACCOUNT
    Column("ts", String(64), primary_key=True),              # every minute in session; last one of a day = the day's close
    Column("cash", Float, nullable=False),
    Column("position_value", Float, nullable=False),
    Column("equity", Float, nullable=False),
)

reconciliation = Table(
    "reconciliation", metadata,
    Column("id", Integer, primary_key=True, autoincrement=True),
    Column("ts", String(64), nullable=False),
    Column("symbol", String(64), nullable=False),
    Column("books_qty", Float, nullable=False),          # sum over paper books
    Column("broker_qty", Float, nullable=False),
    Column("diff", Float, nullable=False),
    Column("ok", Integer, nullable=False),
)

alert = Table(
    "alert", metadata,
    Column("id", Integer, primary_key=True, autoincrement=True),
    Column("ts", String(64), nullable=False),
    Column("level", String(64), nullable=False),             # info | warning | error
    Column("book_id", String(64)),
    Column("kind", String(64), nullable=False),              # risk_block | reconciliation | reject | data_gap | trader ...
    Column("message", UnicodeText, nullable=False),
    Column("acked", Integer, nullable=False, default=0),
)

heartbeat = Table(
    "heartbeat", metadata,
    Column("name", String(200), primary_key=True),            # trader | feed | api
    Column("ts", String(64), nullable=False),
    Column("info", UnicodeText),                                # JSON
)

control = Table(
    "control", metadata,                                 # commands from the dashboard, executed by the trader
    Column("id", Integer, primary_key=True, autoincrement=True),
    Column("ts", String(64), nullable=False),
    Column("book_id", String(64)),                           # null = all books
    Column("action", String(64), nullable=False),            # pause | resume | flatten | kill
    Column("status", String(64), nullable=False, default="pending"),  # pending | done | failed
    Column("done_at", String(64)),
    Column("note", UnicodeText),
)

saved_query = Table(
    "saved_query", metadata,                             # the SQL workbench
    Column("id", Integer, primary_key=True, autoincrement=True),
    Column("name", String(200), nullable=False),
    Column("sql", UnicodeText, nullable=False),
    Column("note", UnicodeText),
    Column("created_at", String(64), nullable=False),
    Column("updated_at", String(64), nullable=False),
)


def default_url() -> str:
    url = os.environ.get(DB_URL_ENV)
    if url:
        return url
    data = os.environ.get("TRADING_LAB_DATA")
    if not data:
        raise SystemExit(f"Set {DB_URL_ENV} or TRADING_LAB_DATA.")
    path = Path(data) / "live" / "trading.db"
    path.parent.mkdir(parents=True, exist_ok=True)
    return f"sqlite:///{path}"


def engine(url: str | None = None) -> Engine:
    url = url or default_url()
    eng = create_engine(url, future=True)
    if eng.dialect.name == "sqlite":
        @event.listens_for(eng, "connect")
        def _pragmas(dbapi_conn, _):
            cur = dbapi_conn.cursor()
            cur.execute("PRAGMA journal_mode=WAL")
            cur.execute("PRAGMA synchronous=NORMAL")
            cur.execute("PRAGMA foreign_keys=ON")
            cur.execute("PRAGMA busy_timeout=5000")
            cur.close()
    return eng


def create_all(eng: Engine) -> None:
    metadata.create_all(eng)
    add_missing_columns(eng)


def add_missing_columns(eng: Engine) -> list[str]:
    """Add columns declared here but missing in an existing table (portable ``ALTER TABLE ADD``).

    Only nullable columns can be added this way; returns ``table.column`` for each one added.
    """
    from sqlalchemy import inspect

    added = []
    insp = inspect(eng)
    with eng.begin() as conn:
        for table in metadata.sorted_tables:
            if not insp.has_table(table.name):
                continue
            have = {c["name"] for c in insp.get_columns(table.name)}
            for col in table.columns:
                if col.name in have or not col.nullable:
                    continue
                ddl = col.type.compile(dialect=eng.dialect)
                prep = eng.dialect.identifier_preparer
                conn.execute(text(f"ALTER TABLE {prep.quote(table.name)} ADD {prep.quote(col.name)} {ddl} NULL"))
                added.append(f"{table.name}.{col.name}")
    return added


def utcnow() -> str:
    from datetime import datetime, timezone
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
