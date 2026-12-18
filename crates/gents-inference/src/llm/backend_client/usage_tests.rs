use super::tests::{held_test_agent, test_agent};
use super::*;

async fn one_openai_completion(client: BackendClient) {
    use gents_loop::provider::ProviderClient;
    use gents_loop::provider::ProviderModel;
    match client {
        BackendClient::OpenAiChatCompletions(client) => {
            let model = client.completion_model("model-a");
            if let Ok(mut stream) = model
                .stream(
                    &gents_loop::provider::completion::CompletionRequest::prompt("hi"),
                    &Default::default(),
                )
                .await
            {
                let _ = futures::StreamExt::next(&mut stream).await;
            }
        }
        BackendClient::OpenAiResponses(client) => {
            let model = client.completion_model("model-a");
            if let Ok(mut stream) = model
                .stream(
                    &gents_loop::provider::completion::CompletionRequest::prompt("hi"),
                    &Default::default(),
                )
                .await
            {
                let _ = futures::StreamExt::next(&mut stream).await;
            }
        }
        _ => panic!("expected an OpenAI-compatible client"),
    }
}

const OPENAI_USAGE_HEADERS: &[(&str, &str)] = &[
    ("x-ratelimit-limit-requests", "100"),
    ("x-ratelimit-remaining-requests", "75"),
];

#[nuclei::test]
async fn usage_wiring_openai_compatible_records_under_the_backend_id() {
    let cache: std::sync::Arc<crate::usage_observation::UsageCache> = std::sync::Arc::default();
    let db = gents_documents::test_support::SignedHome::start(
        "backend-usage",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let binding = crate::test_support::default_agent(&db).await;
    let node = db.node.clone();
    for (wire, backend_id) in [
        (
            gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
            "backend-usage-chat",
        ),
        (
            gents_loop::openai_wire::OpenAiWireApi::Responses,
            "backend-usage-responses",
        ),
    ] {
        let url = crate::clients::provider_http::tests::one_shot_server(
            "200 OK",
            OPENAI_USAGE_HEADERS,
            "",
        )
        .await;
        let mut behavior =
            held_test_agent(&db, &binding, BackendProviderKind::OpenAiCompatible, wire);
        behavior.backend_id = Some(backend_id.to_string());
        behavior.backend_endpoint = format!("{url}/v1");
        let client = build_backend_client(
            cache.clone(),
            node.clone(),
            &behavior,
            "sk-TEST",
            Duration::from_secs(1),
            None,
        )
        .await
        .expect("client");

        one_openai_completion(client).await;

        let account = crate::usage_observation::UsageAccount::for_agent(&behavior).unwrap();
        let stored = crate::clients::provider_http::tests::stored_usage_when_recorded(
            &cache, &node, &account,
        )
        .await;
        let window = &stored.report.windows[0];
        assert_eq!((window.label.as_str(), window.used_pct), ("requests", 25.0));
    }
}

#[nuclei::test]
async fn usage_wiring_backend_without_id_has_no_reporter() {
    let cache: std::sync::Arc<crate::usage_observation::UsageCache> = std::sync::Arc::default();
    let node = crate::auth::credential::test_support::test_node().await;
    let url =
        crate::clients::provider_http::tests::one_shot_server("200 OK", OPENAI_USAGE_HEADERS, "")
            .await;
    let mut behavior = test_agent(
        BackendProviderKind::OpenAiCompatible,
        gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
    );
    behavior.backend_id = None;
    behavior.backend_endpoint = format!("{url}/v1");
    let client = build_backend_client(
        cache.clone(),
        node.clone(),
        &behavior,
        "sk-TEST",
        Duration::from_secs(1),
        None,
    )
    .await
    .expect("client");

    let mut records = cache.subscribe_records();
    one_openai_completion(client).await;
    assert!(
        nuclei::time::timeout(Duration::from_millis(200), records.changed())
            .await
            .is_err(),
        "a backend without an id must not record usage"
    );

    assert!(crate::usage_observation::UsageAccount::for_agent(&behavior).is_none());
}
