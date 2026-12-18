use crate::loop_stream::LoopStopReason;

/// Lean `RequestEndReason.resolve`: why a run that produced its reply still
/// ended, as the request records it. A run the loop stopped for a failure never
/// reaches this owner: its failure reason is already the request's account.
pub fn request_end_reason(stop: Option<LoopStopReason>) -> Option<&'static str> {
    stop.map(|_| "turn_budget")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The family names the stop reasons the way the owner does, which stays
    /// stable while the Rust enum keeps its longer name.
    #[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum ModelStop {
        TurnBudget,
    }

    impl From<ModelStop> for LoopStopReason {
        fn from(stop: ModelStop) -> Self {
            match stop {
                ModelStop::TurnBudget => LoopStopReason::TurnBudget,
            }
        }
    }

    /// The one place the owner's ending rule meets the loop: every case the
    /// family emits, run through the mapping the request's terminal write reads.
    #[test]
    fn generated_request_end_reason_matches_the_lean_owner() {
        use gents_lean_vocab::families::request_end_reason as family;

        family::replay::<ModelStop>(|input| family::Observation {
            reason: request_end_reason(input.stop.map(Into::into)).map(str::to_owned),
        });
    }
}
