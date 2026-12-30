use super::policy_names::{self, HouseholdName, PermissionClassification, PermissionScope};
use super::*;
use gents_session::session::output_render::ordered;

use acp::nac::{PermissionProvenance, PermissionVia};
use gents_store::config_client::{ConfigAccess, ConfigClientError, NodePermission};
use gents_store::identity::{ApplicationPolicy, GrantSet};

const VERBS: [&str; 6] = ["get", "check", "explain", "grant", "revoke", "create"];

/// What `--permission`, `--collection`, `--doc` and `--relation` name, before
/// a Node-scoped Household word is placed on this Node's document.
#[derive(Debug)]
enum NamedTarget {
    Node(NodePermission),
    Relation {
        collection: String,
        doc_id: String,
        relation: String,
    },
    Permission(DocumentPermission),
    /// Lean `SelfConfig.classifyPermissionWord` on `.household "nodes"` when
    /// no document was named.
    HouseholdNode(HouseholdName),
}

#[derive(Debug)]
enum PolicyTarget {
    Node(NodePermission),
    Relation {
        collection: String,
        doc_id: String,
        relation: String,
    },
}

/// A document permission checked via native ACP. Derived from relations and
/// ownership, so it is checked or explained, never granted or revoked directly.
#[derive(Debug)]
enum DocumentPermission {
    Household {
        collection: String,
        doc_id: String,
        name: HouseholdName,
    },
    Application {
        collection: String,
        doc_id: String,
        permission: String,
    },
}

impl DocumentPermission {
    fn collection(&self) -> &str {
        match self {
            Self::Household { collection, .. } | Self::Application { collection, .. } => collection,
        }
    }

    fn doc_id(&self) -> &str {
        match self {
            Self::Household { doc_id, .. } | Self::Application { doc_id, .. } => doc_id,
        }
    }

    fn permission_name(&self) -> &str {
        match self {
            Self::Household { name, .. } => &name.name,
            Self::Application { permission, .. } => permission,
        }
    }

    fn words(&self) -> String {
        format!(
            "permission {} on {} document {}",
            self.permission_name(),
            self.collection(),
            self.doc_id()
        )
    }

    fn household_sources(name: &HouseholdName) -> String {
        if name.expr.is_empty() {
            "to the document's owner only".to_owned()
        } else {
            format!("through {}, and to the document's owner", name.expr)
        }
    }

    fn held_how(&self) -> String {
        match self {
            Self::Household { name, .. } => {
                format!(
                    "The document policy gives it {}.",
                    Self::household_sources(name)
                )
            }
            Self::Application {
                collection,
                permission,
                ..
            } => format!(
                "Native ACP on {collection} grants you {permission} on this document (as its owner or through a relation in its attached policy)."
            ),
        }
    }

    fn lacking_how(&self, subject: &::identity::Did) -> String {
        match self {
            Self::Household {
                collection,
                doc_id,
                name,
            } => {
                let relations = name.granting_relations();
                let given = format!(
                    "The document policy gives {} on {} documents {}.",
                    name.name,
                    name.resource,
                    Self::household_sources(name)
                );
                if relations.is_empty() {
                    return format!("{given} No relationship on this document grants it.");
                }
                format!(
                    "{given} An actor cannot add a relationship for itself unless it already manages that relation: the document's owner or a manager of the relation grants one with policy grant --subject {} --collection {collection} --doc {doc_id} --relation RELATION, where RELATION is {}.",
                    subject.as_str(),
                    relations.join(" or ")
                )
            }
            Self::Application {
                collection,
                doc_id,
                permission,
            } => format!(
                "Native ACP on {collection} does not grant you {permission} on this document. The document's owner or a manager of a relation that confers {permission} in {collection}'s policy grants one with policy grant --subject {} --collection {collection} --doc {doc_id} --relation RELATION; list direct relationships with policy get --collection {collection} --doc {doc_id}.",
                subject.as_str()
            ),
        }
    }

    fn target_json(&self) -> Value {
        match self {
            Self::Household {
                collection,
                doc_id,
                name,
            } => json!({
                "kind": "document_permission",
                "collection": collection,
                "doc_id": doc_id,
                "resource": name.resource,
                "permission": name.name,
            }),
            Self::Application {
                collection,
                doc_id,
                permission,
            } => json!({
                "kind": "document_permission",
                "collection": collection,
                "doc_id": doc_id,
                "permission": permission,
            }),
        }
    }

    fn check_argv(&self, verb: &str) -> Value {
        json!({"argv": [
            "policy", verb, "--collection", self.collection(), "--doc", self.doc_id(),
            "--permission", self.permission_name(),
        ]})
    }
}

/// A named target placed on its document.
enum Placed {
    Target(PolicyTarget),
    Permission(DocumentPermission),
}

#[derive(Debug)]
struct PolicyCall {
    subject: ::identity::Did,
    is_self: bool,
    subject_given: bool,
    target: Option<PolicyTarget>,
    permission: Option<DocumentPermission>,
}

fn guidance(message: impl Into<String>, next_call: Value) -> anyhow::Error {
    CommandGuidance {
        message: message.into(),
        next_call,
    }
    .into()
}

