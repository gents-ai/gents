use anyhow::Context;
use gents_inference::inference_observation::{InferenceKey, InferenceSnapshot};

const INFERENCE_ACTIVITY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

impl crate::client_runtime::ClientRuntime {
    fn inference_activity_post(&self, url: url::Url) -> net::http::RequestBuilder {
        self.inference_activity_client
            .post(url)
            .timeout(INFERENCE_ACTIVITY_TIMEOUT)
    }

    pub async fn read_inference_activity(
        &self,
        key: &InferenceKey,
    ) -> anyhow::Result<Option<crate::client_runtime::ObservedActivity>> {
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
        let mut url = url::Url::parse(graphql)?;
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
        let mut response = endpoint
            .send_resolving(|endpoint| {
                endpoint.authorize(self.inference_activity_post(url.clone()).json(key))
            })
            .await?
            .map_err(|error| {
                let message = error.to_string();
                gents_store::client_error::BridgeError::runtime_http_error(error, message)
            })?;
        if response.status() == net::http::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if matches!(
            response.status(),
            net::http::StatusCode::UNAUTHORIZED | net::http::StatusCode::FORBIDDEN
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
            gents_inference::inference_observation::InferenceActivity::Compacting => {
                crate::client_runtime::InferenceActivity::Compacting
            }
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
            gents_inference::inference_observation::InferenceActivity::CreditsRequired => {
                crate::client_runtime::InferenceActivity::CreditsRequired
            }
        };
        let observation = crate::client_runtime::InferenceObservation {
            target,
            turn: snapshot.turn as u64,
            attempt: u64::from(snapshot.attempt),
            sequence: snapshot.sequence,
            observed_at: 0,
            activity,
            refused_model: snapshot.refused_model,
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
    use crate::client_test_support::mock_server::matchers::method;
    use crate::client_test_support::mock_server::{Mock, MockServer, ResponseTemplate};
    use crate::tests::support::boot_core;

    #[nuclei::test]
    async fn inference_activity_requests_do_not_follow_redirects() {
        let (core, _directory) = boot_core().await;
        let target = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&target)
            .await;
        let redirect = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(307).insert_header("Location", target.uri()))
            .mount(&redirect)
            .await;

        let response = core
            .inference_activity_post(url::Url::parse(&redirect.uri()).unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), net::http::StatusCode::TEMPORARY_REDIRECT);
        assert!(target.received_requests().await.unwrap().is_empty());
        core.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn inference_activity_requests_keep_the_two_second_bound() {
        let (core, _directory) = boot_core().await;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).hang())
            .mount(&server)
            .await;

        let error = core
            .inference_activity_post(url::Url::parse(&server.uri()).unwrap())
            .send()
            .await
            .unwrap_err();
        assert!(error.is_timeout(), "{error}");
        core.shutdown().await.unwrap();
    }
}
