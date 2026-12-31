use super::*;
use gents_lean_vocab::families::session_recap_observation as family;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::session::{SessionObservation, SessionRecap, SessionRequestObservation};

fn recap_for(request: u64) -> SessionRecap {
    SessionRecap {
        text: "Parser fixed. Next, say whether to ship.".into(),
        at: "2030-01-01T00:00:03Z".into(),
        request_id: request.to_string(),
    }
}

#[test]
fn recap_need_and_write_fence_follow_the_model() {
    family::replay::<RequestLifecycleState>(|case| {
        let observation = SessionObservation {
            last_activity_at: "2030-01-01T00:00:00Z".into(),
            preview: Some("Question".into()),
            reply_preview: case.visible_reply.then(|| "Reply".to_owned()),
            latest_request: Some(SessionRequestObservation {
                request_doc_id: "1".into(),
                request_id: "2".into(),
                lifecycle_state: case.state,
            }),
            recap: case.previous.map(recap_for),
        };
        let need = match recap_need(
            Some(&observation),
            &case.doc.to_string(),
            &case.request.to_string(),
        ) {
            RecapNeed::Needed { .. } => "needed",
            RecapNeed::NoVisibleReply => "no_visible_reply",
            RecapNeed::Superseded => "superseded",
            RecapNeed::SessionUnreadable => unreachable!("an observation was given"),
        };
        let written = observe_recap(&observation, &case.doc.to_string(), recap_for(case.request))
            .unwrap_or(observation);
        family::Output {
            need: need.into(),
            recap: written
                .recap
                .map(|recap| recap.request_id.parse().expect("a numeric request id")),
        }
    });
}
