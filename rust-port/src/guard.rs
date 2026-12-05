use std::collections::HashMap;

/// Repetition detection, a pre-cap wrap-up nudge, and a final tool-round circuit breaker.
pub struct Guard {
    max_rounds: usize,
    nudge_before: usize,
    round: usize,
    seen: HashMap<(String, String), usize>,
    nudged: bool,
}

impl Guard {
    pub fn new(max_rounds: usize) -> Self {
        Self::with_nudge(max_rounds, 2)
    }

    pub fn with_nudge(max_rounds: usize, nudge_before: usize) -> Self {
        Self {
            max_rounds: max_rounds.max(1),
            nudge_before,
            round: 0,
            seen: HashMap::new(),
            nudged: false,
        }
    }

    /// Advances the loop round and reports whether another provider request is allowed.
    pub fn next_round(&mut self) -> bool {
        self.round += 1;
        self.round <= self.max_rounds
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

    /// Adds a repeated-command warning to an unchanged tool result.
    pub fn check(&mut self, command: &str, output: &str) -> String {
        let count = self
            .seen
            .entry((command.to_owned(), output.to_owned()))
            .and_modify(|count| *count += 1)
            .or_insert(1);
        if *count == 1 {
            return output.to_owned();
        }
        format!(
            "{output}\n(warning: you already ran this exact command with the same result — this is round {count} of it. Repeating it wastes rounds; diagnose why and take a different approach.)"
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
    fn max_rounds_has_a_minimum_of_one() {
        let mut guard = Guard::new(0);
        assert!(guard.next_round());
        assert!(!guard.next_round());
    }
}
