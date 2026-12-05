"""Smart loop guard for agent tool loops.

Replaces a bare round cap with four layers:
  1. Repetition detection — running the exact same command with the same
     result again is flagged in the tool output, so the model changes
     approach instead of looping.
  2. Wrap-up nudge — shortly before the round budget runs out, the model is
     told to finish and summarize what it has, rather than being cut off
     mid-task.
  3. Progress-based extension — past the budget, the guard checks whether
     the agent is still finding new ground (most recent tool results were
     novel, i.e. never seen before). Deep tasks like reverse engineering
     legitimately need far more rounds than a quick fix; a progressing
     agent gets its budget extended instead of being killed mid-work.
  4. Hard cap — extension stops at 3x the base budget (last-resort circuit
     breaker), and a stuck agent (repeating results) is never extended.
"""
import hashlib
from collections import deque


class Guard:
    def __init__(self, max_rounds: int, nudge_before: int = 2):
        self.base_rounds = max(1, max_rounds)
        self.max_rounds = self.base_rounds      # current budget (grows)
        self.hard_cap = self.base_rounds * 3    # never extended beyond this
        self.nudge_before = nudge_before
        self.round = 0
        self.seen: dict[str, int] = {}          # command+result hash -> count
        self.nudged = False
        self.recent_novel: deque[bool] = deque(maxlen=5)  # novelty of last results

    def next_round(self) -> bool:
        """Call at the top of each round. False when the budget is exhausted
        and no extension is warranted."""
        self.round += 1
        if self.round <= self.max_rounds:
            return True
        if self.round <= self.hard_cap and self._progressing():
            self.max_rounds += self.base_rounds  # fresh budget: still exploring
            self.nudged = False                  # allow a wrap-up near the new cap
            return True
        return False

    def _progressing(self) -> bool:
        """True if at least half of the recent tool results were novel
        (never seen before). Empty history counts as not progressing —
        a brand-new agent that produced nothing novel gets no extension."""
        if not self.recent_novel:
            return False
        return sum(self.recent_novel) * 2 >= len(self.recent_novel)

    def wrap_up_needed(self) -> str | None:
        """System nudge to inject once, when close to the budget's end."""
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
        self.recent_novel.append(count == 1)
        if count == 1:
            return output
        note = ("(warning: you already ran this exact command with the same "
                f"result — this is round {count} of it. Repeating it wastes "
                "rounds; diagnose why and take a different approach.)")
        return f"{output}\n{note}"
