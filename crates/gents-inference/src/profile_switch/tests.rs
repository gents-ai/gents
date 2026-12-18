use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::Utc;
use defra_node::Node as EmbeddedNode;
use gents_loop::account_usage::{UsageReport, UsageSource, UsageWindow};
use gents_protocol::agent_identity::AgentIdentityBinding;
use serde_json::{json, Value};

use crate::backends::registry::backend_fields;

use super::*;
use crate::auth::claude::CLAUDE_OAUTH_PROVIDER;
use crate::auth::credential::{
    preset_account_backend, remove_account_in_txn, set_account_enabled, store_sign_in,
    OAuthCredential,
};
use crate::clients::xai_grok::XAI_OAUTH_PROVIDER;
use crate::usage_observation::{record_usage, UsageAccount};
use gents_documents::write_inference_backend_document;
use gents_documents::AdvertisedModel;
use gents_documents::InferenceBackend;
use gents_documents::{list_inference_backends_in_txn, read_desired_state_record_in_txn};
use gents_store::collection::Collection;

fn claude_sign_in(did: &str, who: &str) -> OAuthCredential {
    crate::auth::claude::credential_from_login_tokens(
        did,
        CLAUDE_OAUTH_PROVIDER,
        &crate::auth::claude::ClaudeLoginTokens {
            access_token: format!("access-SECRET-{who}"),
            refresh_token: format!("refresh-{who}"),
            expires_in: Some(3600),
            scope: None,
            account_id: Some("IDENTITY".into()),
            organization_uuid: Some("org-1".into()),
            account_uuid: Some(format!("account-{who}")),
        },
        Utc::now(),
    )
}

/// Agents are identified by a DID derived from the node root and a random
/// creation nonce, so fixtures provision them the way production does.
fn provision_agents(
    did: &str,
    names: &[&'static str],
) -> BTreeMap<&'static str, AgentIdentityBinding> {
    let root = gents_store::test_support::held_runtime_identity(did);
    names
        .iter()
        .map(|name| {
            let binding = gents_store::identity::provision_agent_identity(&root).unwrap();
            (*name, binding)
        })
        .collect()
}

struct Fixture {
    _db: gents_store::test_support::TestStore,
    cache: crate::usage_observation::UsageCache,
    node: Arc<EmbeddedNode>,
    access: ConfigAccess,
    did: String,
    credentials: BTreeMap<&'static str, OAuthCredential>,
    backends: BTreeMap<&'static str, String>,
    agents: BTreeMap<&'static str, AgentIdentityBinding>,
}

impl Fixture {
    async fn new() -> Self {
        Self::build(&["a", "b", "c", "d"]).await
    }

