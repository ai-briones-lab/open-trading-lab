"""Daily portfolio backtester: target weights in, equity and statistics out.

(The simulator for one-instrument strategies that are flat overnight is `trading_lab.backtest.intraday`.)

Quick start (see `trading_lab.strategies.buy_and_hold` for the full convention)::

    from trading_lab import backtest as bt
    panel = bt.load_panel("sp500")                      # or "etf", "fixture28"
    close = bt.wide(panel, "adj_close")                 # date x sid
    scores = close.pct_change(252, fill_method=None).loc[bt.month_ends(panel)]
    w = bt.top_n(scores, 50, mask=bt.universe_mask(panel))
    res = bt.run(w, panel)                              # next-open execution, 5 bps, 50 bps borrow
    print(bt.summary(res)["metrics"])
    bt.report(res, "results/momentum", "12-month momentum, top 50")

The panel
    Long DataFrame, one row per (sid, date) with at least `date sid adj_open adj_close delist_ret`
    (`in_index` for `universe_mask`). Prices traded and marked are the ADJUSTED ones (total
    return: splits and dividends), so raw-price splits never matter.

run(weights, panel, *, execution="next_open", cost_bps=5, borrow_bps=50, interest=True,
    benchmark="SPY", end=None) -> Result
    weights: DataFrame, index = decision dates (must be panel sessions), columns = sids (must
      be panel sids), values = target fraction of equity (negative = short; 1 - sum is cash,
      negative cash is borrowing at the risk-free rate). NaN means 0. Each row is a COMPLETE
      target: a sid missing from the row or 0 is sold. Only rebalance dates need a row;
      between rows the shares are held and the weights drift with prices.
    Look-ahead rule: a row dated t may use anything known at the close of t (that day's
      close, volume, in_index ...) and nothing later. Execution then touches:
        "next_open"  (default) the adjusted open of the session after t;
        "next_close" the adjusted close of the session after t;
        "close"      the adjusted close of t itself. OPTIMISTIC (you could not compute a
                     signal from the close and still trade at it); Result.optimistic is True
                     and the report says so.
      The engine reads no price after the execution price to size a trade, so a correctly
      dated row cannot see the future. The bug you can still write yourself is dating a row
      t with data from t+1 (e.g. using `shift(-1)`): never shift backwards.
    Trade sizing: shares = target * equity / execution price, equity valued at the execution
      prices (last close for sids without a bar). Costs: cost_bps of every traded dollar (one
      way, buys and sells), paid from cash. Borrow: borrow_bps per year on short value at the
      previous close, per calendar day between sessions. Cash (and short proceeds) earn the
      Fama-French daily RF when interest=True (last rate carried forward past the file's end).
    Missing prices: a held sid with no bar keeps its last close for valuation and cannot be
      traded that day; a target for a sid with no bar on the execution day is NOT executed
      (current shares kept) and recorded in Result.skipped. A row decided on the last session
      (nothing to execute on) is recorded there too.
    Delisting: if a sid's last row has delist_ret, a position still held is turned into cash
      at the next session at last_close * (1 + delist_ret) (-1 wipes a long, pays a short).
    The result starts at the first decision date's close with equity 1.0 and ends at the
      panel's last session (or `end`).

Result fields: equity, returns (daily), positions (date x sid weights at the close),
    turnover (daily sum |traded| / equity; buying everything from cash = 1.0, a full rotation
    = 2.0), costs (daily money: trading, borrow, interest earned), skipped (DataFrame),
    settings (dict), optimistic (bool), benchmark (SPY daily total returns), rf.
    Result.metrics(start=None, end=None) -> Series: days total_return cagr vol sharpe
    sharpe_t max_drawdown calmar turnover_per_year cost_drag_per_year gross_exposure
    net_exposure positive_months worst_month beta alpha_bench info_ratio ff_alpha ff_alpha_t
    ff_Mkt-RF ff_SMB ff_HML ff_RMW ff_CMA ff_Mom ff_r2 ff_days. Returns are decimals,
    annualised with 252 days; sharpe is on excess over RF; beta/alpha_bench from an OLS of
    excess returns on SPY excess returns; info_ratio on (strategy - SPY); ff_* from an OLS on
    FF5 + momentum with Newey-West errors (only where the factor file has dates).

summary(result) -> {"metrics": metric x [all, dev (<= 2022-12-31), holdout (>= 2023-01-01)],
                    "years": year x [strategy, benchmark]}
sweep_costs(weights, panel, multipliers=(0, 1, 2), **run_kwargs) -> metrics with columns
    (costs, span); cost_bps and borrow_bps are both scaled.
report(result, out_dir, title, notes="") -> path of report.md (also writes equity.png).

Helpers: load_panel(name), load_factors(), wide(panel, column) -> date x sid,
    universe_mask(panel) -> date x sid bool, month_ends(panel) / week_ends(panel) ->
    DatetimeIndex of last sessions, top_n(scores, n, mask=None, highest=True) -> equal 1/n
    weights, long_short(scores, quantile=0.1, mask=None, leg=1.0) -> +leg / -leg equal-weight
    legs. Select the rebalance rows of the scores BEFORE turning them into weights.
"""

from .engine import EXECUTIONS, Result, load_factors, load_panel, run, wide
from .helpers import long_short, month_ends, top_n, universe_mask, week_ends
from .metrics import metrics, summary, sweep_costs, yearly
from .report import report

__all__ = [
    "EXECUTIONS", "Result", "load_factors", "load_panel", "run", "wide", "long_short", "month_ends", "top_n",
    "universe_mask", "week_ends", "metrics", "summary", "sweep_costs", "yearly", "report",
]
