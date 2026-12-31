use std::sync::Arc;

use gents_protocol::agent_identity::AgentIdentityBinding;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_store::local::ToolSourcePolicy;
use gents_store::node_extension::Extensions;
use gents_store::test_support::template_pool::{template_home, TemplateHomePool};
use gents_store::test_support::{NoToolSources, TestStore};

use crate::inference_backend::AdvertisedProfilePolicy;

static SIGNED_HOME_TEMPLATES: TemplateHomePool<()> = TemplateHomePool::new("signed-home");

const TEMPLATE_USER_KEY: &str = "user.key";

/// A [`TestStore`] with an enrolled User whose key the test holds, as a
/// client holds it, and the runtime's Node document the User published.
/// Each access runs as exactly one actor: the User's client-signed access,
/// the runtime Node's own, or a managed Agent's.
pub struct SignedHome {
    pub store: TestStore,
    pub user: KeyIdentity,
    pub user_access: ConfigAccess,
}

impl std::ops::Deref for SignedHome {
    type Target = TestStore;

    fn deref(&self) -> &TestStore {
        &self.store
    }
}

impl SignedHome {
    pub async fn start(name: &str, composition: Extensions) -> Self {
        Self::start_seeded(&SIGNED_HOME_TEMPLATES, name, composition, async |_| ())
            .await
            .0
    }

    /// A home cloned from `templates`, whose slots hold what `seed` wrote as
    /// the enrolled User when each was built, with the value `seed` returned
    /// then. `seed` runs on a home composed with no extensions; `composition`
    /// applies to the clone.
    pub async fn start_seeded<S, F>(
        templates: &TemplateHomePool<S>,
        name: &str,
        composition: Extensions,
        seed: F,
    ) -> (Self, S)
    where
        S: Clone + serde::Serialize + serde::de::DeserializeOwned + Send + Sync + 'static,
        F: AsyncFnOnce(&Self) -> S,
    {
        Self::start_seeded_with_tool_policy(
            templates,
            name,
            composition,
            Arc::new(NoToolSources),
            seed,
        )
        .await
    }

    /// [`Self::start_seeded`] under `tool_policy`. Each `templates` namespace
    /// must use one tool policy and one seed: a later caller receives a clone
    /// of what the first one seeded.
    pub async fn start_seeded_with_tool_policy<S, F>(
        templates: &TemplateHomePool<S>,
        name: &str,
        composition: Extensions,
        tool_policy: Arc<dyn ToolSourcePolicy>,
        seed: F,
    ) -> (Self, S)
    where
        S: Clone + serde::Serialize + serde::de::DeserializeOwned + Send + Sync + 'static,
        F: AsyncFnOnce(&Self) -> S,
    {
        let template_policy = tool_policy.clone();
        let (lease, template_slot, seeded) = templates
            .checkout(|slot| async move {
                let store = TestStore::open_at_with_tool_policy(
                    &template_home(&slot),
                    Extensions::none(),
                    template_policy,
                )
                .await
                .expect("signed template store");
                let home = Self::enroll(store, "signed-template").await;
                let seeded = seed(&home).await;
                let (store, user, _access) = home.into_parts();
                let (did, key) = (user.did().to_owned(), slot.join(TEMPLATE_USER_KEY));
                nuclei::task::spawn_blocking(move || {
                    gents_store::test_support::write_held_identity_key(&did, &key)
                })
                .join()
                .await
                .expect("write the template user key");
                store.into_template().await;
                seeded
            })
            .await;
        let key = template_slot.join(TEMPLATE_USER_KEY);
        let user = nuclei::task::spawn_blocking(move || KeyIdentity::load_existing(key, None))
            .join()
            .await
            .expect("load the template user key task")
            .expect("template user key");
        let store = TestStore::start_from_template(
            name,
            &template_slot,
            lease,
            None,
            composition,
            tool_policy,
        )
        .await;
        let user_access = store.client_access(&user);
        (
            Self {
                store,
                user,
                user_access,
            },
            seeded,
        )
    }

    pub async fn enroll(store: TestStore, name: &str) -> Self {
        let fixture_name = name.to_owned();
        let user = nuclei::task::spawn_blocking(move || {
            gents_store::test_support::test_identity(&fixture_name)
        })
        .await;
        assert_ne!(store.node_identity.did(), user.did());
        let user_access = store.client_access(&user);
        super::enroll_test_user(
            &store.node,
            store.node_identity.as_ref(),
            &user,
            &user_access,
        )
        .await;
        Self {
            store,
            user,
            user_access,
        }
    }

