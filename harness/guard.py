"""Smart loop guard for agent tool loops.

Replaces a bare round cap with three layers:
  1. Repetition detection — running the exact same command with the same
     result again is flagged in the tool output, so the model changes
     approach instead of looping.
  2. Wrap-up nudge — shortly before the round cap, the model is told to
     finish and summarize what it has, rather than being cut off mid-task.
  3. Hard cap — still there as the last-resort circuit breaker, but the
     model has been nudged and should rarely hit it cold.
"""
import hashlib


class Guard:
    def __init__(self, max_rounds: int, nudge_before: int = 2):
        self.max_rounds = max(1, max_rounds)
        self.nudge_before = nudge_before
        self.round = 0
        self.seen: dict[str, int] = {}   # command+result hash -> count
        self.nudged = False

    def next_round(self) -> bool:
        """Call at the top of each round. False when the hard cap is reached."""
        self.round += 1
        return self.round <= self.max_rounds

    def wrap_up_needed(self) -> str | None:
        """System nudge to inject once, when close to the cap."""
        if self.nudged or self.round < self.max_rounds - self.nudge_before:
            return None
        self.nudged = True
        remaining = self.max_rounds - self.round + 1
        return (f"You have {remaining} tool round(s) left before you are stopped. "
                "Do not start new lines of work. Finish now: complete or safely "
                "abandon the current step and give your final summary of what "
                "you did and the result.")

    def check(self, command: str, output: str) -> str:
        """Augment a tool result with a warning if this exact command+result
        was already seen — the strongest signal of a stuck loop."""
        key = hashlib.sha256(f"{command}\x00{output}".encode()).hexdigest()
        count = self.seen.get(key, 0) + 1
        self.seen[key] = count
        if count == 1:
            return output
        note = ("(warning: you already ran this exact command with the same "
                f"result — this is round {count} of it. Repeating it wastes "
                "rounds; diagnose why and take a different approach.)")
        return f"{output}\n{note}"
