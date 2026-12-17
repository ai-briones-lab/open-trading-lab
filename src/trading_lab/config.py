"""Settings, all taken from the environment (or an env file), never from the repository."""

from __future__ import annotations

import os
import shlex
from dataclasses import dataclass
from pathlib import Path

DATA_ENV = "TRADING_LAB_DATA"
ENV_FILE_ENV = "ALPACA_ENV_FILE"


def load_env_file(path: str | os.PathLike) -> None:
    """Read KEY=VALUE lines (optionally prefixed with `export`) into os.environ.

    Variables already set in the environment win over the file.
    """
    for raw in Path(path).read_text().splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("export "):
            line = line[len("export "):].strip()
        key, sep, value = line.partition("=")
        if not sep:
            continue
        value = value.strip()
        if value[:1] in ("'", '"'):
            value = shlex.split(value)[0] if value else ""
        os.environ.setdefault(key.strip(), value)


@dataclass(frozen=True)
class Settings:
    key_id: str
    secret_key: str
    data_dir: Path
    trading_url: str = "https://paper-api.alpaca.markets"
    data_url: str = "https://data.alpaca.markets"

    @classmethod
    def from_env(cls, env_file: str | None = None, data_dir: str | None = None) -> "Settings":
        env_file = env_file or os.environ.get(ENV_FILE_ENV)
        if env_file:
            load_env_file(env_file)
        missing = [k for k in ("APCA_API_KEY_ID", "APCA_API_SECRET_KEY") if not os.environ.get(k)]
        if missing:
            raise SystemExit(
                f"Missing {', '.join(missing)}: set them, or point {ENV_FILE_ENV} / --env-file at a file holding them."
            )
        data = data_dir or os.environ.get(DATA_ENV)
        if not data:
            raise SystemExit(f"Set {DATA_ENV} (or pass --data-dir) to the folder where market data is stored.")
        return cls(
            key_id=os.environ["APCA_API_KEY_ID"],
            secret_key=os.environ["APCA_API_SECRET_KEY"],
            data_dir=Path(data),
            trading_url=os.environ.get("APCA_API_BASE_URL", cls.trading_url).rstrip("/"),
            data_url=os.environ.get("APCA_API_DATA_URL", cls.data_url).rstrip("/"),
        )