    pub fn node_did(&self) -> &str {
        self.store.node_identity.did()
    }

    pub fn node_access(&self) -> ConfigAccess {
        ConfigAccess::local_as(
            self.store.node.clone(),
            identity::Did::new(self.node_did()).unwrap(),
        )
    }

    /// An Agent identity the runtime provisions for the User through the
    /// authorized owner, as a client's Agent creation obtains one.
    pub async fn provision_agent(&self) -> AgentIdentityBinding {
        gents_store::identity::provision_agent_identity_authorized(
            &self.store.node,
            self.store.node_identity.as_ref(),
            &identity::Did::new(self.user.did()).unwrap(),
        )
        .await
        .unwrap()
    }

    /// Provisions an Agent and installs its documents as the User.
    pub async fn create_agent(
        &self,
        display_name: &str,
        profiles: &dyn AdvertisedProfilePolicy,
    ) -> AgentIdentityBinding {
        let binding = self.provision_agent().await;
        super::install_test_agent_as(
            &self.user_access,
            self.node_did(),
            display_name,
            &binding,
            profiles,
        )
        .await;
        binding
    }

    pub async fn select_default_agent(&self, agent_did: &str) {
        super::set_test_default_agent_as(&self.user_access, self.node_did(), agent_did).await;
    }

    pub fn resolve_agent(
        &self,
        binding: &AgentIdentityBinding,
    ) -> std::sync::Arc<dyn NodeIdentity> {
        gents_store::identity::resolve_agent_identity(self.store.node_identity.as_ref(), binding)
            .unwrap()
    }

    pub fn agent_access(&self, binding: &AgentIdentityBinding) -> ConfigAccess {
        let agent = self.resolve_agent(binding);
        ConfigAccess::local_managed_agent(
            self.store.node.clone(),
            identity::Did::new(agent.did()).unwrap(),
            agent.as_ref(),
        )
        .unwrap()
    }

    pub async fn create_tenant_with_shared_backend(
        &self,
        tenant_id: &str,
        backend_id: &str,
        profiles: &dyn AdvertisedProfilePolicy,
    ) -> anyhow::Result<(
        KeyIdentity,
        ConfigAccess,
        gents_store::identity::CreatedTenant,
    )> {
        use gents_store::collection::Collection;

        let node_did = self.node_did();
        let owner = KeyIdentity::generate()?;
        let created = gents_store::identity::create_tenant(
            &self.user_access,
            &self.node_access(),
            node_did,
            tenant_id,
            tenant_id,
            owner.did(),
            false,
        )
        .await?;
        let existing_backend = self
            .user_access
            .transact_readonly("test.signed_home.shared_backend_read", |txn| {
                Box::pin(async move {
                    crate::read_desired_state_record_in_txn(
                        txn,
                        Collection::InferenceBackend,
                        node_did,
                        backend_id,
                    )
                    .await
                })
            })
            .await?;
        let backend_doc_id = match existing_backend {
            Some((doc_id, _)) => doc_id,
            None => {
                let backend_doc = serde_json::json!({
                    "node_did": node_did,
                    "backend_id": backend_id,
                    "name": backend_id,
                    "provider_kind": "OpenAiCompatible",
                    "endpoint": "http://127.0.0.1:8000/v1",
                    "auth": {"kind": "unauthenticated"}
                });
                let plan =
                    crate::DesiredStateApplyPlan::new(vec![crate::DesiredStateApplyDocument {
                        collection: Collection::InferenceBackend,
                        add: backend_doc.clone(),
                        update: backend_doc,
                    }])?;
                self.user_access
                    .transact_write("test.signed_home.shared_backend_seed", |txn| {
                        let plan = &plan;
                        Box::pin(async move {
                            crate::apply_desired_state_plan(txn, plan, profiles).await?;
                            Ok::<_, anyhow::Error>(
                                crate::read_desired_state_record_in_txn(
                                    txn,
                                    Collection::InferenceBackend,
                                    node_did,
                                    backend_id,
                                )
                                .await?
                                .expect("seeded shared backend doc")
                                .0,
                            )
                        })
                    })
                    .await?
            }
        };
        gents_store::identity::grant_shared_backend_to_tenant(
            &self.user_access,
            &backend_doc_id,
            &created.tenant_doc_id,
        )
        .await?;
        let access = self.store.client_access(&owner);
        Ok((owner, access, created))
    }

    pub fn into_parts(self) -> (TestStore, KeyIdentity, ConfigAccess) {
        (self.store, self.user, self.user_access)
    }
}
