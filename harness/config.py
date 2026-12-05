import json
import os
import sys


def _config_candidates() -> list[str]:
    """Where config.json/.env may live: cwd, next to the executable, ~/.config/harnais."""
    home = os.path.expanduser("~/.config/harnais")
    cands = [os.getcwd()]
    if getattr(sys, "frozen", False) or "__compiled__" in globals():  # Nuitka
        cands.append(os.path.dirname(os.path.abspath(sys.argv[0])))
    cands.append(home)
    return cands


def _find(name: str) -> str | None:
    for d in _config_candidates():
        p = os.path.join(d, name)
        if os.path.isfile(p):
            return p
    return None


def load_env() -> None:
    """Fill missing os.environ entries from a KEY=value .env file."""
    path = _find(".env")
    if not path:
        return
    try:
        with open(path) as f:
            for line in f:
                line = line.strip()
                if not line or line.startswith("#") or "=" not in line:
                    continue
                key, _, value = line.partition("=")
                os.environ.setdefault(key.strip(), value.strip().strip('"').strip("'"))
    except OSError:
        pass  # unreadable .env is fine


def _first_run_wizard() -> dict:
    """No config found — ask the user for provider info and write one."""
    print("Welcome to hArnaïs! No config found — let's set you up (saved to ~/.config/harnais).\n")
    try:
        base_url = input("API base URL [https://api.openai.com/v1]: ").strip() or "https://api.openai.com/v1"
        model = input("Model name [gpt-4o-mini]: ").strip() or "gpt-4o-mini"
        api_key = ""
        while not api_key:
            api_key = input("API key: ").strip()
            if not api_key:
                print("API key is required.")
    except (EOFError, KeyboardInterrupt):
        sys.exit("\nSetup cancelled. Create ~/.config/harnais/config.json manually or rerun in a terminal.")
    cfg_out = {
        "base_url": base_url,
        "model": model,
        "max_tool_rounds": 30,
        "thinking_level": "off",
        "permissions": "allow",
    }
    d = os.path.expanduser("~/.config/harnais")
    os.makedirs(d, exist_ok=True)
    with open(os.path.join(d, "config.json"), "w") as f:
        json.dump(cfg_out, f, indent=2)
    with open(os.path.join(d, ".env"), "w") as f:
        f.write(f"HARNESS_API_KEY={api_key}\n")
    os.chmod(os.path.join(d, ".env"), 0o600)
    os.environ.setdefault("HARNESS_API_KEY", api_key)  # make it work this same launch
    print(f"\nDone. Config: {d}/config.json · API key: {d}/.env (chmod 600)")
    print("You can edit these anytime. Starting hArnaïs…\n")
    return cfg_out


load_env()
_cfg_path = _find("config.json")
_cfg_global = os.path.join(os.path.expanduser("~/.config/harnais"), "config.json")
try:
    cfg = {}
    if _cfg_path is None and not os.path.isfile(_cfg_global):
        if "--headless" in sys.argv:
            sys.exit("config.json not found — run harnais once interactively to set it up.")
        cfg = _first_run_wizard()
    else:
        # merge: global first, then local overrides it field by field
        for path in (_cfg_global, _cfg_path):
            if path and os.path.isfile(path):
                with open(path) as f:
                    cfg.update(json.load(f))
except (OSError, json.JSONDecodeError) as e:
    looked = ", ".join(_config_candidates())
    sys.exit(f"config.json not found or invalid (looked in: {looked}): {e}")

THINK_ARG = cfg.get("thinking_arg", "reasoning_effort")  # body field your provider reads
MAX_ROUNDS = cfg.get("max_tool_rounds", 30)  # hard cap; the Guard nudges before it
LEVELS = ["off", "low", "medium", "high"]
