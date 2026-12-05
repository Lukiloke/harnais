import json
import os
import sys


def load_env(path: str = ".env") -> None:
    """Fill missing os.environ entries from a KEY=value .env file."""
    try:
        with open(path) as f:
            for line in f:
                line = line.strip()
                if not line or line.startswith("#") or "=" not in line:
                    continue
                key, _, value = line.partition("=")
                os.environ.setdefault(key.strip(), value.strip().strip('"').strip("'"))
    except OSError:
        pass  # no .env file is fine


load_env()
try:
    with open("config.json") as f:
        cfg = json.load(f)
except (OSError, json.JSONDecodeError) as e:
    sys.exit(f"config.json is missing or invalid: {e}")

THINK_ARG = cfg.get("thinking_arg", "reasoning_effort")  # body field your provider reads
MAX_ROUNDS = cfg.get("max_tool_rounds", 30)  # hard cap; the Guard nudges before it
LEVELS = ["off", "low", "medium", "high"]
