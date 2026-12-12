use crate::node_scope::ContextCalls as _;
use serde_json::{json, Value};

use super::schema_view::{SchemaChange, SchemaChangeWindow};
use super::{graphql_api_base, ConfigAccess, ConfigClientError, GraphqlEndpoint, SchemaViewError};

type Result<T, E = ConfigClientError> = std::result::Result<T, E>;

impl ConfigAccess {
    pub async fn collection_versions(&self) -> Result<Vec<Value>> {
        match self {
            Self::Local(local) => {
                let context = local.request_context();
                local
                    .run_owned(move |node| async move {
                        let versions = match context.identity() {
                            Some(_) => {
                                let selector = schema::CollectionSelector {
                                    get_inactive: true,
                                    ..Default::default()
                                };
                                node.get_collections_as(&context, &selector).await?
                            }
                            None => node.get_all_collection_versions().await?,
                        };
                        versions
                            .into_iter()
                            .map(|v| serde_json::to_value(v).map_err(Into::into))
                            .collect::<Result<_>>()
                    })
                    .await
            }
            Self::Graphql(_) => serde_json::from_value(
                self.schema_request(
                    net::http::Method::GET,
                    "collections?get_inactive=true",
                    None,
                )
                .await?,
            )
            .map_err(Into::into),
        }
    }

    /// Patches a collection definition after checking `SchemaView.changeRefusal`.
    /// Embedded access executes the gate (`SchemaCall::Patch`: `get-collection`
    /// and `patch-collection`), patch, and view check inside one
    /// [`ConfigAccess::transact_schema`] transaction; HTTP access routes through
    /// DefraDB's collections endpoints under `SchemaView` checking.
    pub async fn patch_collection_schema(
        &self,
        collection: &str,
        patch: &Value,
    ) -> Result<Value, SchemaViewError> {
        match self {
            Self::Local(_) => {
                let collection = collection.to_owned();
                let patch = patch.clone();
                let applied: Result<(), super::schema_gate::SchemaChangeError> = self
                    .transact_schema(move |schema| {
                        Box::pin(async move { schema.patch_collection(&patch).await })
                    })
                    .await;
                match applied {
                    Ok(()) => Ok(json!({
                        "committed": true, "collection": collection, "VersionID": null,
                        "note": "Schema publication returns no version ID; inspect collection versions for the resulting definition"
                    })),
                    Err(super::schema_gate::SchemaChangeError::View(error)) => Err(error),
                    Err(super::schema_gate::SchemaChangeError::Client(error)) => {
                        Err(SchemaViewError::ConfigClient(error))
                    }
                    Err(error) => Err(SchemaViewError::Permission(Box::new(error))),
                }
            }
            Self::Graphql(_) => {
                let window = self.schema_change_window().await;
                self.check_schema_patch(patch).await?;
                Ok(self
                    .publish_collection_patch(collection, patch, window)
                    .await?)
            }
        }
    }

    pub(super) async fn publish_collection_patch(
        &self,
        collection: &str,
        patch: &Value,
        window: SchemaChangeWindow,
    ) -> Result<Value> {
        match self {
            Self::Local(local) => {
                let collection = collection.to_owned();
                let patch = serde_json::to_string(patch)?;
                let context = local.request_context();
                local
                    .run_owned(move |node| async move {
                        let _window = window;
                        node.patch_collection_as(&context, &patch).await?;
                        Ok::<_, ConfigClientError>(json!({
                            "committed": true, "collection": collection, "VersionID": null,
                            "note": "Schema publication returns no version ID; inspect collection versions for the resulting definition"
                        }))
                    })
                    .await
            }
            Self::Graphql(_) => {
                self.schema_request(
                    net::http::Method::PATCH,
                    "collections",
                    Some(json!({"Patch":patch})),
                )
                .await?;
                // The HTTP endpoint returns no version receipt; reading the active
                // version would misidentify a patch that created an inactive one.
                Ok(
                    json!({"committed":true,"collection":collection,"VersionID":null,
                    "note":"HTTP publication returns no version ID; inspect collection versions for the resulting definition"}),
                )
            }
        }
    }

