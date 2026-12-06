use anyhow::Context;
use std::time::Duration;

/// A runtime answers an activity read at once; a slow or hung one must not hold
/// the observation open.
const INFERENCE_ACTIVITY_TIMEOUT: Duration = Duration::from_secs(2);
use gents_inference::inference_observation::{InferenceKey, InferenceSnapshot};

impl crate::client_runtime::ClientRuntime {
    pub async fn read_inference_activity(
        &self,
        key: &InferenceKey,
    ) -> anyhow::Result<Option<crate::client_runtime::InferenceActivity>> {
        let target = crate::client_runtime::InferenceTarget {
            node: key.node.clone(),
            session: key.session.clone(),
            request: key.request.clone(),
            generation: key.generation.clone(),
        };
        let epoch = self
            .begin_inference_observation(&target)
            .context("inference observation capacity reached")?;
        let started = std::time::Instant::now();
        let endpoint = self
            .operator_observation_graphql(&key.node)
            .context("runtime connection is unavailable")?;
        let graphql = endpoint.url();
        let mut url = reqwest::Url::parse(graphql)?;
        anyhow::ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "invalid runtime endpoint"
        );
        let base = url
            .path()
            .strip_suffix("/api/v0/graphql")
            .context("invalid runtime GraphQL endpoint")?;
        url.set_path(&format!(
            "{base}{}",
            gents_inference::inference_observation::INFERENCE_ACTIVITY_PATH
        ));
        let client = self.inference_client();
        let mut response = endpoint
            .send_resolving(|endpoint| {
                Ok(endpoint
                    .authorize(client.post(url.clone()).json(key))?
                    .timeout(INFERENCE_ACTIVITY_TIMEOUT))
            })
            .await?
            .map_err(|error| {
                let message = error.to_string();
                gents_store::client_error::BridgeError::runtime_http_error(error, message)
            })?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if matches!(
            response.status(),
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
        ) {
            let status = response.status();
            let body = response.bytes().await.unwrap_or_default();
            if let Some(update) =
                gents_store::client_error::BridgeError::home_refusal(status, &body)
            {
                return Err(update.into());
            }
            return Err(gents_store::client_error::BridgeError::new(
                gents_store::client_error::BridgeErrorCode::PermissionDenied,
                "Access was denied. Check this client's permissions with the runtime owner.",
            )
            .into());
        }
        anyhow::ensure!(
            response.status().is_success(),
            "runtime inference activity is unavailable"
        );
        anyhow::ensure!(
            response
                .content_length()
                .is_none_or(|length| length <= 8192),
            "runtime inference activity is too large"
        );
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| {
            let message = error.to_string();
            gents_store::client_error::BridgeError::runtime_http_error(error, message)
        })? {
            anyhow::ensure!(
                body.len().saturating_add(chunk.len()) <= 8192,
                "runtime inference activity is too large"
            );
            body.extend_from_slice(&chunk);
        }
        let snapshot: InferenceSnapshot = serde_json::from_slice(&body)?;
        anyhow::ensure!(
            snapshot.node == key.node
                && snapshot.session == key.session
                && snapshot.request == key.request
                && snapshot.generation == key.generation,
            "runtime inference activity has a different target"
        );
        let activity = match snapshot.activity {
            gents_inference::inference_observation::InferenceActivity::AwaitingProvider => {
                crate::client_runtime::InferenceActivity::AwaitingProvider
            }
            gents_inference::inference_observation::InferenceActivity::Working => {
                crate::client_runtime::InferenceActivity::Working
            }
            gents_inference::inference_observation::InferenceActivity::Waiting => {
                crate::client_runtime::InferenceActivity::Waiting
            }
            gents_inference::inference_observation::InferenceActivity::Retrying => {
                crate::client_runtime::InferenceActivity::Retrying
            }
        };
        let observation = crate::client_runtime::InferenceObservation {
            target,
            turn: snapshot.turn as u64,
            attempt: u64::from(snapshot.attempt),
            sequence: snapshot.sequence,
            observed_at: 0,
            activity,
        };
        Ok(self.finish_inference_observation(
            epoch,
            observation,
            started.elapsed().as_millis() as u64,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_store::client_journal::paths::DesktopPaths;

    /// A runtime whose endpoint is `server`, connected the way the delta path
    /// connects one.
    async fn runtime(
        server: &wiremock::MockServer,
    ) -> (
        crate::client_runtime::ClientRuntime,
        String,
        tempfile::TempDir,
    ) {
        let home = tempfile::tempdir().unwrap();
        let core = crate::client_runtime::ClientRuntime::start_with_paths_and_options(
            DesktopPaths::from_root(home.path()),
            crate::client_test_support::file_journal_options(),
        )
        .await
        .unwrap();
        let node_did = core.node_identity().did().to_owned();
        let runtime_home = home.path().join("runtime");
        std::fs::create_dir_all(&runtime_home).unwrap();
        let graphql = format!("{}/api/v0/graphql", server.uri());
        std::fs::write(
            runtime_home.join("runtime.json"),
            serde_json::json!({
                "graphql": graphql, "node_name": "Activity test", "node_did": node_did,
                "p2p_transport": "pinc"
            })
            .to_string(),
        )
        .unwrap();
        let runtime_key =
            crate::client_test_support::RuntimeKey::of_principal(core.node_identity());
        crate::client_test_support::runtime_metadata(server, &runtime_key).await;
        core.connect_runtime(gents_protocol::runtime_connection::RuntimeConnection {
            node_did: node_did.clone(),
            label: "Activity test".to_string(),
            graphql: graphql.clone(),
            local_node_home: Some(runtime_home.to_str().unwrap().to_string()),
            access_request: None,
            access_state: None,
        })
        .await
        .unwrap();
        (core, node_did, home)
    }

    fn key(node: &str) -> InferenceKey {
        InferenceKey {
            node: node.to_owned(),
            session: "session".into(),
            request: "request".into(),
            generation: "generation".into(),
        }
    }

    /// The shared client refuses redirects: a runtime that answers a read with
    /// one must not be followed, or the signed request would reach a host the
    /// client never bound.
    #[tokio::test]
    async fn a_redirect_is_refused_rather_than_followed() {
        let server = wiremock::MockServer::start().await;
        let (core, node_did, _home) = runtime(&server).await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/elsewhere"))
            .respond_with(wiremock::ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/inference/activity"))
            .respond_with(
                wiremock::ResponseTemplate::new(302)
                    .insert_header("location", format!("{}/elsewhere", server.uri())),
            )
            .expect(1)
            .mount(&server)
            .await;
        assert!(core.read_inference_activity(&key(&node_did)).await.is_err());
        server.verify().await;
        std::sync::Arc::new(core).shutdown().await.unwrap();
    }

    /// The per-request bound still applies with the pooled client: a runtime
    /// that never answers must not hold the read open.
    #[tokio::test]
    async fn the_two_second_bound_still_applies() {
        let server = wiremock::MockServer::start().await;
        let (core, node_did, _home) = runtime(&server).await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/inference/activity"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_delay(std::time::Duration::from_secs(10)),
            )
            .mount(&server)
            .await;
        let started = std::time::Instant::now();
        assert!(core.read_inference_activity(&key(&node_did)).await.is_err());
        let elapsed = started.elapsed();
        assert!(
            elapsed >= INFERENCE_ACTIVITY_TIMEOUT && elapsed < std::time::Duration::from_secs(8),
            "the read stops at its bound: {elapsed:?}"
        );
        std::sync::Arc::new(core).shutdown().await.unwrap();
    }
}
