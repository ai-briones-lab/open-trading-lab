"""A small Alpaca REST client: shared rate limit, retries, pagination."""

from __future__ import annotations

import logging
import threading
import time
from typing import Any, Iterator

import requests

from .config import Settings

log = logging.getLogger(__name__)


class RateLimiter:
    """Spaces requests evenly so that all threads together stay under `per_minute`."""

    def __init__(self, per_minute: float):
        self.interval = 60.0 / per_minute
        self._next = 0.0
        self._lock = threading.Lock()

    def wait(self) -> None:
        with self._lock:
            now = time.monotonic()
            slot = max(now, self._next)
            self._next = slot + self.interval
        if slot > now:
            time.sleep(slot - now)

    def pause_until(self, wall_clock_epoch: float) -> None:
        """Push every thread's next slot to after a server-side reset time."""
        delay = max(0.0, wall_clock_epoch - time.time()) + 1.0
        with self._lock:
            self._next = max(self._next, time.monotonic() + delay)


class AlpacaError(RuntimeError):
    def __init__(self, message: str, status_code: int | None = None):
        super().__init__(message)
        self.status_code = status_code


class AlpacaClient:
    def __init__(self, settings: Settings, per_minute: float = 190, max_retries: int = 6):
        self.settings = settings
        self.limiter = RateLimiter(per_minute)
        self.max_retries = max_retries
        self._local = threading.local()

    @property
    def _session(self) -> requests.Session:
        s = getattr(self._local, "session", None)
        if s is None:
            s = requests.Session()
            s.headers.update(
                {
                    "APCA-API-KEY-ID": self.settings.key_id,
                    "APCA-API-SECRET-KEY": self.settings.secret_key,
                    "Accept": "application/json",
                }
            )
            self._local.session = s
        return s

    def get(self, url: str, params: dict[str, Any] | None = None) -> Any:
        for attempt in range(self.max_retries + 1):
            self.limiter.wait()
            try:
                r = self._session.get(url, params=params, timeout=60)
            except requests.RequestException as e:
                if attempt == self.max_retries:
                    raise AlpacaError(f"GET {url} failed: {e}") from e
                time.sleep(min(60, 2**attempt))
                continue
            if r.status_code == 429:
                reset = r.headers.get("X-Ratelimit-Reset")
                self.limiter.pause_until(float(reset) if reset else time.time() + 60)
                log.warning("rate limited, pausing until reset")
                continue
            if r.status_code >= 500 and attempt < self.max_retries:
                time.sleep(min(60, 2**attempt))
                continue
            if r.status_code >= 400:
                raise AlpacaError(f"GET {url} {params} -> {r.status_code}: {r.text[:300]}", r.status_code)
            return r.json()
        raise AlpacaError(f"GET {url} {params}: retries exhausted")

    def send(self, method: str, url: str, json: Any = None, params: dict[str, Any] | None = None) -> Any:
        """One POST / DELETE / PATCH. Not retried (an order must not be sent twice), except after a 429,
        which the server answers before doing anything."""
        for _ in range(3):
            self.limiter.wait()
            try:
                r = self._session.request(method, url, json=json, params=params, timeout=30)
            except requests.RequestException as e:
                raise AlpacaError(f"{method} {url} failed: {e}") from e
            if r.status_code == 429:
                reset = r.headers.get("X-Ratelimit-Reset")
                self.limiter.pause_until(float(reset) if reset else time.time() + 60)
                continue
            if r.status_code >= 400:
                raise AlpacaError(f"{method} {url} -> {r.status_code}: {r.text[:300]}", r.status_code)
            return r.json() if r.content else None
        raise AlpacaError(f"{method} {url}: rate limited")

    # --- trading API -------------------------------------------------------
    def account(self) -> dict:
        return self.get(f"{self.settings.trading_url}/v2/account")

    def calendar(self, start: str, end: str) -> list[dict]:
        return self.get(f"{self.settings.trading_url}/v2/calendar", {"start": start, "end": end})

    def asset(self, symbol: str) -> dict:
        return self.get(f"{self.settings.trading_url}/v2/assets/{symbol}")

    # --- market data -------------------------------------------------------
    def stock_bars(
        self,
        symbol: str,
        timeframe: str,
        start: str,
        end: str,
        adjustment: str = "all",
        feed: str = "sip",
    ) -> Iterator[dict]:
        """Yield raw bar dicts for one symbol, following page tokens."""
        params: dict[str, Any] = {
            "symbols": symbol,
            "timeframe": timeframe,
            "start": start,
            "end": end,
            "adjustment": adjustment,
            "feed": feed,
            "limit": 10000,
            "sort": "asc",
        }
        url = f"{self.settings.data_url}/v2/stocks/bars"
        while True:
            body = self.get(url, params)
            yield from (body.get("bars") or {}).get(symbol) or []
            token = body.get("next_page_token")
            if not token:
                return
            params["page_token"] = token
