use tauri::State;

use crate::commands::observe_question;
use crate::state::{current_core, DesktopAppState};
use crate::types::{QuestionObservation, QuestionObservationRequest};
use gents_store::client_error::BridgeError;

#[tauri::command]
pub async fn desktop_question_observe(
    request: QuestionObservationRequest,
    state: State<'_, DesktopAppState>,
) -> Result<Option<QuestionObservation>, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    crate::runtime_setup::run_bridge_on_edge(async move {
        observe_question(core.as_ref(), &request)
            .await
            .map_err(|error| BridgeError::untyped(error.to_string()))
    })
    .await
}
