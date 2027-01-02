use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use defra_http::handlers::TransactionalQueryRequest;
use query::{MutationType, ParsedOperation, QueryLimits, QueryResponse, QueryResponseError};

use super::OwnerStagedRoute;
use crate::collection::Collection;

fn requires_publication(collection: &str, can_create: bool, transactional: bool) -> bool {
    collection == Collection::InferenceSampling.graphql_type() && can_create && !transactional
}

fn refuses(request: &TransactionalQueryRequest, limits: QueryLimits) -> bool {
    if !request
        .query
        .contains(Collection::InferenceSampling.graphql_type())
    {
        return false;
    }
    let variables = request
        .variables
        .as_ref()
        .and_then(serde_json::Value::as_object)
        .map(|map| map.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
    let Ok(ParsedOperation::Mutation { mutations, .. }) = query::parse_request_with_limits(
        &request.query,
        variables.as_ref(),
        request.operation_name.as_deref(),
        limits,
    ) else {
        return false;
    };
    mutations.iter().any(|mutation| {
        requires_publication(
            &mutation.collection_name,
            matches!(
                mutation.mutation_type,
                MutationType::Add | MutationType::Upsert
            ),
            request.txn_id.is_some(),
        )
    })
}

pub(super) async fn check(
    State(route): State<OwnerStagedRoute>,
    request: Request,
    next: Next,
) -> Response {
    if request.method() != Method::POST
        || request.uri().path().trim_end_matches('/') != "/api/v0/graphql"
        || request.headers().contains_key("x-defradb-tx")
    {
        return next.run(request).await;
    }
    let Some((node, _)) = route.node() else {
        return next.run(request).await;
    };
    let (parts, body) = request.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if serde_json::from_slice(&bytes).is_ok_and(|query| refuses(&query, node.query_limits())) {
        let error = QueryResponseError::new(
            "Use gents config apply to create InferenceSampling and publish the profile's read access together.",
        )
        .with_outcome(query::txn::WriteOutcome::Aborted);
        return axum::Json(QueryResponse::error(error)).into_response();
    }
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_client::{ConfigAccess, ConfigClientError, GraphqlEndpoint};
    use crate::identity::NodeIdentity as _;
    use crate::test_support::TestStore;

    #[test]
    fn publication_matches_the_lean_model() {
        gents_lean_vocab::families::identity_configuration_create_gates_publication::replay(
            |input| requires_publication(&input.collection, input.can_create, input.transactional),
        );
    }

    #[nuclei::test]
    async fn standalone_sampling_create_refuses_before_writing() {
        let store = TestStore::start(
            "standalone-sampling",
            crate::node_extension::Extensions::none(),
        )
        .await;
        let user = crate::test_support::test_identity("sampling-owner");
        crate::test_support::grant_operator_user(&store.node, store.node_identity.as_ref(), &user)
            .await;
        let access = ConfigAccess::Graphql(
            GraphqlEndpoint::as_principal(store.graphql_endpoint(), user.did())
                .with_client_signing_capability(user.client_signing_capability().unwrap())
                .unwrap(),
        );
        let document = "mutation($input: InferenceSamplingMutationInputArg!) {
            cool: create_InferenceSampling(input: $input) { _docID }
        }";
        let variables = serde_json::json!({"input": {
            "node_did": store.node_identity.did(), "sampling_id": "cool", "temperature": 0.2
        }});
        let error = access
            .write_with_variables("test.sampling", document, &variables)
            .await
            .unwrap_err();
        let ConfigClientError::Database(error) = error else {
            panic!("{error}")
        };
        assert!(error
            .error_messages()
            .iter()
            .any(|message| message.contains("gents config apply")));
        let rows = access
            .execute("{ InferenceSampling { sampling_id } }")
            .await
            .unwrap();
        assert!(rows["data"]["InferenceSampling"]
            .as_array()
            .unwrap()
            .is_empty());
        let response = access
            .transact_write("test.transactional_sampling", |txn| {
                let variables = &variables;
                Box::pin(async move { txn.execute_with_variables(document, variables).await })
            })
            .await
            .unwrap();
        assert!(response["data"]["cool"][0]["_docID"].is_string());
    }
}
