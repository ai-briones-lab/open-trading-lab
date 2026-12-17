"""Strategies, one module each.

Daily portfolio strategies have `weights(panel, **params) -> DataFrame` and `main()`; see
`buy_and_hold` for the convention. Intraday strategies (`noise_area_momentum`, `vwap_trend`,
`rsi_scalp`) run on `trading_lab.backtest.intraday` and `trading_lab.backtest.fast`.
"""
