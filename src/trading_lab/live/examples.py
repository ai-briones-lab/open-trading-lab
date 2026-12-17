"""Example queries for the SQL workbench: a learning path from a plain SELECT to an ASOF join.

``target`` ``duckdb`` runs on the Parquet views and the live tables mirrored under ``live``;
``mssql`` runs on the live database itself (T-SQL).
"""

from __future__ import annotations

_E = [
    # ---------------------------------------------------------------- level 1
    ("books", "Every book", 1, "duckdb",
     "SELECT id, strategy_id, title, symbols, mode, status, capital\nFROM live.book\nORDER BY id",
     "A plain SELECT on one table. `live.` is the mirror of the live database (refreshed every 15 s)."),
    ("recent-fills", "The 20 latest fills of one book", 1, "duckdb",
     "SELECT ts, symbol, side, qty, price, slippage_bps\nFROM live.fill\nWHERE book_id = 'namqqq'\n"
     "ORDER BY ts DESC\nLIMIT 20",
     "WHERE filters rows, ORDER BY ... DESC puts the newest first, LIMIT keeps the first n."),
    ("find-security", "Find a security by name", 1, "duckdb",
     "SELECT symbol, sid, names, exchange, first_date, last_date\nFROM securities\n"
     "WHERE names ILIKE '%nasdaq%' OR symbol LIKE 'QQ%'\nORDER BY symbol\nLIMIT 20",
     "ILIKE is a case-insensitive pattern match; % matches any text."),
    # ---------------------------------------------------------------- level 2
    ("pnl-by-book", "Closed-trade P&L by book", 2, "duckdb",
     "SELECT book_id,\n       COUNT(*)                                   AS trades,\n"
     "       ROUND(SUM(pnl), 2)                         AS pnl,\n"
     "       ROUND(AVG(return_bps), 1)                  AS avg_bps,\n"
     "       ROUND(AVG(CASE WHEN pnl > 0 THEN 1 ELSE 0 END), 3) AS win_rate\n"
     "FROM live.trade\nWHERE exit_ts IS NOT NULL\nGROUP BY book_id\nORDER BY pnl DESC",
     "Aggregates (SUM, AVG) and a CASE expression turned into a rate."),
    ("orders-with-reason", "Orders with the decision behind them", 2, "duckdb",
     "SELECT o.id, o.side, o.qty, o.status, o.filled_avg_price, d.price AS decision_price, d.reason\n"
     "FROM live.order_ AS o\nJOIN live.decision AS d ON d.id = o.decision_id\nORDER BY o.created_at DESC\nLIMIT 30",
     "An inner JOIN on a foreign key: each order next to the decision that made it."),
    ("daily-bars", "Daily bars of QQQ this year", 2, "duckdb",
     "SELECT CAST(timezone('America/New_York', timestamp) AS DATE) AS day,\n"
     "       open, high, low, close, volume\nFROM bars_1day\nWHERE symbol = 'QQQ'\n"
     "  AND timestamp >= TIMESTAMPTZ '2026-01-01'\nORDER BY day",
     "Bars are stored in UTC; timezone() converts them to New York time first."),
    ("last-hour", "The last hour of 1-minute bars of SPY", 2, "duckdb",
     "SELECT timezone('America/New_York', timestamp) AS ny_time, open, high, low, close, volume, vwap\n"
     "FROM bars_1min_of('SPY')\n"
     "WHERE timestamp >= (SELECT MAX(timestamp) - INTERVAL 1 HOUR FROM bars_1min_of('SPY'))\n"
     "ORDER BY ny_time",
     "A scalar subquery in the WHERE clause. bars_1min_of('SPY') reads one symbol's folder at once; the view "
     "bars_1min (filter symbol = '...') works too but first lists all 116,000 files (about 4 s)."),
    # ---------------------------------------------------------------- level 3
    ("spy-returns", "Daily returns of SPY with LAG", 3, "duckdb",
     "SELECT date, adj_close,\n       adj_close / LAG(adj_close) OVER (ORDER BY date) - 1 AS ret\n"
     "FROM daily_etf\nWHERE symbol = 'SPY'\nORDER BY date DESC\nLIMIT 30",
     "A window function: LAG reads the previous row without collapsing rows like GROUP BY."),
    ("drawdown", "Running peak and drawdown of each book", 3, "duckdb",
     "SELECT book_id, ts, equity,\n       MAX(equity) OVER w                AS peak,\n"
     "       equity / MAX(equity) OVER w - 1  AS drawdown\nFROM live.equity_snapshot\n"
     "WHERE book_id <> 'ACCOUNT'\nWINDOW w AS (PARTITION BY book_id ORDER BY ts)\nORDER BY drawdown\nLIMIT 20",
     "PARTITION BY restarts the window for each book; the running MAX is the peak so far."),
    ("daily-pnl", "Daily P&L per book (CTE)", 3, "duckdb",
     "WITH last_of_day AS (\n  SELECT book_id,\n"
     "         CAST(timezone('America/New_York', CAST(ts AS TIMESTAMPTZ)) AS DATE) AS day,\n"
     "         arg_max(equity, ts) AS close_equity\n  FROM live.equity_snapshot\n  GROUP BY ALL\n)\n"
     "SELECT book_id, day, close_equity,\n"
     "       close_equity - LAG(close_equity) OVER (PARTITION BY book_id ORDER BY day) AS day_pnl\n"
     "FROM last_of_day\nORDER BY book_id, day",
     "A CTE (WITH) names a step. arg_max(equity, ts) takes the equity of the latest snapshot of each day."),
    ("spikes-names", "Largest spike days of 2025 with names", 3, "duckdb",
     "SELECT s.date, s.symbol, sec.names, ROUND(s.ret_1d * 100, 1) AS ret_pct,\n"
     "       ROUND(s.rel_volume, 1) AS rel_volume, ROUND(s.dollar_volume / 1e6) AS dollar_volume_m\n"
     "FROM spikes AS s\nLEFT JOIN securities AS sec ON sec.sid = s.sid\n"
     "WHERE s.date BETWEEN DATE '2025-01-01' AND DATE '2025-12-31'\nORDER BY s.ret_1d DESC\nLIMIT 25",
     "A LEFT JOIN keeps every spike even when the security has no name."),
    # ---------------------------------------------------------------- level 4
    ("rolling", "20-day average and volatility of QQQ", 4, "duckdb",
     "SELECT date, adj_close,\n       AVG(adj_close) OVER w20                 AS ma20,\n"
     "       STDDEV_SAMP(ret) OVER w20 * SQRT(252)   AS vol20\nFROM daily_etf\nWHERE symbol = 'QQQ'\n"
     "WINDOW w20 AS (ORDER BY date ROWS BETWEEN 19 PRECEDING AND CURRENT ROW)\nORDER BY date DESC\nLIMIT 60",
     "A window frame: ROWS BETWEEN 19 PRECEDING AND CURRENT ROW is a 20-row moving window."),
    ("top-spikes-year", "Top 3 spike days of each year (QUALIFY)", 4, "duckdb",
     "SELECT year(date) AS year, date, symbol, ROUND(ret_1d * 100, 1) AS ret_pct\nFROM spikes\n"
     "QUALIFY ROW_NUMBER() OVER (PARTITION BY year(date) ORDER BY ret_1d DESC) <= 3\nORDER BY year, ret_pct DESC",
     "ROW_NUMBER ranks rows inside each year; QUALIFY filters on a window function (DuckDB)."),
    ("slippage-hour", "Slippage by hour of the day", 4, "duckdb",
     "SELECT hour(timezone('America/New_York', CAST(ts AS TIMESTAMPTZ))) AS hour_ny,\n"
     "       COUNT(*) AS fills,\n       ROUND(AVG(slippage_bps), 2) AS avg_bps,\n"
     "       ROUND(quantile_cont(slippage_bps, 0.5), 2) AS median_bps,\n"
     "       ROUND(SUM(slippage_bps / 1e4 * qty * ref_price), 2) AS cost_usd\n"
     "FROM live.fill\nGROUP BY hour_ny\nORDER BY hour_ny",
     "Times are text in the live tables: CAST(ts AS TIMESTAMPTZ) makes them times."),
    # ---------------------------------------------------------------- level 5
    ("asof-fills", "Each fill against its 1-minute bar (ASOF JOIN)", 5, "duckdb",
     "WITH f AS (\n  SELECT id, book_id, symbol, side, qty, price, CAST(ts AS TIMESTAMPTZ) AS t\n  FROM live.fill\n),\n"
     "b AS (\n  SELECT symbol, timestamp, open, close, vwap\n"
     "  FROM (SELECT * FROM bars_1min_of('QQQ') UNION ALL SELECT * FROM bars_1min_of('SPY')\n"
     "        UNION ALL SELECT * FROM bars_1min_of('IWM'))\n"
     "  WHERE timestamp >= (SELECT MIN(t) FROM f) - INTERVAL 1 DAY\n)\n"
     "SELECT f.t, f.book_id, f.symbol, f.side, f.qty, f.price, b.timestamp AS bar, b.close AS bar_close,\n"
     "       ROUND((f.price / b.vwap - 1) * 1e4 * CASE WHEN f.side = 'buy' THEN 1 ELSE -1 END, 2) AS bps_vs_vwap\n"
     "FROM f\nASOF JOIN b ON b.symbol = f.symbol AND f.t >= b.timestamp\nORDER BY f.t DESC",
     "ASOF JOIN takes, for each fill, the latest bar at or before it. Filter the bars first: it keeps the scan small."),
    ("trade-excursion", "Best and worst price inside each trade", 5, "duckdb",
     "WITH t AS (\n  SELECT id, book_id, symbol, side, entry_price, exit_price, pnl,\n"
     "         CAST(entry_ts AS TIMESTAMPTZ) AS t0, CAST(exit_ts AS TIMESTAMPTZ) AS t1\n"
     "  FROM live.trade WHERE exit_ts IS NOT NULL\n),\n"
     "b AS (\n  SELECT symbol, timestamp, high, low\n"
     "  FROM (SELECT * FROM bars_1min_of('QQQ') UNION ALL SELECT * FROM bars_1min_of('SPY')\n"
     "        UNION ALL SELECT * FROM bars_1min_of('IWM'))\n"
     "  WHERE timestamp >= (SELECT MIN(t0) FROM t)\n)\n"
     "SELECT t.id, t.book_id, t.side, t.entry_price, t.exit_price, t.pnl,\n"
     "       MAX(b.high) AS high, MIN(b.low) AS low,\n"
     "       ROUND(CASE WHEN t.side = 'long' THEN MAX(b.high) / t.entry_price - 1\n"
     "                  ELSE 1 - MIN(b.low) / t.entry_price END * 1e4, 1) AS best_bps,\n"
     "       ROUND(CASE WHEN t.side = 'long' THEN MIN(b.low) / t.entry_price - 1\n"
     "                  ELSE 1 - MAX(b.high) / t.entry_price END * 1e4, 1) AS worst_bps\n"
     "FROM t JOIN b ON b.symbol = t.symbol AND b.timestamp BETWEEN t.t0 AND t.t1\n"
     "GROUP BY t.id, t.book_id, t.side, t.entry_price, t.exit_price, t.pnl, t.t0\nORDER BY t.t0 DESC",
     "A range join (BETWEEN in the ON clause) then GROUP BY: maximum favourable and adverse excursion."),
    # ---------------------------------------------------------------- T-SQL on the live database
    ("tsql-top", "T-SQL: the 20 latest orders (TOP)", 1, "mssql",
     "SELECT TOP 20 id, book_id, symbol, side, qty, status, filled_avg_price, created_at\nFROM order_\n"
     "ORDER BY created_at DESC",
     "SQL Server has no LIMIT: TOP n goes right after SELECT."),
    ("tsql-day", "T-SQL: trades and P&L per book and day", 2, "mssql",
     "SELECT book_id, LEFT(exit_ts, 10) AS day_utc, COUNT(*) AS trades,\n"
     "       CAST(SUM(pnl) AS DECIMAL(12, 2)) AS pnl\nFROM trade\nWHERE exit_ts IS NOT NULL\n"
     "GROUP BY book_id, LEFT(exit_ts, 10)\nORDER BY day_utc, book_id",
     "Times are ISO text: LEFT(ts, 10) is the UTC date. CAST(... AS DECIMAL) rounds for display."),
    ("tsql-running", "T-SQL: running P&L of each book (window)", 3, "mssql",
     "SELECT book_id, exit_ts, pnl,\n"
     "       SUM(pnl) OVER (PARTITION BY book_id ORDER BY exit_ts ROWS UNBOUNDED PRECEDING) AS running_pnl\n"
     "FROM trade\nWHERE exit_ts IS NOT NULL\nORDER BY book_id, exit_ts",
     "A window SUM with ROWS UNBOUNDED PRECEDING is a cumulative sum."),
    ("tsql-latest", "T-SQL: latest equity of each book (CTE + ROW_NUMBER)", 4, "mssql",
     "WITH ranked AS (\n  SELECT book_id, ts, cash, position_value, equity,\n"
     "         ROW_NUMBER() OVER (PARTITION BY book_id ORDER BY ts DESC) AS rn\n  FROM equity_snapshot\n)\n"
     "SELECT r.book_id, b.capital, r.ts, r.cash, r.position_value, r.equity,\n"
     "       r.equity - b.capital AS total_pnl\nFROM ranked AS r\nLEFT JOIN book AS b ON b.id = r.book_id\n"
     "WHERE r.rn = 1\nORDER BY r.book_id",
     "The classic 'latest row per group': rank inside each group, keep rank 1."),
]

EXAMPLES = [{"id": i, "title": t, "level": lv, "target": tg, "sql": sql, "note": note}
            for i, t, lv, tg, sql, note in _E]