    /// Only a User changes an account (`Inference.Operations`
    /// `accountOperationAdmitted`), so every fixture document is written
    /// through the enrolled User's client access on a protected node.
    async fn build(accounts: &[&'static str]) -> Self {
        let (db, _user, access) = gents_documents::test_support::SignedHome::start(
            "profile-switch",
            gents_store::node_extension::Extensions::none(),
        )
        .await
        .into_parts();
        let node = db.node.clone();
        let did_owned = db.node_identity.did().to_owned();
        let did = did_owned.as_str();
        for (provider, name) in [
            (CLAUDE_OAUTH_PROVIDER, "Claude"),
            (XAI_OAUTH_PROVIDER, "Grok"),
        ] {
            let backend = preset_account_backend(did, provider, None, name.to_owned()).unwrap();
            write_inference_backend_document(
                &access,
                &backend,
                &crate::resolved::ProviderProfilePolicy,
            )
            .await
            .unwrap();
        }
        let mut credentials = BTreeMap::new();
        let mut backends = BTreeMap::from([("g", XAI_OAUTH_PROVIDER.to_owned())]);
        for who in accounts {
            let label = format!("label-{who}");
            let signed = store_sign_in(&access, claude_sign_in(did, who), Some(&label))
                .await
                .unwrap()
                .credential;
            let backend_id = match signed.account_ref.as_deref() {
                Some(account_ref) => format!("{CLAUDE_OAUTH_PROVIDER}-{account_ref}"),
                None => CLAUDE_OAUTH_PROVIDER.to_owned(),
            };
            backends.insert(*who, backend_id);
            credentials.insert(*who, signed);
        }
        if let Some(c) = credentials.get("c") {
            set_account_enabled(&access, did, &c.credential_id, false)
                .await
                .unwrap();
        }
        let agents = provision_agents(did, &["x", "y", "z"]);
        let fixture = Self {
            _db: db,
            cache: Default::default(),
            node,
            access,
            did: did.to_owned(),
            credentials,
            backends,
            agents,
        };
        for (who, models) in [
            ("a", &["model-x", "model-s"][..]),
            ("b", &["model-x", "model-s"]),
            ("c", &["model-x"]),
            ("g", &["model-x"]),
        ] {
            if fixture.backends.contains_key(who) {
                fixture.catalog(who, models).await;
            }
        }
        let a = fixture.backends["a"].clone();
        fixture
            .apply(vec![
                (
                    Collection::InferenceProfile,
                    json!({"node_did": did, "profile_id": "p", "backend_id": a, "model_name": "model-x"}),
                ),
                (
                    Collection::InferenceProfile,
                    json!({"node_did": did, "profile_id": "summ", "backend_id": a, "model_name": "model-s"}),
                ),
                (
                    Collection::InferenceProfile,
                    json!({"node_did": did, "profile_id": "q", "backend_id": a, "model_name": "model-x"}),
                ),
                (
                    Collection::Compaction,
                    json!({"node_did": did, "compaction_id": "compaction-x", "inference_profile_id": "summ"}),
                ),
                (
                    Collection::AgentContext,
                    json!({"node_did": did, "context_id": "context-x", "compaction_id": "compaction-x"}),
                ),
                (
                    Collection::Agent,
                    json!({"node_did": did, "agent_did": fixture.agents["x"].agent_did, "creation_nonce": fixture.agents["x"].creation_nonce, "context_id": "context-x", "inference_profile_id": "p"}),
                ),
                (
                    Collection::Agent,
                    json!({"node_did": did, "agent_did": fixture.agents["y"].agent_did, "creation_nonce": fixture.agents["y"].creation_nonce, "inference_profile_id": "p"}),
                ),
            ])
            .await;
        fixture
    }

    /// Sorted DIDs of the named fixture agents, the order `agents_on_profile` uses.
    fn agent_dids(&self, names: &[&str]) -> Vec<String> {
        let mut dids: Vec<String> = names
            .iter()
            .map(|name| self.agents[*name].agent_did.clone())
            .collect();
        dids.sort();
        dids
    }

    async fn apply(&self, documents: Vec<(Collection, Value)>) {
        let plan = DesiredStateApplyPlan::new(
            documents
                .into_iter()
                .map(|(collection, value)| DesiredStateApplyDocument {
                    collection,
                    add: value.clone(),
                    update: value,
                })
                .collect(),
        )
        .unwrap();
        self.access
            .transact_write("test.switch.apply", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(txn, plan, &crate::resolved::ProviderProfilePolicy)
                        .await
                        .map(|_| ())
                })
            })
            .await
            .unwrap();
    }

    async fn backend(&self, who: &str) -> InferenceBackend {
        let did = self.did.as_str();
        let backends = self
            .access
            .transact_write("test.switch.backends", |txn| {
                Box::pin(async move { list_inference_backends_in_txn(txn, did).await })
            })
            .await
            .unwrap();
        backends
            .into_iter()
            .find(|backend| backend.backend_id == self.backends[who])
            .unwrap()
    }

    async fn catalog(&self, who: &str, models: &[&str]) {
        let backend = self.backend(who).await;
        let models = models
            .iter()
            .map(|model| AdvertisedModel {
                model_name: (*model).to_owned(),
                display_name: None,
                context_window: None,
                max_context_window: None,
                max_output_tokens: None,
                reasoning_efforts: None,
            })
            .collect();
        crate::backends::registry::record_discovered_catalog_on(&self.access, &backend, models)
            .await
            .unwrap();
    }

    async fn profiles(&self) -> BTreeMap<String, Value> {
        let did = self.did.as_str();
        self.access
            .transact_write("test.switch.profiles", |txn| {
                Box::pin(async move {
                    let mut records = BTreeMap::new();
                    for id in ["p", "summ", "q", "k", "m", "o"] {
                        if let Some((_, value)) = read_desired_state_record_in_txn(
                            txn,
                            Collection::InferenceProfile,
                            did,
                            id,
                        )
                        .await?
                        {
                            records.insert(id.to_owned(), value);
                        }
                    }
                    Ok::<_, anyhow::Error>(records)
                })
            })
            .await
            .unwrap()
    }

    async fn backend_of(&self, profile: &str) -> String {
        self.profiles().await[profile]["backend_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn plan(&self) -> Result<SwitchPlan> {
        let observations = crate::usage_observation::read_node_usage(
            &self.cache,
            self.node.clone(),
            &self.did,
            crate::usage_observation::UsageTrigger::Cached,
            None,
            &Default::default(),
            Utc::now(),
        )
        .await?;
        switch_candidates(&self.access, &self.did, "p", &[], Utc::now(), &observations).await
    }

    async fn switch(&self, profile: &str, to: &str, companions: bool) -> Result<SwitchReceipt> {
        switch_profile_account(
            &self.access,
            &self.did,
            profile,
            &self.backends[to],
            companions,
            &[],
        )
        .await
    }
}