    /// Activates a collection version, once
    /// [`Self::check_schema_activation`] admits the views it leaves, holding
    /// the node's schema-change window from that decision until the
    /// activation is published.
    pub async fn activate_collection_version(
        &self,
        version_id: &str,
    ) -> Result<(), SchemaViewError> {
        let window = self.schema_change_window().await;
        self.check_schema_activation(version_id).await?;
        Ok(self
            .activate_admitted_collection_version(version_id, window)
            .await?)
    }

    async fn activate_admitted_collection_version(
        &self,
        version_id: &str,
        window: SchemaChangeWindow,
    ) -> Result<()> {
        match self {
            Self::Local(local) => {
                let version_id = version_id.to_owned();
                let context = local.request_context();
                local
                    .run_owned(move |node| async move {
                        let _window = window;
                        node.set_active_collection_version_as(&context, &version_id)
                            .await
                            .map_err(Into::into)
                    })
                    .await
            }
            Self::Graphql(endpoint) => {
                let url = format!("{}/collections/default", graphql_api_base(endpoint.url())?);
                let client = super::graphql::http_client().await?;
                endpoint
                    .send_resolving(|endpoint| {
                        Ok(endpoint
                            .authorize(client.post(&url))?
                            .body(version_id.to_owned()))
                    })
                    .await??
                    .error_for_status()?;
                Ok(())
            }
        }
    }

    /// A schema grant never grants host filesystem access.
    pub async fn set_schema_migration(&self, config: defra_node::LensConfig) -> Result<Value> {
        if config.lenses.iter().any(|lens| lens.path.is_some()) {
            return Err(lens::Error::PathNotAllowed(
                "a schema migration loads its lenses from inline module bytes, not a file path"
                    .to_owned(),
            )
            .into());
        }
        match self {
            Self::Local(local) => {
                let context = local.request_context();
                let config = serde_json::to_value(config)?;
                local
                    .run_owned(move |node| async move {
                        let id = node.set_migration_as(&context, &config).await?;
                        Ok::<_, ConfigClientError>(json!({"lensId": id}))
                    })
                    .await
            }
            Self::Graphql(_) => Ok(self
                .schema_request(
                    net::http::Method::POST,
                    "collections/migrations",
                    Some(serde_json::to_value(config)?),
                )
                .await?),
        }
    }

    /// Creates the views `sdl` defines over `query`, once
    /// [`Self::check_schema_view`] admits them, holding the node's
    /// schema-change window from that decision until DefraDB has created
    /// them and built what they copy.
    pub async fn add_schema_view(&self, query: &str, sdl: &str) -> Result<(), SchemaViewError> {
        let window = self.schema_change_window().await;
        self.check_schema_view(query, sdl).await?;
        self.add_admitted_schema_view(query, sdl, window).await?;
        Ok(())
    }

    pub(super) async fn add_admitted_schema_view(
        &self,
        query: &str,
        sdl: &str,
        window: SchemaChangeWindow,
    ) -> Result<()> {
        match self {
            Self::Local(local) => {
                let query = query.to_owned();
                let sdl = sdl.to_owned();
                let context = local.request_context();
                local
                    .run_owned(move |node| async move {
                        let _window = window;
                        node.add_view_as(&context, &query, &sdl, None)
                            .await
                            .map(drop)
                            .map_err(Into::into)
                    })
                    .await
            }
            Self::Graphql(_) => {
                self.schema_request(
                    net::http::Method::POST,
                    "view",
                    Some(json!({"Query":query,"SDL":sdl})),
                )
                .await?;
                Ok(())
            }
        }
    }

    pub async fn materialize_schema_collection(&self, collection: &str) -> Result<usize> {
        match self {
            Self::Local(local) => {
                let collection = collection.to_owned();
                let context = local.request_context();
                local
                    .run_owned(move |node| async move {
                        node.materialize_collection_as(&context, &collection)
                            .await
                            .map_err(Into::into)
                    })
                    .await
            }
            Self::Graphql(_) => Err(ConfigClientError::MaterializeUnsupported),
        }
    }

