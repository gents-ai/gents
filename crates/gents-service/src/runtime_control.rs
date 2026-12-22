use gents_protocol::serve_lifecycle::{
    control::{
        RuntimeControlCommand, RuntimeControlReceipt, RuntimeOperation, RUNTIME_CONTROL_PATH,
        RUNTIME_CONTROL_VERSION,
    },
    preparation::RuntimePreparationRefusal,
};
use gents_store::config_client::GraphqlEndpoint;

/// Bound the receipt read from a recorded runtime before decoding it.
const MAX_CONTROL_RECEIPT: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ControlFailure {
    #[error("{message}")]
    Refused {
        reason: RuntimePreparationRefusal,
        message: String,
    },
    #[error(fmt = gents_protocol::error_chain::held)]
    Authorization(#[source] Box<gents_store::config_client::ConfigClientError>),
    #[error(transparent)]
    Transport(#[from] net::Error),
    #[error(transparent)]
    Decode(#[from] serde_json::Error),
    #[error("runtime control receipt is too large")]
    ReceiptTooLarge,
}

impl ControlFailure {
    pub fn reason_in(
        error: &(dyn std::error::Error + 'static),
    ) -> Option<RuntimePreparationRefusal> {
        gents_protocol::error_chain::find_map_source(error, |cause| {
            cause.downcast_ref::<Self>().and_then(Self::reason)
        })
    }

    pub fn reason(&self) -> Option<RuntimePreparationRefusal> {
        match self {
            Self::Refused { reason, .. } => Some(*reason),
            _ => None,
        }
    }

    pub fn is_unsupported(&self) -> bool {
        matches!(
            self,
            Self::Refused {
                reason: RuntimePreparationRefusal::Unsupported,
                ..
            }
        )
    }
}

pub fn refusal(reason: RuntimePreparationRefusal, message: impl Into<String>) -> ControlFailure {
    ControlFailure::Refused {
        reason,
        message: message.into(),
    }
}

pub async fn control(
    client: &net::http::Client,
    endpoint: &url::Url,
    node_did: &str,
    operation: RuntimeOperation,
    authorization: Option<&GraphqlEndpoint>,
) -> std::result::Result<Option<RuntimeControlReceipt>, ControlFailure> {
    let command = RuntimeControlCommand {
        version: RUNTIME_CONTROL_VERSION,
        node_did: node_did.to_owned(),
        nonce: uuid::Uuid::new_v4().to_string(),
        issued_at: chrono::Utc::now().to_rfc3339(),
        operation,
    };
    let mut url = endpoint.clone();
    url.set_path(RUNTIME_CONTROL_PATH);
    let sent = match authorization {
        Some(authorization) => authorization
            .send_resolving(|authorization| {
                authorization.authorize(client.post(url.clone()).json(&command))
            })
            .await
            .map_err(|error| ControlFailure::Authorization(Box::new(error)))?,
        None => client.post(url).json(&command).send().await,
    };
    let mut response = match sent {
        Ok(response) => response,
        Err(error)
            if error.is_connect() && matches!(command.operation, RuntimeOperation::Observe) =>
        {
            return Ok(None)
        }
        Err(error) => {
            return Err(refusal(
                RuntimePreparationRefusal::Unavailable,
                format!("Runtime control did not complete. Retry to inspect its state: {error}"),
            ))
        }
    };
    if response.status() == net::http::StatusCode::SERVICE_UNAVAILABLE
        && matches!(command.operation, RuntimeOperation::Observe)
    {
        return Ok(None);
    }
    if matches!(
        response.status(),
        net::http::StatusCode::NOT_FOUND | net::http::StatusCode::NOT_IMPLEMENTED
    ) {
        return Err(refusal(RuntimePreparationRefusal::Unsupported, "The running runtime does not support authenticated updates. Stop it explicitly before preparing this package."));
    }
    if !response.status().is_success() {
        if matches!(
            response.status(),
            net::http::StatusCode::UNAUTHORIZED | net::http::StatusCode::FORBIDDEN
        ) {
            return Err(refusal(RuntimePreparationRefusal::Credentials, "The runtime did not authorize its recorded operator. Restore operator access before retrying."));
        }
        return Err(refusal(
            RuntimePreparationRefusal::Unavailable,
            format!(
                "Runtime control is unavailable (HTTP {}). Retry after the runtime is ready.",
                response.status().as_u16()
            ),
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > MAX_CONTROL_RECEIPT {
            return Err(ControlFailure::ReceiptTooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    let receipt = serde_json::from_slice(&bytes)?;
    gents_store::service::verify_control_receipt(&command, &receipt).map_err(|error| {
        refusal(
            RuntimePreparationRefusal::InvalidHome,
            format!("The live runtime could not authenticate this node: {error:#}"),
        )
    })?;
    Ok(Some(receipt))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackServiceRecycleOutcome {
    Recycled,
    Unsupported,
    NotReady,
}

/// Request that a live runtime recycle its pack-owned native services using the
/// caller's own signing capability (Node or enrolled native-admin User).
pub async fn recycle_pack_services(
    endpoint: &url::Url,
    node_did: &str,
    signer: &gents_store::config_client::ClientSigningCapability,
    plugin: Option<String>,
) -> std::result::Result<PackServiceRecycleOutcome, ControlFailure> {
    use gents_protocol::serve_lifecycle::{
        control::{RuntimeControlDisposition, PACK_SERVICE_LIFECYCLE_CAPABILITY},
        ServeLifecycle,
    };

    let client = gents_protocol::graphql::http_client_builder()
        .map_err(|error| {
            refusal(
                RuntimePreparationRefusal::Unavailable,
                format!("HTTP client setup failed: {error}"),
            )
        })?
        .timeout(std::time::Duration::from_secs(5))
        .build()?;
    let observed = match control(&client, endpoint, node_did, RuntimeOperation::Observe, None).await
    {
        Ok(Some(observed)) => observed,
        Ok(None) => return Ok(PackServiceRecycleOutcome::NotReady),
        Err(error) if error.is_unsupported() => return Ok(PackServiceRecycleOutcome::Unsupported),
        Err(error) => return Err(error),
    };
    if !observed
        .capabilities
        .get(PACK_SERVICE_LIFECYCLE_CAPABILITY)
        .copied()
        .is_some_and(|version| version >= 1)
    {
        return Ok(PackServiceRecycleOutcome::Unsupported);
    }
    if observed.retiring || observed.lifecycle != ServeLifecycle::Ready {
        return Ok(PackServiceRecycleOutcome::NotReady);
    }
    let authorization =
        gents_store::config_client::runtime_endpoints::RuntimeEndpoints::new(signer.clone())
            .endpoint(node_did, endpoint.as_str())
            .map_err(|error| ControlFailure::Authorization(Box::new(error)))?;
    let receipt = match control(
        &client,
        endpoint,
        node_did,
        RuntimeOperation::RecyclePackServices { plugin },
        Some(&authorization),
    )
    .await
    {
        Ok(Some(receipt)) => receipt,
        Ok(None) => return Ok(PackServiceRecycleOutcome::NotReady),
        Err(error) if error.is_unsupported() => return Ok(PackServiceRecycleOutcome::Unsupported),
        Err(error) => return Err(error),
    };
    Ok(match receipt.disposition {
        RuntimeControlDisposition::Recycled => PackServiceRecycleOutcome::Recycled,
        RuntimeControlDisposition::Starting | RuntimeControlDisposition::Stopping => {
            PackServiceRecycleOutcome::NotReady
        }
        _ => PackServiceRecycleOutcome::Unsupported,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_store::identity::NodeIdentity;
    use nuclei::io::{AsyncReadExt, AsyncWriteExt};

    #[nuclei::test]
    async fn recycle_maps_http_404_to_unsupported_outcome() {
        let listener = nuclei::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = nuclei::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
        });
        let temp = tempfile::tempdir().unwrap();
        let paths = gents_store::client_journal::paths::DesktopPaths::from_root(temp.path());
        paths.ensure_root_dirs().await.unwrap();
        let identity =
            gents_store::client_journal::principal_identity::PrincipalIdentity::load_or_create(
                &paths,
            )
            .await
            .unwrap();
        let signer = identity.client_signing_capability().unwrap();
        let endpoint = url::Url::parse(&format!("http://{addr}/api/v0/graphql")).unwrap();
        let outcome = recycle_pack_services(&endpoint, identity.did(), &signer, None)
            .await
            .unwrap();
        assert_eq!(outcome, PackServiceRecycleOutcome::Unsupported);
        server.join().await.unwrap();
    }
}