#[nuclei::test]
async fn candidates_list_other_enabled_accounts_with_usage() {
    let fixture = Fixture::new().await;
    let observed_at = Utc::now() - chrono::Duration::minutes(5);
    record_usage(
        &fixture.cache,
        &fixture.node,
        &UsageAccount::for_credential(&fixture.credentials["b"]),
        UsageReport {
            windows: vec![UsageWindow {
                label: "five_hour".into(),
                window_minutes: Some(300),
                used_pct: 100.0,
                resets_at: Some(Utc::now() + chrono::Duration::hours(2)),
                source: UsageSource::Header,
                observed_at,
            }],
            ..UsageReport::default()
        },
    )
    .await
    .unwrap();

    let plan = fixture.plan().await.unwrap();

    assert_eq!(plan.profile, "p");
    assert_eq!(plan.account.label, "label-a");
    assert_eq!(plan.agents, fixture.agent_dids(&["x", "y"]));
    assert_eq!(plan.companions, ["summ"]);
    assert_eq!(plan.cost, SWITCH_COST);
    let listed: Vec<_> = plan
        .candidates
        .iter()
        .map(|candidate| {
            (
                candidate.label.as_str(),
                candidate.backend_id.as_str(),
                candidate.models,
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("label-b", fixture.backends["b"].as_str(), "offered"),
            ("label-d", fixture.backends["d"].as_str(), "not read yet"),
        ],
        "C is disabled, G is another provider, A is the profile's own"
    );
    let exhausted = &plan.candidates[0].usage.windows;
    assert_eq!(exhausted.len(), 1, "an exhausted account stays listed");
    assert_eq!(exhausted[0].used_pct, 100.0);
    assert_eq!(exhausted[0].source, UsageSource::Header);
    assert!(exhausted[0].age_secs >= 300, "{}", exhausted[0].age_secs);
    assert_eq!(plan.candidates[1].usage.note.as_deref(), Some("unknown"));
}

#[nuclei::test]
async fn switch_moves_only_the_profile() {
    let fixture = Fixture::new().await;
    let before = fixture.profiles().await;

    let receipt = fixture.switch("p", "b", false).await.unwrap();

    assert_eq!(
        receipt.headline,
        "Move profile p to label-b (used by 2 agents)"
    );
    assert_eq!(receipt.account.label, "label-b");
    assert_eq!(receipt.backend_id, fixture.backends["b"]);
    assert_eq!(receipt.agents, fixture.agent_dids(&["x", "y"]));
    assert_eq!(receipt.cost, SWITCH_COST);
    assert_eq!(receipt.companions_offered, ["summ"]);
    assert!(receipt.companions_moved.is_empty());
    let mut after = fixture.profiles().await;
    assert_eq!(after["p"]["backend_id"], json!(fixture.backends["b"]));
    let mut moved = after.remove("p").unwrap();
    let mut was = before["p"].clone();
    moved["backend_id"] = Value::Null;
    was["backend_id"] = Value::Null;
    assert_eq!(moved, was, "only backend_id changes");
    let mut others = before.clone();
    others.remove("p");
    assert_eq!(after, others, "q and summ are untouched");
}

#[nuclei::test]
async fn switch_with_companions_moves_both_in_one_transaction() {
    let fixture = Fixture::new().await;

    let receipt = fixture.switch("p", "b", true).await.unwrap();

    assert_eq!(receipt.companions_moved, ["summ"]);
    assert!(receipt.companions_offered.is_empty());
    assert_eq!(fixture.backend_of("p").await, fixture.backends["b"]);
    assert_eq!(fixture.backend_of("summ").await, fixture.backends["b"]);
    assert_eq!(fixture.backend_of("q").await, fixture.backends["a"]);

    let fixture = Fixture::new().await;
    fixture.catalog("b", &["model-x"]).await;
    let receipt = fixture.switch("p", "b", true).await.unwrap();
    assert!(
        receipt.companions_moved.is_empty() && receipt.companions_offered.is_empty(),
        "B does not offer summ's model: {receipt:?}"
    );
    assert_eq!(fixture.backend_of("p").await, fixture.backends["b"]);
    assert_eq!(fixture.backend_of("summ").await, fixture.backends["a"]);
}

#[nuclei::test]
async fn next_turns_use_the_target_credentials() {
    use crate::auth::credential::BearerSource as _;
    let fixture = Fixture::new().await;
    let did = fixture.did.clone();

    fixture.switch("p", "b", false).await.unwrap();

    let did_ref = did.as_str();
    let references = fixture
        .access
        .transact_write("test.switch.references", |txn| {
            Box::pin(
                async move { gents_documents::ConfigReferences::load_in_txn(txn, did_ref).await },
            )
        })
        .await
        .unwrap();
    for name in ["x", "y"] {
        let agent_did = fixture.agents[name].agent_did.as_str();
        let profile = &references.agent_profiles(agent_did)[0];
        let (_, backend) = references.profile_with_backend(profile).unwrap().unwrap();
        let fields = backend_fields(&backend);
        assert_eq!(
            fields.backend_id.as_deref(),
            Some(fixture.backends["b"].as_str()),
            "{agent_did}"
        );
        let mut behavior = crate::test_support::resolved_agent(
            std::sync::Arc::new(gents_store::test_support::held_runtime_identity(&did)),
            Some(fixture.agents[name].clone()),
        );
        behavior.backend_id = fields.backend_id;
        behavior.backend_provider_kind = fields.backend_provider_kind;
        behavior.openai_wire_api = fields.openai_wire_api;
        behavior.backend_endpoint = fields.backend_endpoint;
        behavior.backend_auth = fields.backend_auth;
        // The bearer is registered only while its client lives.
        let _client = crate::llm::backend_client::build_backend_client(
            std::sync::Arc::default(),
            fixture.node.clone(),
            &behavior,
            "key",
            std::time::Duration::from_secs(5),
            None,
        )
        .await
        .unwrap_or_else(|error| panic!("{agent_did}: {error:#}"));
        let bearer = crate::auth::credential::test_support::bound_bearer(
            &fixture.node,
            &fixture.credentials["b"].credential_id,
        )
        .unwrap_or_else(|| panic!("{agent_did} did not bind B"));
        assert_eq!(bearer.current_bearer().await.unwrap(), "access-SECRET-b");
    }
    assert!(
        crate::auth::credential::test_support::bound_bearer(
            &fixture.node,
            &fixture.credentials["a"].credential_id
        )
        .is_none(),
        "no behavior bound A"
    );
}

#[nuclei::test]
async fn companions_are_the_other_profiles_of_the_same_behaviors_on_one_account() {
    let fixture = Fixture::new().await;
    let (a, b) = (&fixture.backends["a"], &fixture.backends["b"]);
    let did = fixture.did.as_str();
    fixture
        .apply(vec![
            (
                Collection::InferenceProfile,
                json!({"node_did": did, "profile_id": "m", "backend_id": a, "model_name": "model-x"}),
            ),
            (
                Collection::InferenceProfile,
                json!({"node_did": did, "profile_id": "o", "backend_id": b, "model_name": "model-x"}),
            ),
            (
                Collection::Compaction,
                json!({"node_did": did, "compaction_id": "compaction-y", "inference_profile_id": "o"}),
            ),
            (
                Collection::AgentContext,
                json!({"node_did": did, "context_id": "context-y", "compaction_id": "compaction-y"}),
            ),
            (
                Collection::Agent,
                json!({"node_did": did, "agent_did": fixture.agents["y"].agent_did, "creation_nonce": fixture.agents["y"].creation_nonce, "context_id": "context-y", "inference_profile_id": "p"}),
            ),
            (
                Collection::Compaction,
                json!({"node_did": did, "compaction_id": "compaction-z", "inference_profile_id": "p"}),
            ),
            (
                Collection::AgentContext,
                json!({"node_did": did, "context_id": "context-z", "compaction_id": "compaction-z"}),
            ),
            (
                Collection::Agent,
                json!({"node_did": did, "agent_did": fixture.agents["z"].agent_did, "creation_nonce": fixture.agents["z"].creation_nonce, "context_id": "context-z", "inference_profile_id": "m"}),
            ),
        ])
        .await;

    let plan = fixture.plan().await.unwrap();
    assert_eq!(plan.agents, fixture.agent_dids(&["x", "y", "z"]));
    assert_eq!(plan.companions, ["m", "summ"], "o is on another account");
    let summ = switch_candidates(&fixture.access, did, "summ", &[], Utc::now(), &[])
        .await
        .unwrap();
    assert_eq!(
        summ.companions,
        ["p"],
        "the main profile of summ's behavior"
    );

    let receipt = fixture.switch("summ", "d", true).await.unwrap();
    assert_eq!(receipt.companions_moved, ["p"]);
    for (profile, on) in [("summ", "d"), ("p", "d"), ("m", "a"), ("o", "b")] {
        assert_eq!(
            fixture.backend_of(profile).await,
            fixture.backends[on],
            "{profile}"
        );
    }
}

#[nuclei::test]
async fn an_account_without_the_model_is_not_listed() {
    let fixture = Fixture::new().await;
    fixture.catalog("d", &["model-s"]).await;
    let plan = fixture.plan().await.unwrap();
    let labels: Vec<_> = plan
        .candidates
        .iter()
        .map(|candidate| candidate.label.as_str())
        .collect();
    assert_eq!(labels, ["label-b"], "D does not offer model-x");
}

async fn assert_refused(fixture: &Fixture, to: &str, message: &str) {
    let before = fixture.profiles().await;
    let error = fixture.switch("p", to, true).await.unwrap_err();
    assert!(format!("{error:#}").contains(message), "{error:#}");
    assert_eq!(fixture.profiles().await, before, "nothing written");
}

#[nuclei::test]
async fn refusals_write_nothing() {
    let fixture = Fixture::new().await;
    assert_refused(
        &fixture,
        "c",
        r#"account "label-c" is disabled; enabled Claude accounts: "#,
    )
    .await;
    assert_refused(
        &fixture,
        "g",
        r#"account "Grok" belongs to another provider; profile "p" moves only to another Claude account"#,
    )
    .await;
    assert_refused(
        &fixture,
        "a",
        r#"profile "p" is already on account "label-a""#,
    )
    .await;
    fixture.catalog("b", &["model-s"]).await;
    assert_refused(&fixture, "b", r#"account "label-b" does not offer model-x"#).await;

    let did = fixture.did.as_str();
    let b = fixture.credentials["b"].credential_id.clone();
    fixture
        .access
        .transact_write("test.switch.remove", |txn| {
            let b = b.clone();
            Box::pin(async move { remove_account_in_txn(txn, did, &b).await.map(|_| ()) })
        })
        .await
        .unwrap();
    assert_refused(
        &fixture,
        "b",
        r#"account "label-b" is account not on this node"#,
    )
    .await;
}

#[nuclei::test]
async fn no_candidate_says_how_to_add_one() {
    let fixture = Fixture::build(&["a"]).await;
    let error = fixture.plan().await.unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "no other Claude account offers model-x; add one with `gents accounts login claude --label <label>`"
    );
}

#[nuclei::test]
async fn the_plan_holds_no_secret() {
    let fixture = Fixture::new().await;
    let plan = serde_json::to_string(&fixture.plan().await.unwrap()).unwrap();
    let receipt = serde_json::to_string(&fixture.switch("p", "b", false).await.unwrap()).unwrap();
    for text in [plan, receipt] {
        assert!(text.contains("label-b"), "{text}");
        for secret in ["SECRET", "IDENTITY", "account-b", "refresh-"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        for credential in fixture.credentials.values() {
            assert!(!text.contains(&credential.credential_id), "{text}");
        }
    }
}
