use std::time::Duration;

use gents_store::drop_cleanup::DropCleanup;
use serde_json::Value;

use super::{send_request, Request};

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(serde::Deserialize))]
#[cfg_attr(test, serde(rename_all = "snake_case"))]
pub(super) enum Event {
    Register,
    Close,
    Abandon,
}

#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Serialize))]
#[cfg_attr(test, serde(rename_all = "snake_case"))]
pub(super) enum Action {
    Arm,
    Reject,
    Disarm,
    Retain,
    Send,
}

pub(super) fn decide(
    event: Event,
    armed: bool,
    origin_allowed: bool,
    room: bool,
    confirmed: bool,
) -> Action {
    match event {
        Event::Register if !armed && origin_allowed && room => Action::Arm,
        Event::Register => Action::Reject,
        Event::Close if armed && confirmed => Action::Disarm,
        Event::Abandon if armed => Action::Send,
        Event::Close | Event::Abandon => Action::Retain,
    }
}

pub(super) struct CancelOnDrop {
    coordinate: String,
    client: reqwest::Client,
    timeout: Duration,
    request: Option<Request>,
    cleanup: DropCleanup,
}

impl CancelOnDrop {
    pub(super) fn new(
        coordinate: String,
        client: reqwest::Client,
        timeout: Duration,
        request: Request,
    ) -> Self {
        Self {
            coordinate,
            client,
            timeout,
            request: Some(request),
            cleanup: DropCleanup::current(),
        }
    }

    pub(super) fn acknowledge(&mut self, output: &mut Value) {
        let confirmed = output
            .as_object_mut()
            .and_then(|object| object.remove("http_cancel_complete"))
            .is_some_and(|value| value == Value::Bool(true));
        if decide(
            Event::Close,
            self.request.is_some(),
            false,
            false,
            confirmed,
        ) == Action::Disarm
        {
            self.request = None;
        }
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if decide(Event::Abandon, self.request.is_some(), false, false, false) != Action::Send {
            return;
        }
        let request = self.request.take().expect("armed HTTP cancellation");
        let client = self.client.clone();
        let coordinate = self.coordinate.clone();
        let timeout = self.timeout;
        self.cleanup.spawn(async move {
            match tokio::time::timeout(timeout, send_request(&client, request)).await {
                Ok(Ok(response)) if response.status().is_success() => {}
                Ok(Ok(response)) => tracing::warn!(
                    plugin = %coordinate,
                    status = %response.status(),
                    "plugin HTTP cancellation returned an error status"
                ),
                Ok(Err(error)) => tracing::warn!(
                    plugin = %coordinate,
                    %error,
                    "plugin HTTP cancellation could not be sent"
                ),
                Err(_) => {
                    tracing::warn!(plugin = %coordinate, "plugin HTTP cancellation timed out")
                }
            }
        });
    }
}