fn ensure_options(parsed: &ParsedArgs, verb: &str) -> Result<()> {
    let allowed: &[&str] = match verb {
        "get" => &["subject", "collection", "doc"],
        "create" => &["definition"],
        _ => &["subject", "permission", "collection", "doc", "relation"],
    };
    if let Some(name) = parsed
        .options
        .keys()
        .find(|name| !allowed.contains(&name.as_str()))
    {
        return Err(guidance(
            format!(
                "policy {verb} does not accept --{name}; accepted: {}",
                allowed
                    .iter()
                    .map(|o| format!("--{o}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            json!({"argv": ["policy", "--help"]}),
        ));
    }
    anyhow::ensure!(
        parsed.positionals.is_empty() && parsed.switches.is_empty(),
        "policy {verb} takes named options only; see [\"help\",\"policy\"]"
    );
    Ok(())
}

fn unknown_permission(word: &str) -> anyhow::Error {
    guidance(
        format!("unknown permission {word:?}; --permission takes a node permission (policy get lists the ones held, e.g. read-document) or a relation or permission of the document policy, bare or as resource#name (e.g. manage_agents, nodes#administrator)"),
        json!({"argv": ["policy", "get"]}),
    )
}

fn application_use_relation(collection: &str, doc_id: &str, word: &str) -> anyhow::Error {
    let relation_hint = if word.contains('#') {
        format!("pass --collection {collection} --doc {doc_id} --relation RELATION")
    } else {
        format!("pass --collection {collection} --doc {doc_id} --relation {word}")
    };
    guidance(
        format!(
            "{collection} uses an application policy, not the Household policy: --permission checks read, update or delete on {collection} documents, not {word:?}. To check or change a relation on {collection} document {doc_id}, {relation_hint}, or list relationships with policy get --collection {collection} --doc {doc_id}."
        ),
        json!({"argv": ["policy", "get", "--collection", collection, "--doc", doc_id]}),
    )
}

/// A node permission, a document permission or relation (`--permission`, with
/// or without `--collection` and `--doc`), or one document relationship
/// (`--collection`, `--doc`, `--relation`).
fn parse_target(parsed: &ParsedArgs) -> Result<Option<NamedTarget>> {
    let permission = parsed.one("permission")?;
    let collection = parsed.one("collection")?;
    let doc_id = parsed.one("doc")?;
    let relation = parsed.one("relation")?;
    match (permission, collection, doc_id, relation) {
        (None, None, None, None) => Ok(None),
        (Some(name), None, None, None) if NodePermission::parse(name).is_some() => {
            Ok(NodePermission::parse(name).map(NamedTarget::Node))
        }
        (Some(word), None, None, None) => {
            match policy_names::classify(PermissionScope::Household("nodes"), word)? {
                PermissionClassification::HouseholdPermission(name)
                | PermissionClassification::HouseholdRelation(name) => {
                    Ok(Some(NamedTarget::HouseholdNode(name)))
                }
                PermissionClassification::HouseholdMisplaced(names) => {
                    Err(misplaced_name(word, &names, None))
                }
                PermissionClassification::HouseholdUnknown => Err(unknown_permission(word)),
                PermissionClassification::ApplicationPermission(_)
                | PermissionClassification::ApplicationUseRelation => unreachable!(),
            }
        }
        (Some(word), Some(collection), Some(doc_id), None) => {
            let scope = match gents_protocol::schemas::identity_policy_resource(collection) {
                Some(resource) => PermissionScope::Household(resource),
                None => PermissionScope::Application,
            };
            match policy_names::classify(scope, word)? {
                PermissionClassification::HouseholdPermission(name) => {
                    Ok(Some(NamedTarget::Permission(DocumentPermission::Household {
                        collection: collection.to_owned(),
                        doc_id: doc_id.to_owned(),
                        name,
                    })))
                }
                PermissionClassification::HouseholdRelation(name) => {
                    Ok(Some(NamedTarget::Relation {
                        collection: collection.to_owned(),
                        doc_id: doc_id.to_owned(),
                        relation: name.name,
                    }))
                }
                PermissionClassification::HouseholdMisplaced(names) => {
                    Err(misplaced_name(word, &names, Some(collection)))
                }
                PermissionClassification::HouseholdUnknown => Err(unknown_permission(word)),
                PermissionClassification::ApplicationPermission(permission) => Ok(Some(
                    NamedTarget::Permission(DocumentPermission::Application {
                        collection: collection.to_owned(),
                        doc_id: doc_id.to_owned(),
                        permission,
                    }),
                )),
                PermissionClassification::ApplicationUseRelation => {
                    Err(application_use_relation(collection, doc_id, word))
                }
            }
        }
        (None, Some(collection), Some(doc_id), Some(relation)) => Ok(Some(NamedTarget::Relation {
            collection: collection.to_owned(),
            doc_id: doc_id.to_owned(),
            relation: relation.to_owned(),
        })),
        _ => Err(guidance(
            "name one target: --permission NAME for a node permission or a relation or permission of this Node; --collection, --doc and --permission NAME for one of another document; or --collection, --doc and --relation for a document relationship",
            json!({"argv": ["policy", "--help"]}),
        )),
    }
}

fn via_words(via: &PermissionVia) -> String {
    match via {
        PermissionVia::Owner => "as node owner".to_owned(),
        PermissionVia::Admin => "as admin, which includes DAC bypass".to_owned(),
        PermissionVia::Direct => "direct grant".to_owned(),
        PermissionVia::Source { path } => format!("through {}", path.join(" > ")),
    }
}

fn target_words(target: &PolicyTarget) -> String {
    match target {
        PolicyTarget::Node(permission) => format!("node permission {}", permission.as_str()),
        PolicyTarget::Relation {
            collection,
            doc_id,
            relation,
        } => format!("relation {relation} on {collection} document {doc_id}"),
    }
}

/// The `policy` argv that applies `verb` to the same subject and target.
fn change_argv(verb: &str, subject: &::identity::Did, target: &PolicyTarget) -> Value {
    let mut argv = vec![
        "policy".to_owned(),
        verb.to_owned(),
        "--subject".to_owned(),
        subject.as_str().to_owned(),
    ];
    match target {
        PolicyTarget::Node(permission) => {
            argv.extend(["--permission".to_owned(), permission.as_str().to_owned()]);
        }
        PolicyTarget::Relation {
            collection,
            doc_id,
            relation,
        } => argv.extend([
            "--collection".to_owned(),
            collection.clone(),
            "--doc".to_owned(),
            doc_id.clone(),
            "--relation".to_owned(),
            relation.clone(),
        ]),
    }
    json!({ "argv": argv })
}

fn target_json(target: Option<&PolicyTarget>) -> Value {
    match target {
        None => Value::Null,
        Some(PolicyTarget::Node(permission)) => {
            json!({"kind": "node_permission", "permission": permission.as_str()})
        }
        Some(PolicyTarget::Relation {
            collection,
            doc_id,
            relation,
        }) => json!({
            "kind": "document_relationship",
            "collection": collection,
            "doc_id": doc_id,
            "relation": relation,
        }),
    }
}

impl PolicyCall {
    fn who(&self) -> &'static str {
        if self.is_self {
            "you"
        } else {
            "the subject"
        }
    }
}

fn read_refusal(subject: &::identity::Did, error: ConfigClientError) -> anyhow::Error {
    guidance(
        format!(
            "cannot read the node permissions of {}: {error}. DefraDB shows them to the subject itself, to an admin, or to an Agent holding NacStatus. Your own are readable with policy get.",
            subject.as_str()
        ),
        json!({"argv": ["policy", "get"]}),
    )
}

/// Node permissions this Agent keeps against its own revoke while
/// `self_config_no_lockout` is set: its baseline and policy delegation (Lean
/// `Identity.GrantSets.lockoutProtected`).
fn lockout_protected(permission: NodePermission) -> bool {
    GrantSet::AgentBaseline.permissions().contains(&permission)
        || GrantSet::PolicyDelegate.permissions().contains(&permission)
}

/// Lean `Tools.SessionCustody.relationChangeOffered`.
fn relation_change_offered(collection: &str, _relation: &str, _revoke: bool) -> bool {
    match gents_protocol::schemas::identity_policy_resource(collection) {
        Some(resource) => !is_session(resource) && !is_question_resource(resource),
        None => true,
    }
}

fn is_session(resource: &str) -> bool {
    resource == gents_protocol::schemas::SESSION_POLICY_RESOURCE
}

/// Lean `Tools.SessionCustody.questionResources`.
fn is_question_resource(resource: &str) -> bool {
    resource == gents_protocol::schemas::QUESTION_POLICY_RESOURCE
        || resource == gents_protocol::schemas::QUESTION_ANSWER_POLICY_RESOURCE
}

/// The refusal of a relation change the policy tool does not offer: any
/// change on a question or its answer, or any change on a session document. It
/// names the check that shows the relation, which stays as it is.
fn relation_change_refused(
    verb: &str,
    subject: &::identity::Did,
    collection: &str,
    doc_id: &str,
    relation: &str,
    revoke: bool,
) -> anyhow::Error {
    let question = gents_protocol::schemas::identity_policy_resource(collection)
        .is_some_and(is_question_resource);
    let message = if question {
        format!(
            "policy {verb} refused for relation {relation} on {collection} document {doc_id}: who a question is put to is decided when it is asked, and an Agent never changes who reads or answers a question or reads its answer. The relation stays as it is."
        )
    } else if revoke {
        format!(
            "policy revoke refused for relation {relation} on {collection} document {doc_id}: an Agent never removes a relation of a session or deletes one, because a session's relations carry its User's access to the Agent's activity. The relation stays; a User who administers this Agent can withdraw it."
        )
    } else {
        format!(
            "policy grant refused for relation {relation} on {collection} document {doc_id}: an Agent never changes a relation of a session. A User who owns the session or administers this Agent manages session access."
        )
    };
    guidance(
        message,
        json!({"argv": [
            "policy", "check", "--subject", subject.as_str(), "--collection", collection,
            "--doc", doc_id, "--relation", relation,
        ]}),
    )
}

/// Lean `Identity.GrantSets.selfChangeKeepsLockout` for a node permission and
/// `relationChangeKeepsLockout` for a document relation.
fn keeps_lockout(no_lockout: bool, is_self: bool, delete: bool, target: &PolicyTarget) -> bool {
    if !(no_lockout && is_self) {
        return true;
    }
    match target {
        PolicyTarget::Node(permission) => !(delete && lockout_protected(*permission)),
        PolicyTarget::Relation { .. } => !delete,
    }
}

/// Permissions the subject holds, with the paths that give each one.
fn permission_ways(provenance: &[PermissionProvenance], permission: NodePermission) -> Vec<String> {
    provenance
        .iter()
        .filter(|entry| entry.permission == permission)
        .map(|entry| via_words(&entry.via))
        .collect()
}

/// A relationship check needs the document's relationships, which DefraDB
/// lists only for its owner or a manager of its relations. The refusal names
/// the permissions the relation gives, which this agent can check for itself.
fn relationships_unreadable(
    collection: &str,
    doc_id: &str,
    relation: &str,
    error: &ConfigClientError,
) -> anyhow::Error {
    let household_resource = gents_protocol::schemas::identity_policy_resource(collection);
    let given = household_resource
        .and_then(|resource| policy_names::permissions_given_by(resource, relation).ok())
        .unwrap_or_default();
    let unreadable = format!("cannot read the relationships of {collection} {doc_id}: {error}");
    match given.first() {
        Some(permission) => guidance(
            format!(
                "{unreadable}. Only the document's owner or a manager of its relations lists them. {relation} gives {}; policy check with that permission answers whether you hold it",
                given.join(", ")
            ),
            json!({"argv": [
                "policy", "check", "--collection", collection, "--doc", doc_id,
                "--permission", permission,
            ]}),
        ),
        None if household_resource.is_none() => guidance(
            format!(
                "{unreadable}. Only the document's owner or a manager of its relations lists them. To check whether you hold read, update or delete on {collection} document {doc_id}, run policy check --collection {collection} --doc {doc_id} --permission read"
            ),
            json!({"argv": [
                "policy", "check", "--collection", collection, "--doc", doc_id,
                "--permission", "read",
            ]}),
        ),
        None => guidance(unreadable, json!({"argv": ["policy", "get"]})),
    }
}

/// A Household word that the named document's policy resource does not
/// declare, or that no document was named for.
fn misplaced_name(word: &str, names: &[HouseholdName], collection: Option<&str>) -> anyhow::Error {
    let mut resources = names
        .iter()
        .map(|name| name.resource.as_str())
        .collect::<Vec<_>>();
    resources.dedup();
    let kind = names.first().map_or("name", HouseholdName::kind);
    let bare = names.first().map_or(word, |name| name.name.as_str());
    let message = match collection {
        Some(collection) => format!(
            "{collection} documents have no {kind} {bare:?} in the document policy; it belongs to {} documents",
            resources.join(", ")
        ),
        None => format!(
            "{word:?} is a {kind} of {} documents, not of the Node; name the document with --collection COLLECTION --doc DOC_ID --permission {bare}",
            resources.join(", ")
        ),
    };
    guidance(message, json!({"argv": ["policy", "--help"]}))
}

impl ConfigCommandTool {
    async fn place_target(&self, named: NamedTarget) -> Result<Placed> {
        match named {
            NamedTarget::Node(permission) => Ok(Placed::Target(PolicyTarget::Node(permission))),
            NamedTarget::Relation {
                collection,
                doc_id,
                relation,
            } => Ok(Placed::Target(PolicyTarget::Relation {
                collection,
                doc_id,
                relation,
            })),
            NamedTarget::Permission(permission) => Ok(Placed::Permission(permission)),
            NamedTarget::HouseholdNode(name) => {
                let doc_id = self.node_document().await?;
                Ok(if name.is_permission {
                    Placed::Permission(DocumentPermission::Household {
                        collection: "Node".to_owned(),
                        doc_id,
                        name,
                    })
                } else {
                    Placed::Target(PolicyTarget::Relation {
                        collection: "Node".to_owned(),
                        doc_id,
                        relation: name.name,
                    })
                })
            }
        }
    }

    /// What this agent natively holds of `permissions` on one document, or on
    /// this Node's document when none is named.
    async fn own_document_permissions(
        &self,
        document: Option<(&str, &str)>,
        permissions: &[String],
    ) -> Result<gents_store::identity::ObservedDocumentPermissions> {
        gents_store::identity::observe_document_permissions(
            &self.core.node_handle(),
            &self.node_did,
            &self.core.identity()?,
            document,
            permissions,
        )
        .await?
        .ok_or_else(|| {
            guidance(
                "this node's Node document is not available to the runtime; name the document with --collection Node --doc DOC_ID",
                json!({"argv": ["policy", "--help"]}),
            )
        })
    }

    async fn node_document(&self) -> Result<String> {
        Ok(self.own_document_permissions(None, &[]).await?.doc_id)
    }

    /// The Node's permissions in the Household policy, each with whether this
    /// agent holds it.
    async fn node_document_permissions(&self) -> Result<Vec<(String, bool)>> {
        let names = policy_names::household_names()?
            .into_iter()
            .filter(|name| name.is_permission && name.resource == "nodes")
            .map(|name| name.name)
            .collect::<Vec<_>>();
        let observed = self.own_document_permissions(None, &names).await?;
        Ok(names.into_iter().zip(observed.held).collect())
    }

    async fn permission_answer(
        &self,
        call: &PolicyCall,
        permission: &DocumentPermission,
    ) -> Result<String> {
        if !call.is_self {
            return Err(guidance(
                format!(
                    "a document permission is answered for this agent only; for another subject check a direct relation with --collection {} --doc {} --relation RELATION or list the direct relationships of {} document {}",
                    permission.collection(),
                    permission.doc_id(),
                    permission.collection(),
                    permission.doc_id(),
                ),
                json!({"argv": [
                    "policy", "get", "--collection", permission.collection(), "--doc", permission.doc_id(),
                ]}),
            ));
        }
        let permission_name = permission.permission_name().to_owned();
        let held = self
            .own_document_permissions(
                Some((permission.collection(), permission.doc_id())),
                std::slice::from_ref(&permission_name),
            )
            .await?
            .held
            == [true];
        let (answer, how) = if held {
            (
                format!("yes: you hold {}.", permission.words()),
                permission.held_how(),
            )
        } else {
            (
                format!("no: you do not hold {}.", permission.words()),
                permission.lacking_how(&call.subject),
            )
        };
        ordered! {
            "answer": answer,
            "how_to_proceed": how,
            "metadata": json!({
                "subject_did": call.subject.as_str(),
                "target": permission.target_json(),
            }),
        }
        .pretty()
    }

    /// A permission is derived, so a grant or revoke of it names the
    /// relations that give it and the call that explains who grants them.
    fn derived_permission(verb: &str, permission: &DocumentPermission) -> anyhow::Error {
        let message = match permission {
            DocumentPermission::Household { name, .. } => {
                let relations = name.granting_relations();
                let instead = if relations.is_empty() {
                    "no relationship on the document gives it".to_owned()
                } else {
                    format!(
                        "policy {verb} a relation that gives it instead: {}",
                        relations.join(" or ")
                    )
                };
                format!(
                    "{} is derived by the document policy ({}) and is never granted or revoked itself; {instead}",
                    permission.words(),
                    DocumentPermission::household_sources(name)
                )
            }
            DocumentPermission::Application {
                collection, doc_id, ..
            } => format!(
                "{} is derived by {collection}'s access policy and is never granted or revoked itself; policy {verb} a relation of that policy instead with --collection {collection} --doc {doc_id} --relation RELATION",
                permission.words()
            ),
        };
        guidance(message, permission.check_argv("explain"))
    }

    pub(super) async fn policy(&self, argv: &[String]) -> Result<String> {
        self.ensure_resource("policy")?;
        let verb = argv.first().map(String::as_str).unwrap_or_default();
        if !VERBS.contains(&verb) {
            let valid = VERBS.join(", ");
            let (message, next_call) = match verb {
                "preview" => (
                    format!(
                        "policy has no preview verb (policy changes apply directly); valid verbs: {valid}"
                    ),
                    json!({"argv": ["policy", "--help"]}),
                ),
                "list" => (
                    format!(
                        "policy has no list verb; use policy get (or db schema collection get NAME for collection @policy bindings). Valid verbs: {valid}"
                    ),
                    json!({"argv": ["policy", "get"]}),
                ),
                _ => (
                    format!("unknown policy verb {verb:?}; valid verbs: {valid}"),
                    json!({"argv": ["policy", "--help"]}),
                ),
            };
            return Err(guidance(message, next_call));
        }
        let parsed = ParsedArgs::parse(&argv[1..])?;
        ensure_options(&parsed, verb)?;
        if verb == "create" {
            return self.policy_create(&parsed).await;
        }
        let call = self.policy_call(&parsed, verb).await?;
        let access = self.core.access()?;
        match (verb, &call.permission) {
            ("get", _) => self.policy_get(&access, &parsed, &call).await,
            ("check" | "explain", Some(permission)) => {
                self.permission_answer(&call, permission).await
            }
            ("check" | "explain", None) => {
                self.policy_answer(&access, &call, verb == "explain").await
            }
            (_, Some(permission)) => Err(Self::derived_permission(verb, permission)),
            (_, None) => self.policy_change(&access, &call, verb == "grant").await,
        }
    }

    /// Registers an admitted document access policy as this agent (Lean
    /// `Identity.ApplicationPolicy`), which native NAC admits only while it
    /// holds `add-dac-policy`.
    async fn policy_create(&self, parsed: &ParsedArgs) -> Result<String> {
        let help = json!({"argv": ["policy", "create", "--help"]});
        let definition = parsed.one("definition")?.ok_or_else(|| {
            guidance(
                "policy create needs options.definition, a policy object",
                help.clone(),
            )
        })?;
        let policy: ApplicationPolicy = serde_json::from_str(definition).map_err(|error| {
            guidance(
                format!("options.definition is not a policy: {error}"),
                help.clone(),
            )
        })?;
        policy.admit().map_err(|refusal| {
            guidance(format!("policy create refused: {refusal}"), help.clone())
        })?;
        let actor = self.core.identity()?;
        let access = self.core.access()?;
        self.execution.enter_mutation();
        let id = access
            .add_document_policy(&policy.yaml())
            .await
            .map_err(|error| {
                guidance(
                    format!("policy create refused: {error}. Registering a policy needs node permission add-dac-policy"),
                    json!({"argv": ["policy", "check", "--permission", "add-dac-policy"]}),
                )
            })?;
        tracing::info!(
            target: "gents::tools::builtin::self_config::policy",
            acting_agent = %actor.as_str(),
            policy_id = %id,
            "document policy registered"
        );
        let directives = policy
            .resources
            .iter()
            .map(|resource| format!("@policy(id: \"{id}\", resource: \"{}\")", resource.name))
            .collect::<Vec<_>>();
        ordered! {
            "answer": format!("Created document policy {:?} with ID {id}.", policy.name),
            "attach": directives,
            "how_to_proceed": "Put one attach line on a new collection's type with db [\"schema\",\"collection\",\"create\"]; an existing collection keeps its binding. Each document then belongs to the agent that creates it, and others reach it only through policy grant --subject AGENT_DID --collection COLLECTION --doc DOC_ID --relation RELATION.",
            "metadata": json!({
                "policy_id": id,
                "acting_agent_did": actor.as_str(),
                "policy": policy.yaml(),
            }),
        }
        .pretty()
    }

    async fn policy_call(&self, parsed: &ParsedArgs, verb: &str) -> Result<PolicyCall> {
        let actor = self.core.identity()?;
        let (target, permission) = match parse_target(parsed) {
            _ if verb == "get" => (None, None),
            Ok(Some(named)) => match self.place_target(named).await? {
                Placed::Target(target) => (Some(target), None),
                Placed::Permission(permission) => (None, Some(permission)),
            },
            Ok(None) => (None, None),
            Err(error) => return Err(error),
        };
        let subject_given = parsed.one("subject")?.is_some();
        let (subject, is_self) = match parsed.one("subject")? {
            None | Some("self") => (actor.clone(), true),
            Some(value) if value.starts_with("did:") => {
                let subject = ::identity::Did::new(value.to_owned())
                    .context("subject must be self, an Agent name, or a DID")?;
                let is_self = subject.as_str() == actor.as_str();
                (subject, is_self)
            }
            Some(name) => {
                let did = self.resolve_agent_did(name).await?;
                let is_self = did == actor.as_str();
                (::identity::Did::new(did)?, is_self)
            }
        };
        Ok(PolicyCall {
            subject,
            is_self,
            subject_given,
            target,
            permission,
        })
    }

    async fn subject_provenance(
        &self,
        access: &ConfigAccess,
        call: &PolicyCall,
    ) -> Result<Vec<PermissionProvenance>> {
        access
            .explain_node_subject(&call.subject)
            .await
            .map_err(|error| read_refusal(&call.subject, error))
    }

    async fn policy_get(
        &self,
        access: &ConfigAccess,
        parsed: &ParsedArgs,
        call: &PolicyCall,
    ) -> Result<String> {
        let provenance = self.subject_provenance(access, call).await?;
        let mut permissions = BTreeMap::<String, Vec<String>>::new();
        for entry in &provenance {
            permissions
                .entry(entry.permission.as_str().to_owned())
                .or_default()
                .push(via_words(&entry.via));
        }
        let answer = if permissions.is_empty() {
            format!("{} hold no node permissions.", call.who())
        } else {
            format!(
                "{} hold {} node permissions: {}.",
                call.who(),
                permissions.len(),
                permissions.keys().cloned().collect::<Vec<_>>().join(", ")
            )
        };
        let node_document = if call.is_self {
            Some(self.node_document_permissions().await)
        } else {
            None
        };
        let answer = match &node_document {
            Some(Ok(permissions)) => {
                let names = |held: bool| {
                    let names = permissions
                        .iter()
                        .filter(|(_, holds)| *holds == held)
                        .map(|(name, _)| name.as_str())
                        .collect::<Vec<_>>();
                    if names.is_empty() {
                        "none".to_owned()
                    } else {
                        names.join(", ")
                    }
                };
                format!(
                    "{answer} On this Node's document you hold: {}; you do not hold: {}.",
                    names(true),
                    names(false)
                )
            }
            _ => answer,
        };
        let node_document = node_document.map(|permissions| match permissions {
            Ok(permissions) => json!(permissions
                .into_iter()
                .map(|(permission, held)| json!({"permission": permission, "held": held}))
                .collect::<Vec<_>>()),
            Err(error) => json!({"unavailable": format!("{error:#}")}),
        });
        let next = if call.is_self {
            "policy check --permission NAME to test one, a node permission or a relation or permission of this Node's document; policy grant --subject AGENT --permission NAME to delegate a permission you hold."
        } else {
            "policy check --subject AGENT --permission NAME to test one permission."
        };
        let relations = match (parsed.one("collection")?, parsed.one("doc")?) {
            (Some(collection), Some(doc_id)) => Some(
                access
                    .list_document_relationships(collection, doc_id)
                    .await
                    .map_err(|error| {
                        guidance(
                            format!(
                                "cannot read the relationships of {collection} {doc_id}: {error}. If {collection:?} has no document policy attached, its documents carry no ACP relationships; otherwise only the document's owner or a relation manager lists them."
                            ),
                            json!({"argv": ["help", "policy"]}),
                        )
                    })?,
            ),
            (None, None) => None,
            _ => return Err(guidance(
                "policy get lists a document's relationships only with both --collection and --doc",
                json!({"argv": ["policy", "--help"]}),
            )),
        };
        let relation_rows = relations.as_ref().map(|rows| {
            rows.iter()
                .filter(|row| {
                    !call.subject_given
                        || row.subject == call.subject.as_str()
                        || row.subject == "*"
                })
                .map(|row| json!({"relation": row.relation, "subject": row.subject}))
                .collect::<Vec<_>>()
        });
        ordered! {
            "answer": answer,
            "how_to_proceed": next,
            "node_permissions": provenance.iter().map(|entry| json!({
                "permission": entry.permission.as_str(),
                "via": via_words(&entry.via),
            })).collect::<Vec<_>>(),
            "node_document_permissions": node_document,
            "document_relationships": relation_rows,
            "metadata": json!({
                "subject_did": call.subject.as_str(),
                "provenance": provenance,
            }),
        }
        .pretty()
    }

    async fn policy_answer(
        &self,
        access: &ConfigAccess,
        call: &PolicyCall,
        explain: bool,
    ) -> Result<String> {
        let target = call.target.as_ref().ok_or_else(|| {
            guidance(
                "policy check and explain need a target: --permission NAME, or --collection, --doc and --relation",
                json!({"argv": ["policy", "--help"]}),
            )
        })?;
        let (allowed, ways) = match target {
            PolicyTarget::Node(permission) => {
                let provenance = self.subject_provenance(access, call).await?;
                let ways = permission_ways(&provenance, *permission);
                (!ways.is_empty(), ways)
            }
            PolicyTarget::Relation {
                collection,
                doc_id,
                relation,
            } => {
                let rows = access
                    .list_document_relationships(collection, doc_id)
                    .await
                    .map_err(|error| {
                        relationships_unreadable(collection, doc_id, relation, &error)
                    })?;
                let subject = call.subject.as_str();
                let ways = rows
                    .iter()
                    .filter(|row| {
                        row.relation == *relation && (row.subject == subject || row.subject == "*")
                    })
                    .map(|row| {
                        if row.subject == "*" {
                            "granted to everyone".to_owned()
                        } else {
                            "direct relationship".to_owned()
                        }
                    })
                    .collect::<Vec<_>>();
                (!ways.is_empty(), ways)
            }
        };
        let relation = matches!(target, PolicyTarget::Relation { .. });
        let answer = match (allowed, relation) {
            (true, false) => format!(
                "yes: {} hold {} ({}).",
                call.who(),
                target_words(target),
                ways.join("; ")
            ),
            (false, false) => format!("no: {} do not hold {}.", call.who(), target_words(target)),
            (true, true) => format!(
                "yes: {} hold a direct {} ({}).",
                call.who(),
                target_words(target),
                ways.join("; ")
            ),
            (false, true) => format!(
                "no direct {}: {} have no such relationship.",
                target_words(target),
                call.who()
            ),
        };
        let mut how = match (allowed, relation) {
            (true, true) => "policy revoke with the same target removes this direct relationship; owner, implied-relation and admin paths are not evaluated here.".to_owned(),
            (false, true) => "policy grant with the same target adds it only if this agent manages the relation on that document; owner, implied-relation and admin paths are not evaluated here.".to_owned(),
            (true, false) => "policy revoke with the same target removes a direct grant; paths through Tools or admin remain.".to_owned(),
            (false, false) if explain => self.missing_grant_path(access, call, target).await?,
            (false, false) => "policy explain with the same target names the path or the grant that would allow it.".to_owned(),
        };
        if !allowed
            && explain
            && matches!(target, PolicyTarget::Node(permission) if permission.is_admin_class())
        {
            how = format!("{how} Admin-class permissions are never delegated; only a native admin can change them.");
        }
        ordered! {
            "answer": answer,
            "how_to_proceed": how,
            "metadata": json!({
                "subject_did": call.subject.as_str(),
                "target": target_json(call.target.as_ref()),
            }),
        }
        .pretty()
    }

    /// Names the grant that would allow a missing permission. This Agent can
    /// delegate a node permission only by holding it and `add-nac-relation`,
    /// and never an admin-class permission.
    async fn missing_grant_path(
        &self,
        access: &ConfigAccess,
        call: &PolicyCall,
        target: &PolicyTarget,
    ) -> Result<String> {
        let PolicyTarget::Node(permission) = target else {
            return Ok("Grant the relationship with policy grant; DefraDB allows it only if this Agent manages the relation on that document.".to_owned());
        };
        if permission.is_admin_class() {
            return Ok(format!(
                "{} is admin-class: a non-admin Agent never delegates it, and only a native admin can change it.",
                permission.as_str()
            ));
        }
        let actor = self.core.identity()?;
        let own = access
            .explain_node_subject(&actor)
            .await
            .map_err(|error| read_refusal(&actor, error))?;
        let holds_permission = !permission_ways(&own, *permission).is_empty();
        let holds_operation = !permission_ways(&own, NodePermission::NacRelationAdd).is_empty();
        Ok(match (holds_permission, holds_operation) {
            (true, true) => format!(
                "You hold {} and add-nac-relation, so this grant would be allowed: policy grant --subject {} --permission {}.",
                permission.as_str(),
                call.subject.as_str(),
                permission.as_str()
            ),
            (false, _) => format!(
                "You do not hold {}, so you cannot delegate it. Ask a User with native admin to grant it, or name a permission you hold in policy grant.",
                permission.as_str()
            ),
            (true, false) => "You hold the permission but not add-nac-relation, so you cannot delegate any node permission. Ask a User with native admin to grant add-nac-relation.".to_owned(),
        })
    }

    async fn policy_change(
        &self,
        access: &ConfigAccess,
        call: &PolicyCall,
        grant: bool,
    ) -> Result<String> {
        let verb = if grant { "grant" } else { "revoke" };
        let target = call.target.as_ref().ok_or_else(|| {
            guidance(
                format!("policy {verb} needs a target: --permission NAME, or --collection, --doc, --relation"),
                json!({"argv": ["policy", "--help"]}),
            )
        })?;
        if let PolicyTarget::Relation {
            collection,
            doc_id,
            relation,
        } = target
        {
            if !relation_change_offered(collection, relation, !grant) {
                return Err(relation_change_refused(
                    verb,
                    &call.subject,
                    collection,
                    doc_id,
                    relation,
                    !grant,
                ));
            }
        }
        let actor = self.core.identity()?;
        if !keeps_lockout(self.no_lockout, call.is_self, !grant, target) {
            let who = match target {
                PolicyTarget::Node(_) => "the permissions its own configuration needs; revoke it from another agent, or ask a User with native admin to change this agent",
                PolicyTarget::Relation { .. } => "so it cannot revoke its own way into a document; the document's owner or a manager of the relation can remove it",
            };
            return Err(guidance(
                format!(
                    "self_config_no_lockout keeps {} on this agent, {who}.",
                    target_words(target)
                ),
                json!({"argv": ["policy", "get"]}),
            ));
        }
        self.execution.enter_mutation();
        let changed = match target {
            PolicyTarget::Node(permission) if grant => {
                access
                    .grant_node_permission(&call.subject, *permission)
                    .await
            }
            PolicyTarget::Node(permission) => {
                access
                    .revoke_node_permission(&call.subject, *permission)
                    .await
            }
            PolicyTarget::Relation {
                collection,
                doc_id,
                relation,
            } if grant => {
                access
                    .add_actor_relationship(collection, doc_id, relation, &call.subject)
                    .await
            }
            PolicyTarget::Relation {
                collection,
                doc_id,
                relation,
            } => {
                access
                    .delete_actor_relationship(collection, doc_id, relation, &call.subject)
                    .await
            }
        };
        if let Err(error) = changed {
            return Err(match target {
                PolicyTarget::Node(_) => {
                    let own = match access.explain_node_subject(&actor).await {
                        Ok(provenance) => {
                            let mut names = provenance
                                .iter()
                                .map(|entry| entry.permission.as_str().to_owned())
                                .collect::<Vec<_>>();
                            names.sort();
                            names.dedup();
                            if names.is_empty() {
                                "no node permissions".to_owned()
                            } else {
                                names.join(", ")
                            }
                        }
                        Err(_) => "not readable".to_owned(),
                    };
                    guidance(
                        format!(
                            "policy {verb} refused for {}: {error}. Delegation accepts only permissions this Agent holds, never admin-class permissions or a wildcard subject. You hold: {own}.",
                            target_words(target)
                        ),
                        json!({"argv": ["policy", "get"]}),
                    )
                }
                PolicyTarget::Relation {
                    collection,
                    doc_id,
                    relation,
                } => {
                    let check_permission =
                        gents_protocol::schemas::identity_policy_resource(collection)
                            .and_then(|resource| {
                                policy_names::permissions_given_by(resource, relation)
                                    .ok()
                                    .and_then(|perms| perms.into_iter().next())
                            })
                            .unwrap_or_else(|| "read".to_owned());
                    guidance(
                        format!(
                            "policy {verb} refused for {}: {error}. Changing a document relation requires owning the document or holding a relation whose `manages` list includes `{relation}` (alongside the native `add-dac-relation`/`delete-dac-relation` operation). Ask the document's owner or a manager of `{relation}` to apply it, or check your own access on this document.",
                            target_words(target)
                        ),
                        json!({"argv": [
                            "policy", "check", "--collection", collection, "--doc", doc_id,
                            "--permission", check_permission,
                        ]}),
                    )
                }
            });
        }
        tracing::info!(
            target: "gents::tools::builtin::self_config::policy",
            acting_agent = %actor.as_str(),
            subject = %call.subject.as_str(),
            change = %target_words(target),
            verb,
            "policy change committed"
        );
        let (still, through) = match target {
            PolicyTarget::Node(permission) => match self.subject_provenance(access, call).await {
                Ok(provenance) => {
                    let ways = permission_ways(&provenance, *permission);
                    (!ways.is_empty(), ways.join("; "))
                }
                Err(error) => (false, format!("not readable: {error:#}")),
            },
            PolicyTarget::Relation {
                collection,
                doc_id,
                relation,
            } => match access.list_document_relationships(collection, doc_id).await {
                Ok(rows) => {
                    let subject = call.subject.as_str();
                    let present = rows.iter().any(|row| {
                        row.relation == *relation && (row.subject == subject || row.subject == "*")
                    });
                    (present, String::new())
                }
                Err(error) => (false, format!("not readable: {error}")),
            },
        };
        let answer = format!(
            "{} {} {}{}.",
            if grant { "Granted" } else { "Revoked" },
            target_words(target),
            if grant { "to" } else { "from" },
            if call.is_self {
                " you".to_owned()
            } else {
                format!(" {}", call.subject.as_str())
            }
        );
        let relation = matches!(target, PolicyTarget::Relation { .. });
        let access_now = match (still, through.is_empty(), relation) {
            (true, true, false) => "The subject still holds it.".to_owned(),
            (true, false, false) => format!("The subject still holds it through: {through}."),
            (false, _, false) if through.starts_with("not readable") => format!("The subject's access after this change is {through}."),
            (false, _, false) => "The subject no longer holds it through any path.".to_owned(),
            (true, _, true) => "A direct relationship of this kind remains for the subject on this document.".to_owned(),
            (false, _, true) if through.starts_with("not readable") => format!("The direct relationship's state after this change is {through}."),
            (false, _, true) => "The direct relationship was removed. Access through the document owner, another relation, admin or Tools sources was not evaluated.".to_owned(),
        };
        let mut assumptions = vec![
            "Grants carry no provenance: a revoke removes the direct grant even if someone else made it.".to_owned(),
            "Native DefraDB applied the held-bounded rule to this Agent's own signer; this receipt reports what it accepted.".to_owned(),
            "The requesting User is not carried into this tool; the acting Agent is recorded in metadata.".to_owned(),
        ];
        if relation {
            assumptions.push("Document relationships are read as direct tuples only: owner, implied-relation, admin and Tools paths are not evaluated.".to_owned());
        }
        // Whoever can grant can revoke (Lean `GrantSets.revoke_follows_grant`),
        // so a grant names the call that withdraws it, except on a session,
        // whose relations no Agent removes (Lean `Tools.SessionCustody`).
        let how_to_proceed = if grant {
            match target {
                PolicyTarget::Relation {
                    collection,
                    relation,
                    ..
                } if !relation_change_offered(collection, relation, true) => {
                    json!({
                        "to_withdraw": "a User who administers this Agent; an Agent never removes a relation of a session",
                    })
                }
                _ => json!({
                    "to_withdraw": change_argv("revoke", &call.subject, target),
                }),
            }
        } else {
            json!({
                "to_restore": change_argv("grant", &call.subject, target),
            })
        };
        ordered! {
            "answer": answer,
            "effective_access": access_now,
            "how_to_proceed": how_to_proceed,
            "assumptions": assumptions,
            "metadata": json!({
                "acting_agent_did": actor.as_str(),
                "subject_did": call.subject.as_str(),
                "node_did": self.node_did,
                "change": target_json(call.target.as_ref()),
            }),
        }
        .pretty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(words: &[&str]) -> ParsedArgs {
        let argv = words
            .iter()
            .map(|word| (*word).to_owned())
            .collect::<Vec<_>>();
        ParsedArgs::parse(&argv).expect("argv parses")
    }

    #[test]
    fn target_is_one_node_permission_or_one_relationship() {
        assert!(parse_target(&parsed(&[])).unwrap().is_none());
        assert!(matches!(
            parse_target(&parsed(&["--permission", "read-document"])).unwrap(),
            Some(NamedTarget::Node(NodePermission::DocumentRead))
        ));
        assert!(matches!(
            parse_target(&parsed(&[
                "--collection",
                "Agent",
                "--doc",
                "bae-1",
                "--relation",
                "config_writer"
            ]))
            .unwrap(),
            Some(NamedTarget::Relation { .. })
        ));
        assert!(parse_target(&parsed(&[
            "--permission",
            "read-document",
            "--doc",
            "bae-1"
        ]))
        .is_err());
        assert!(parse_target(&parsed(&["--collection", "Agent"])).is_err());
    }

    #[test]
    fn a_grant_names_the_revoke_of_the_same_target() {
        let subject = ::identity::Did::new("did:key:z6MkSubject".to_owned()).unwrap();
        let target = PolicyTarget::Relation {
            collection: "AgentSession".to_owned(),
            doc_id: "bae-1".to_owned(),
            relation: "reader".to_owned(),
        };
        assert_eq!(
            change_argv("revoke", &subject, &target),
            json!({"argv": [
                "policy", "revoke", "--subject", "did:key:z6MkSubject",
                "--collection", "AgentSession", "--doc", "bae-1", "--relation", "reader",
            ]})
        );
    }

    #[test]
    fn unknown_permission_names_the_next_call() {
        let error = parse_target(&parsed(&["--permission", "not-a-permission"])).unwrap_err();
        let guidance = error.downcast_ref::<CommandGuidance>().expect("guidance");
        assert_eq!(guidance.next_call, json!({"argv": ["policy", "get"]}));
    }

    #[test]
    fn admin_class_permissions_are_named_by_the_native_class() {
        assert!(NodePermission::NacRelationAdd.is_admin_class());
        assert!(NodePermission::DacBypass.is_admin_class());
        assert!(!NodePermission::DocumentRead.is_admin_class());
    }

    #[test]
    fn session_custody_relation_change_matches_lean() {
        gents_lean_vocab::families::session_custody_relation_change::replay(|i| {
            relation_change_offered(&i.collection, &i.relation, i.revoke)
        });
    }

    #[test]
    fn contracts_policy_resource_exposure_matches_lean() {
        gents_lean_vocab::families::contracts_policy_resource_exposure::replay(|i| {
            let categories = i.categories.iter().cloned().collect::<BTreeSet<_>>();
            grants::model_resources_with_catalog(
                &categories,
                false,
                categories.contains("node"),
                false,
            )
            .contains(&"policy")
        });
    }

    #[test]
    fn contracts_policy_tool_words_matches_lean() {
        use gents_lean_vocab::families::contracts_policy_tool_words as family;
        let wire = |classification: PermissionClassification| match classification {
            PermissionClassification::HouseholdPermission(name) => {
                format!("household_permission:{}#{}", name.resource, name.name)
            }
            PermissionClassification::HouseholdRelation(name) => {
                format!("household_relation:{}#{}", name.resource, name.name)
            }
            PermissionClassification::HouseholdMisplaced(_) => "household_misplaced".to_owned(),
            PermissionClassification::HouseholdUnknown => "household_unknown".to_owned(),
            PermissionClassification::ApplicationPermission(name) => {
                format!("application_permission:{name}")
            }
            PermissionClassification::ApplicationUseRelation => {
                "application_use_relation".to_owned()
            }
        };
        family::replay(|i| {
            let names = policy_names::resolve(&i.word).expect("household names parse");
            let on_node = wire(
                policy_names::classify(PermissionScope::Household("nodes"), &i.word)
                    .expect("classify node"),
            );
            let on_agent = wire(
                policy_names::classify(PermissionScope::Household("agents"), &i.word)
                    .expect("classify agent"),
            );
            let on_application = match parse_target(&parsed(&[
                "--collection",
                "ShopOrder",
                "--doc",
                "bae-1",
                "--permission",
                &i.word,
            ])) {
                Ok(Some(NamedTarget::Permission(DocumentPermission::Application {
                    permission,
                    ..
                }))) => format!("application_permission:{permission}"),
                Err(error) => {
                    let guide = error
                        .downcast_ref::<CommandGuidance>()
                        .expect("application guidance");
                    assert_eq!(
                        guide.next_call,
                        json!({"argv": ["policy", "get", "--collection", "ShopOrder", "--doc", "bae-1"]}),
                        "word={}",
                        i.word
                    );
                    assert!(
                        !guide.message.contains("belongs to"),
                        "application collection must not claim Household ownership for {}: {}",
                        i.word,
                        guide.message
                    );
                    "application_use_relation".to_owned()
                }
                other => panic!("unexpected parse_target outcome for {}: {other:?}", i.word),
            };
            family::PolicyWordOutput {
                names: names
                    .into_iter()
                    .map(|name| family::PolicyWordName {
                        resource: name.resource,
                        is_permission: name.is_permission,
                    })
                    .collect(),
                catalog_refusal: gents_protocol::operations::agent::CATALOG_REFUSAL_WORDS
                    .contains(&i.word.as_str()),
                on_node,
                on_agent,
                on_application,
            }
        });
    }

    #[nuclei::test]
    async fn policy_check_and_explain_answer_application_permissions_via_native_acp() {
        let home =
            gents_session::test_support::AgentHome::start("policy-check-app-permissions").await;
        let engineer_did = ::identity::Did::new(home.agent_did().to_owned()).unwrap();
        for permission in GrantSet::PolicyDelegate.permissions() {
            home.node_access()
                .grant_node_permission(&engineer_did, *permission)
                .await
                .unwrap();
        }
        let analyst_binding = home.provision_agent().await;
        gents_inference::test_support::install_test_agent_binding_with_access(
            home.node_did(),
            "Analyst",
            &analyst_binding,
            &home.user_access,
        )
        .await;
        let analyst_identity = home.resolve_agent(&analyst_binding);
        let analyst_did = analyst_binding.agent_did.clone();

        let make_tool =
            |agent_identity: std::sync::Arc<dyn gents_store::identity::NodeIdentity>,
             agent_did: String| {
                let node = home.node.clone();
                let node_identity = home.node_identity.clone();
                async move {
                    let cfg = crate::surface::SelfConfigToolConfig {
                        enabled: true,
                        agent_did,
                        memory_enabled: false,
                        categories: BTreeSet::from(["policy".to_owned()]),
                        no_lockout: false,
                        preview: false,
                        enable_pack_install: false,
                        enable_pack_authority: false,
                        write_collections: BTreeSet::new(),
                        enable_schema_tool: false,
                        host_bash_write: false,
                        process_ceiling: Default::default(),
                        selected_plugins: Vec::new(),
                        ceiling_plugins: None,
                        registry_url: None,
                        plugin_builder: None,
                        ux_preview_assets: None,
                        tenant_bounded: false,
                        tenant_catalog_acp: false,
                    };
                    let mut tools = crate::builtin::self_config::build_runtime_self_config_tools(
                        std::sync::Arc::default(),
                        node,
                        agent_identity,
                        node_identity,
                        &cfg,
                        std::sync::Arc::new(crate::plugin_host::NoPluginHost),
                        std::sync::Arc::new(gents_session::task_run::NoTaskRunService),
                    )
                    .await
                    .expect("build runtime self-config tool");
                    tools.remove(0)
                }
            };
        let engineer_tool =
            make_tool(home.agent_identity.clone(), home.agent_did().to_owned()).await;
        let analyst_tool = make_tool(analyst_identity, analyst_did.clone()).await;

        async fn call(
            tool: &dyn gents_loop::tool::ToolDyn,
            payload: Value,
        ) -> std::result::Result<Value, Value> {
            match tool
                .call(
                    payload.to_string(),
                    &gents_loop::tool::ToolCallEnvelope::default(),
                )
                .await
            {
                Ok(raw) => Ok(serde_json::from_str::<Value>(&raw).expect("valid json output")),
                Err(gents_loop::tool::ToolError::ToolCallError(error)) => {
                    Err(serde_json::from_str::<Value>(&error.to_string())
                        .expect("valid json error"))
                }
                Err(other) => panic!("unexpected tool error: {other}"),
            }
        }

        let receipt = call(
            engineer_tool.as_ref(),
            json!({"argv": ["policy", "create"], "options": {"definition": {
                "name": "Orders access",
                "resources": [{
                    "name": "orders",
                    "relations": [
                        {"name": "reader", "types": ["actor"]},
                        {"name": "writer", "types": ["actor"]},
                        {"name": "deleter", "types": ["actor"]},
                    ],
                    "permissions": [
                        {"name": "read", "relations": ["reader", "writer", "deleter"]},
                        {"name": "update", "relations": ["writer"]},
                        {"name": "delete", "relations": ["deleter"]},
                    ],
                }],
            }}}),
        )
        .await
        .expect("engineer creates application policy");
        let directive = receipt["attach"][0].as_str().expect("attach directive");
        home.node_access()
            .add_collection(&format!("type ShopOrder {directive} {{ item: String }}"))
            .await
            .unwrap();
        let created = home
            .agent_access
            .write(
                "test.policy.create_order",
                r#"mutation { create_ShopOrder(input: {item: "lamp"}) { _docID } }"#,
            )
            .await
            .unwrap();
        let order = gents_store::graphql::created_doc_id(&created, "ShopOrder").unwrap();

        let check_perm = |verb: &str, perm: &str| {
            json!({"argv": [
                "policy", verb, "--collection", "ShopOrder", "--doc", order.as_str(),
                "--permission", perm,
            ]})
        };
        let relation_op = |verb: &str, rel: &str| {
            json!({"argv": [
                "policy", verb, "--subject", analyst_did.as_str(),
                "--collection", "ShopOrder", "--doc", order.as_str(), "--relation", rel,
            ]})
        };

        for verb in ["check", "explain"] {
            for perm in ["read", "update", "delete"] {
                let owner_out = call(engineer_tool.as_ref(), check_perm(verb, perm))
                    .await
                    .unwrap_or_else(|err| panic!("owner {verb} {perm} failed: {err}"));
                assert_eq!(
                    owner_out["answer"].as_str().unwrap(),
                    format!("yes: you hold permission {perm} on ShopOrder document {order}."),
                    "{owner_out}"
                );
                assert_eq!(
                    owner_out["metadata"]["target"]["kind"],
                    "document_permission"
                );
                assert_eq!(owner_out["metadata"]["target"]["collection"], "ShopOrder");
                assert_eq!(owner_out["metadata"]["target"]["permission"], perm);
                assert!(owner_out["metadata"]["target"].get("resource").is_none());

                let analyst_out = call(analyst_tool.as_ref(), check_perm(verb, perm))
                    .await
                    .unwrap_or_else(|err| panic!("analyst {verb} {perm} failed: {err}"));
                assert_eq!(
                    analyst_out["answer"].as_str().unwrap(),
                    format!("no: you do not hold permission {perm} on ShopOrder document {order}."),
                    "{analyst_out}"
                );
                assert!(
                    analyst_out["how_to_proceed"]
                        .as_str()
                        .unwrap()
                        .contains("--relation"),
                    "{analyst_out}"
                );
            }
        }

        call(engineer_tool.as_ref(), relation_op("grant", "reader"))
            .await
            .expect("owner grants reader");
        for verb in ["check", "explain"] {
            let read_out = call(analyst_tool.as_ref(), check_perm(verb, "read"))
                .await
                .unwrap();
            assert!(
                read_out["answer"].as_str().unwrap().starts_with("yes:"),
                "{read_out}"
            );
            for denied in ["update", "delete"] {
                let out = call(analyst_tool.as_ref(), check_perm(verb, denied))
                    .await
                    .unwrap();
                assert!(
                    out["answer"].as_str().unwrap().starts_with("no:"),
                    "{denied}: {out}"
                );
            }
        }

        call(engineer_tool.as_ref(), relation_op("grant", "writer"))
            .await
            .expect("owner grants writer");
        assert!(call(analyst_tool.as_ref(), check_perm("check", "update"))
            .await
            .unwrap()["answer"]
            .as_str()
            .unwrap()
            .starts_with("yes:"));
        assert!(call(analyst_tool.as_ref(), check_perm("check", "delete"))
            .await
            .unwrap()["answer"]
            .as_str()
            .unwrap()
            .starts_with("no:"));

        call(engineer_tool.as_ref(), relation_op("grant", "deleter"))
            .await
            .expect("owner grants deleter");
        assert!(call(analyst_tool.as_ref(), check_perm("check", "delete"))
            .await
            .unwrap()["answer"]
            .as_str()
            .unwrap()
            .starts_with("yes:"));

        for rel in ["reader", "writer", "deleter"] {
            call(engineer_tool.as_ref(), relation_op("revoke", rel))
                .await
                .expect("owner revokes relation");
        }
        for perm in ["read", "update", "delete"] {
            assert!(call(analyst_tool.as_ref(), check_perm("check", perm))
                .await
                .unwrap()["answer"]
                .as_str()
                .unwrap()
                .starts_with("no:"));
        }

        let other_subject = call(
            engineer_tool.as_ref(),
            json!({"argv": [
                "policy", "check", "--subject", analyst_did.as_str(),
                "--collection", "ShopOrder", "--doc", order.as_str(), "--permission", "read",
            ]}),
        )
        .await
        .expect_err("document permission check for another subject is refused");
        let other_msg = other_subject["error"].as_str().unwrap();
        assert!(
            other_msg.contains("answered for this agent only") && other_msg.contains("--relation"),
            "{other_subject}"
        );
        assert_eq!(
            other_subject["recovery"]["next_call"],
            json!({"argv": ["policy", "get", "--collection", "ShopOrder", "--doc", order.as_str()]})
        );

        for non_standard in ["reader", "reviewer", "manage_agents", "nodes#read"] {
            let err = call(engineer_tool.as_ref(), check_perm("check", non_standard))
                .await
                .expect_err("non-standard application permission steers to --relation");
            let msg = err["error"].as_str().unwrap();
            assert!(
                msg.contains("--relation") && !msg.contains("belongs to"),
                "{non_standard}: {err}"
            );
            assert_eq!(
                err["recovery"]["next_call"],
                json!({"argv": ["policy", "get", "--collection", "ShopOrder", "--doc", order.as_str()]}),
                "{non_standard}: {err}"
            );
        }

        let derived = call(engineer_tool.as_ref(), check_perm("grant", "read"))
            .await
            .expect_err("granting derived application permission is refused");
        assert!(
            derived["error"].as_str().unwrap().contains("--relation"),
            "{derived}"
        );
        assert_eq!(
            derived["recovery"]["next_call"],
            check_perm("explain", "read")
        );

        let node_refusal = call(
            analyst_tool.as_ref(),
            json!({"argv": [
                "policy", "grant", "--subject", home.agent_did(), "--permission", "delete-document",
            ]}),
        )
        .await
        .expect_err("agent without delete-document cannot delegate it");
        let node_msg = node_refusal["error"].as_str().unwrap();
        assert!(
            node_msg.contains("Delegation accepts only permissions this Agent holds")
                && node_msg.contains("You hold:"),
            "node permission refusal must explain node delegation: {node_refusal}"
        );
        assert_eq!(
            node_refusal["recovery"]["next_call"],
            json!({"argv": ["policy", "get"]})
        );

        for verb in ["grant", "revoke"] {
            let rel_refusal = call(
                analyst_tool.as_ref(),
                json!({"argv": [
                    "policy", verb, "--subject", home.agent_did(),
                    "--collection", "ShopOrder", "--doc", order.as_str(), "--relation", "reader",
                ]}),
            )
            .await
            .expect_err(&format!(
                "non-owner analyst cannot {verb} document relation"
            ));
            let rel_msg = rel_refusal["error"].as_str().unwrap();
            assert!(
                rel_msg.contains("owning the document or holding a relation whose `manages` list includes `reader`")
                    && rel_msg.contains("add-dac-relation")
                    && rel_msg.contains("delete-dac-relation"),
                "document relation {verb} refusal must explain ownership, manages, and native DAC ops: {rel_refusal}"
            );
            assert!(
                !rel_msg.contains("Delegation accepts only permissions")
                    && !rel_msg.contains("You hold:")
                    && !rel_msg.contains("no node permissions")
                    && !rel_msg.contains("not by node permissions"),
                "document relation {verb} refusal must not emit misleading node-permission text: {rel_refusal}"
            );
            let next_call = rel_refusal["recovery"]["next_call"].clone();
            assert_eq!(
                next_call,
                json!({"argv": [
                    "policy", "check", "--collection", "ShopOrder", "--doc", order.as_str(),
                    "--permission", "read",
                ]})
            );
            let checked = call(analyst_tool.as_ref(), next_call)
                .await
                .expect("returned recovery next_call must succeed for non-owner analyst");
            assert!(
                checked["answer"].as_str().unwrap().starts_with("no:"),
                "{checked}"
            );
        }

        // Refused before any store call, so it holds for a question's owner,
        // whom document ACP would let change the relation.
        for collection in [
            gents_protocol::schemas::QUESTION_NAME,
            gents_protocol::schemas::QUESTION_ANSWER_NAME,
        ] {
            for verb in ["grant", "revoke"] {
                let refusal = call(
                    engineer_tool.as_ref(),
                    json!({"argv": [
                        "policy", verb, "--subject", analyst_did.as_str(),
                        "--collection", collection, "--doc", "question-doc",
                        "--relation", "recipient",
                    ]}),
                )
                .await
                .expect_err("no Agent changes who a question is put to");
                let message = refusal["error"].as_str().unwrap();
                assert!(
                    message.contains(&format!("policy {verb} refused for relation recipient"))
                        && message.contains("never changes who reads or answers a question"),
                    "{collection} {verb}: {refusal}"
                );
            }
        }

        // policy get on a collection with no policy must NOT loop back to policy get.
        home.node_access()
            .add_collection("type UnprotectedNote { body: String }")
            .await
            .unwrap();
        let created_note = home
            .agent_access
            .write(
                "test.policy.create_unprotected_note",
                r#"mutation { create_UnprotectedNote(input: {body: "hi"}) { _docID } }"#,
            )
            .await
            .unwrap();
        let note_id =
            gents_store::graphql::created_doc_id(&created_note, "UnprotectedNote").unwrap();
        let no_policy_err = call(
            engineer_tool.as_ref(),
            json!({"argv": ["policy", "get", "--collection", "UnprotectedNote", "--doc", note_id.as_str()]}),
        )
        .await
        .expect_err("policy get on collection without policy fails");
        assert_eq!(
            no_policy_err["recovery"]["next_call"],
            json!({"argv": ["help", "policy"]}),
            "policy get error must not loop back to policy get: {no_policy_err}"
        );
        assert_ne!(
            no_policy_err["recovery"]["next_call"]["argv"][0],
            json!("policy"),
            "{no_policy_err}"
        );
        // Replaying the recovery call must succeed (plain help text or JSON).
        let help_replay = engineer_tool
            .call(
                no_policy_err["recovery"]["next_call"].to_string(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("recovery help policy call must succeed");
        assert!(help_replay.contains("policy"), "{help_replay}");

        for (bad_verb, expected_fragment) in [
            ("preview", "has no preview verb"),
            ("list", "has no list verb"),
            ("bogus", "unknown policy verb"),
        ] {
            let err = call(
                engineer_tool.as_ref(),
                json!({"argv": ["policy", bad_verb]}),
            )
            .await
            .expect_err("unknown policy verb must fail");
            let msg = err["error"].as_str().unwrap();
            assert!(
                msg.contains(expected_fragment)
                    && msg.contains("get, check, explain, grant, revoke, create"),
                "bad_verb={bad_verb}: {err}"
            );
        }
    }

    #[test]
    fn contracts_policy_lockout_matches_lean() {
        gents_lean_vocab::families::contracts_policy_lockout::replay(|i| {
            let owned = GrantSet::AgentBaseline
                .permissions()
                .iter()
                .chain(GrantSet::PolicyDelegate.permissions())
                .map(|permission| permission.as_str().to_owned())
                .collect::<BTreeSet<_>>();
            let relation = PolicyTarget::Relation {
                collection: "Order".to_owned(),
                doc_id: "bae-order".to_owned(),
                relation: "reader".to_owned(),
            };
            gents_lean_vocab::families::contracts_policy_lockout::LockoutOutput {
                protected: owned.into_iter().collect(),
                kept: i
                    .rows
                    .iter()
                    .map(|row| {
                        let permission = NodePermission::parse(row.permission.as_str())
                            .expect("modeled permission");
                        keeps_lockout(
                            row.no_lockout,
                            row.is_self,
                            row.delete,
                            &PolicyTarget::Node(permission),
                        )
                    })
                    .collect(),
                relation_kept: i
                    .relation_rows
                    .iter()
                    .map(|row| keeps_lockout(row.no_lockout, row.is_self, row.delete, &relation))
                    .collect(),
            }
        });
    }
}