    /// Permanently removes every document of `collection` from this node,
    /// with its heads, block history and index entries, keeping the definition.
    ///
    /// External premise (pinned DefraDB `truncate_collection_as`): the caller
    /// needs either the `truncate-collection` node permission or `owner` on the
    /// collection (recorded when the caller created it), and no document policy
    /// is consulted; the removal is local to this node, issues no CRDT delete
    /// and replicates nothing, so peers keep their copies; and it commits in
    /// chunks, not one transaction.
    pub async fn truncate_collection(&self, collection: &str) -> Result<()> {
        crate::graphql::validate_collection_identifier(collection)?;
        match self {
            Self::Local(local) => {
                let collection = collection.to_owned();
                let context = local.request_context();
                local
                    .run_owned(move |node| async move {
                        node.truncate_collection_as(&context, &collection, None)
                            .await
                            .map_err(Into::into)
                    })
                    .await
            }
            Self::Graphql(_) => {
                self.schema_request(
                    net::http::Method::DELETE,
                    &format!("collections/{collection}/truncate"),
                    None,
                )
                .await?;
                Ok(())
            }
        }
    }

    /// Deletes every version of each of `collections`, its name and its
    /// definition blocks from this node.
    ///
    /// External premise (pinned DefraDB `delete_collections_as`): the caller
    /// needs either the `patch-collection` node permission or `owner` on each
    /// collection; DefraDB resolves every name and refuses, before deleting
    /// anything, while one has documents or a collection outside the set has a
    /// field relating to it. Versions are then deleted in separate commits. The
    /// embedded node exposes the name form only on its database, which does not
    /// substitute the node for an absent caller as `Node::*_as` does, so
    /// node-authority access names the node here.
    pub async fn remove_collections(&self, collections: &[String]) -> Result<()> {
        for collection in collections {
            crate::graphql::validate_collection_identifier(collection)?;
        }
        match self {
            Self::Local(local) => {
                let collections = collections.to_vec();
                let context = local.request_context();
                local
                    .run_owned(move |node| async move {
                        let caller = context
                            .identity()
                            .map(str::to_owned)
                            .or_else(|| node.node_identity_did().map(str::to_owned));
                        let context = context.with_identity(caller);
                        let database = std::sync::Arc::clone(node.database());
                        crate::node_scope::on_pool(&node, move || async move {
                            database
                                .delete_collections_as(&context, collections, false)
                                .await
                        })
                        .await?
                        .map_err(|error| defra_node::Error::from(error).into())
                    })
                    .await
            }
            Self::Graphql(_) => {
                self.schema_request(
                    net::http::Method::DELETE,
                    &format!("collections?name={}", collections.join(",")),
                    None,
                )
                .await?;
                Ok(())
            }
        }
    }

    async fn schema_request(
        &self,
        method: net::http::Method,
        route: &str,
        body: Option<Value>,
    ) -> Result<Value> {
        let Self::Graphql(endpoint) = self else {
            return Err(ConfigClientError::SchemaEndpointRequired);
        };
        let url = format!("{}/{}", graphql_api_base(endpoint.url())?, route);
        let client = super::graphql::http_client().await?;
        let response = endpoint
            .send_resolving(|endpoint| {
                let request = endpoint.authorize(client.request(method.clone(), &url))?;
                Ok(match &body {
                    Some(body) => request.json(body),
                    None => request,
                })
            })
            .await?
            .map_err(|source| ConfigClientError::SchemaOperation {
                url: url.clone(),
                source: Box::new(source),
            })?;
        schema_response(response).await
    }
}

