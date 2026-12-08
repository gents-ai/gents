/// Lean `RouterSend.action`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::runtime::agent) enum SendAction {
    Stop,
    Reroute,
    WaitForSnapshot,
    Send,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime::agent) struct SendObservation {
    pub(in crate::runtime::agent) admission_closed: bool,
    pub(in crate::runtime::agent) shutdown: bool,
    pub(in crate::runtime::agent) route_changed: bool,
    pub(in crate::runtime::agent) queue_closed: bool,
}

pub(in crate::runtime::agent) fn send_action(observed: SendObservation) -> SendAction {
    if observed.admission_closed || observed.shutdown {
        SendAction::Stop
    } else if observed.route_changed {
        SendAction::Reroute
    } else if observed.queue_closed {
        SendAction::WaitForSnapshot
    } else {
        SendAction::Send
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::families::router_send_action as family;

    #[test]
    fn the_router_send_step_matches_lean() {
        family::replay(|input| {
            send_action(SendObservation {
                admission_closed: input.admission_closed,
                shutdown: input.shutdown,
                route_changed: input.route_changed,
                queue_closed: input.queue_closed,
            })
        });
    }
}
