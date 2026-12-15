use std::sync::Arc;

use gents_loop::session_hook::{RequestWorker, WorkerlessControl, WorkerlessForeground};

/// Records the worker marks a hook takes and releases, as the request's lease
/// would.
#[derive(Default)]
pub struct RecordingWorker {
    kept: std::sync::Mutex<Vec<String>>,
    released: std::sync::Mutex<Vec<String>>,
    answered: std::sync::Mutex<Vec<(String, String)>>,
}

impl RecordingWorker {
    pub fn kept(&self) -> Vec<String> {
        self.kept
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub fn released(&self) -> Vec<String> {
        self.released
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// The calls the hook answered itself and lent the worker for.
    pub fn answered(&self) -> Vec<(String, String)> {
        self.answered
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

impl RequestWorker for RecordingWorker {
    fn keeps_the_worker(&self, internal_call_id: &str, _tool_name: &str, _arguments: &str) {
        self.kept
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(internal_call_id.to_owned());
    }

    fn releases_the_worker(&self, internal_call_id: &str) {
        self.released
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(internal_call_id.to_owned());
    }

    fn released_while<'a>(
        self: Arc<Self>,
        _tool_name: &'a str,
        _arguments: &'a str,
        work: WorkerlessForeground<'a>,
    ) -> WorkerlessForeground<'a> {
        work
    }

    fn released_while_answering<'a>(
        self: Arc<Self>,
        tool_name: &'a str,
        arguments: &'a str,
        work: WorkerlessControl<'a>,
    ) -> WorkerlessControl<'a> {
        self.answered
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push((tool_name.to_owned(), arguments.to_owned()));
        work
    }
}