/// The collection versions `change` leaves inside the open embedded
/// transaction `transaction`.
pub(super) async fn staged_locally(
    node: &defra_node::Node,
    context: &defra_core::RequestContext,
    transaction: &defra_node::TxnNode<'_>,
    change: &SchemaChange,
) -> Result<Vec<Value>> {
    match change {
        SchemaChange::Patch(patch) => {
            let patch = serde_json::to_string(patch)?;
            transaction.patch_collection(&patch, None).await?
        }
        SchemaChange::Activate(version_id) => {
            transaction
                .set_active_collection_version(version_id)
                .await?
        }
    }
    let selector = schema::CollectionSelector {
        get_inactive: true,
        ..Default::default()
    };
    let versions = match context.identity() {
        Some(_) => transaction.get_collections(&selector).await?,
        None => {
            node.with_transaction(transaction.id())
                .get_collections(&selector)
                .await?
        }
    };
    versions
        .into_iter()
        .map(|version| serde_json::to_value(version).map_err(Into::into))
        .collect()
}

/// The collection versions `change` leaves inside the open HTTP transaction
/// `transaction`.
pub(super) async fn staged_over_http(
    endpoint: &GraphqlEndpoint,
    client: &net::http::Client,
    transaction: &str,
    change: SchemaChange,
) -> Result<Vec<Value>> {
    let (method, route, body) = match change {
        SchemaChange::Patch(patch) => (
            net::http::Method::PATCH,
            "collections",
            StagedBody::Json(json!({"Patch": patch})),
        ),
        SchemaChange::Activate(version_id) => (
            net::http::Method::POST,
            "collections/default",
            StagedBody::Text(version_id),
        ),
    };
    staged_request(endpoint, client, transaction, method, route, body).await?;
    Ok(serde_json::from_value(
        staged_request(
            endpoint,
            client,
            transaction,
            net::http::Method::GET,
            "collections?get_inactive=true",
            StagedBody::None,
        )
        .await?,
    )?)
}

enum StagedBody {
    None,
    Json(Value),
    Text(String),
}

/// One schema request inside the open transaction `transaction`.
async fn staged_request(
    endpoint: &GraphqlEndpoint,
    client: &net::http::Client,
    transaction: &str,
    method: net::http::Method,
    route: &str,
    body: StagedBody,
) -> Result<Value> {
    let url = format!("{}/{}", graphql_api_base(endpoint.url())?, route);
    let request = endpoint.authorize_in_transaction(client.request(method, &url), transaction)?;
    let request = match body {
        StagedBody::None => request,
        StagedBody::Json(body) => request.json(&body),
        StagedBody::Text(body) => request.body(body),
    };
    let response = request
        .send()
        .await
        .map_err(|source| ConfigClientError::SchemaOperation {
            url,
            source: Box::new(source),
        })?;
    schema_response(response).await
}

async fn schema_response(response: net::http::Response) -> Result<Value> {
    let status = response.status();
    let bytes = response.bytes().await?;
    if !status.is_success() {
        return Err(ConfigClientError::SchemaOperationStatus {
            status,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        });
    }
    if bytes.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(serde_json::from_slice(&bytes)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn http_patch_does_not_substitute_the_active_version_for_an_inactive_publication() {
        use axum::{routing::patch, Json, Router};
        let (listener, address) = crate::http_server::bind_loopback().await.unwrap();
        let endpoint = format!("http://{address}/api/v0/graphql");
        let app = Router::new().route(
            "/api/v0/collections",
            patch(|Json(body): Json<Value>| async move {
                assert_eq!(body["Patch"][0]["value"], false);
                axum::http::StatusCode::OK
            }),
        );
        let server = crate::test_support::spawn_test_router_on(listener, app);
        let access = ConfigAccess::Graphql(super::super::GraphqlEndpoint::anonymous(endpoint));
        let result = access
            .publish_collection_patch(
                "Example",
                &json!([{"op":"replace","path":"/Example/IsActive","value":false}]),
                access.schema_change_window().await,
            )
            .await;
        server.abort();
        let receipt = result.unwrap();
        assert_eq!(receipt["committed"], true);
        assert!(receipt["VersionID"].is_null());
    }
}
