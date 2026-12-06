use std::collections::{HashMap, VecDeque};

/// Repetition detection, a pre-cap wrap-up nudge, and a final tool-round circuit breaker.
pub struct Guard {
    round: usize,
    base_rounds: usize,
    max_rounds: usize,
    nudge_before: usize,
    seen: HashMap<(String, String), usize>,
    /// Novelty of the most recent tool results, like Python's `recent_novel`.
    recent_novel: VecDeque<bool>,
    nudged: bool,
}

impl Guard {
    pub fn new(max_rounds: usize) -> Self {
        Self::with_nudge(max_rounds, 2)
    }

    pub fn with_nudge(max_rounds: usize, nudge_before: usize) -> Self {
        Self {
            round: 0,
            base_rounds: max_rounds.max(1),
            max_rounds: max_rounds.max(1),
            nudge_before,
            seen: HashMap::new(),
            recent_novel: VecDeque::new(),
            nudged: false,
        }
    }

    /// Advances the loop round and reports whether another provider request is allowed.
    pub fn next_round(&mut self) -> bool {
        self.round = self.round.saturating_add(1);
        if self.round <= self.max_rounds {
            return true;
        }
        if self.round <= self.base_rounds.saturating_mul(3) && self.progressing() {
            self.max_rounds = self
                .max_rounds
                .saturating_add(self.base_rounds)
                .min(self.base_rounds.saturating_mul(3));
            self.nudged = false;
            return true;
        }
        false
    }

    /// Returns the one-shot system message when the hard cap is close.
    pub fn wrap_up_needed(&mut self) -> Option<String> {
        if self.nudged || self.round < self.max_rounds.saturating_sub(self.nudge_before) {
            return None;
        }
        self.nudged = true;
        let remaining = self.max_rounds.saturating_sub(self.round) + 1;
        Some(format!(
            "You have {remaining} tool round(s) left before you are stopped. Do not start new lines of work. Finish now: complete or safely abandon the current step and give your final summary of what you did and the result."
        ))
    }

    /// At least half of the five most recent results must be novel, matching
    /// the reference implementation. One new result after a repeated tail is
    /// not enough evidence that the run is still making progress.
    fn progressing(&self) -> bool {
        if self.recent_novel.is_empty() {
            return false;
        }
        self.recent_novel.iter().filter(|novel| **novel).count() * 2 >= self.recent_novel.len()
    }

    /// Adds a repeated-command warning to an unchanged tool result and
    /// records whether this result is new for progress-based round extensions.
    pub fn check(&mut self, command: &str, output: &str) -> String {
        let count = self
            .seen
            .entry((command.to_owned(), output.to_owned()))
            .and_modify(|count| *count += 1)
            .or_insert(1);
        let is_novel = *count == 1;
        self.recent_novel.push_back(is_novel);
        while self.recent_novel.len() > 5 {
            self.recent_novel.pop_front();
        }
        if is_novel {
            return output.to_owned();
        }
        format!(
            "{output}\n(warning: you already ran this exact command with the same result: this is round {count} of it. Repeating it wastes rounds; diagnose why and take a different approach.)"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_once_near_the_cap_and_stops_at_the_hard_cap() {
        let mut guard = Guard::new(4);
        assert!(guard.next_round());
        assert!(guard.wrap_up_needed().is_none());
        assert!(guard.next_round());
        assert!(guard
            .wrap_up_needed()
            .unwrap()
            .contains("3 tool round(s) left"));
        assert!(guard.wrap_up_needed().is_none());
        assert!(guard.next_round());
        assert!(guard.wrap_up_needed().is_none());
        assert!(guard.next_round());
        assert!(!guard.next_round());
    }

    #[test]
    fn warns_only_on_exact_command_and_output_repetition() {
        let mut guard = Guard::new(10);
        assert_eq!(guard.check("pwd", "/work"), "/work");
        assert!(guard
            .check("pwd", "/work")
            .contains("warning: you already ran"));
        assert_eq!(guard.check("pwd", "/other"), "/other");
    }

    #[test]
    fn stops_at_base_budget_when_stuck() {
        let mut guard = Guard::new(5);
        for _ in 0..5 {
            assert!(guard.next_round());
            guard.check("cmd", "same");
        }
        assert!(!guard.next_round());
    }

    #[test]
    fn does_not_extend_when_no_tool_result_was_observed() {
        let mut guard = Guard::new(2);
        assert!(guard.next_round());
        assert!(guard.next_round());
        assert!(!guard.next_round());
    }

    #[test]
    fn extends_while_recent_results_are_novel_until_three_times_base() {
        let mut guard = Guard::new(5);
        let mut admitted = 0;
        while guard.next_round() {
            admitted += 1;
            guard.check("cmd", &format!("result-{admitted}"));
        }
        assert_eq!(admitted, 15);
        assert!(!guard.next_round());
    }

    #[test]
    fn a_repeated_tail_does_not_earn_an_extension_from_older_novel_results() {
        // The old check asked whether *any* result had ever been novel, so a
        // single early discovery kept extending a run that then repeated the
        // same result. Progress is measured on the recent window instead.
        // The window fills up with repeats: two novel results out of five is
        // below half, so the budget must not be extended.
        let mut guard = Guard::new(5);
        for output in ["first", "same", "same", "same", "same"] {
            assert!(guard.next_round());
            guard.check("cmd", output);
        }
        assert!(
            !guard.next_round(),
            "one novel result among repeated ones must not extend the budget"
        );
    }

    #[test]
    fn progress_extension_requires_at_least_half_novel_results() {
        let mut guard = Guard::new(4);
        for output in ["new-a", "new-b", "same", "same"] {
            assert!(guard.next_round());
            guard.check("cmd", output);
        }
        assert!(guard.next_round());
        assert_eq!(guard.max_rounds, 8);
        for _ in guard.round..8 {
            assert!(guard.next_round());
            guard.check("cmd", "same");
        }
        assert!(
            !guard.next_round(),
            "repeated-only tail earned another budget"
        );
    }

    #[test]
    fn extension_resets_the_one_shot_wrap_up_nudge_for_the_new_budget() {
        let mut guard = Guard::new(6);
        for round in 1..=6 {
            assert!(guard.next_round());
            guard.check("cmd", &format!("result-{round}"));
        }
        assert!(guard.wrap_up_needed().is_some());
        assert!(guard.wrap_up_needed().is_none());
        assert!(guard.next_round());
        assert_eq!(guard.max_rounds, 12);
        assert!(guard.wrap_up_needed().is_none());
        while guard.round < guard.max_rounds - 2 {
            assert!(guard.next_round());
            guard.check("cmd", &format!("result-{}", guard.round));
        }
        assert!(guard.wrap_up_needed().is_some());
    }

    #[test]
    fn max_rounds_has_a_minimum_of_one() {
        let mut guard = Guard::new(0);
        assert!(guard.next_round());
        assert!(!guard.next_round());
    }
}
