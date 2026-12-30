use std::sync::Arc;

use acp::policy_yaml::{build_policy, parse_policy_yaml};
use acp::{DocumentACP as _, MemoryZanzibarStore, Subject, ZanzibarDocumentACP, ZanzibarStore};
use gents_lean_vocab::families;
use rapidhash::{HashMapExt, RapidHashMap};

use super::super::*;
use super::TestResult;

fn deterministic_did(seed_byte: u8) -> identity::Did {
    let kp = crypto::ed25519_key_from_seed(&[seed_byte; 32]).expect("ed25519 key");
    let raw = identity::RawIdentity::from_bytes(crypto::KeyType::Ed25519, &kp).expect("raw id");
    identity::Identity::did(&raw).expect("did")
}

struct Rc9Actors {
    user: identity::Did,
    admin: identity::Did,
    runtime: identity::Did,
    tenant_owner: identity::Did,
    agent: identity::Did,
    replier: identity::Did,
    outsider: identity::Did,
}

impl Rc9Actors {
    fn new() -> Self {
        Self {
            user: deterministic_did(1),
            admin: deterministic_did(2),
            runtime: deterministic_did(3),
            tenant_owner: deterministic_did(4),
            agent: deterministic_did(5),
            replier: deterministic_did(6),
            outsider: deterministic_did(7),
        }
    }

    fn resolve(&self, name: &str) -> &identity::Did {
        match name {
            "user" => &self.user,
            "admin" => &self.admin,
            "runtime" => &self.runtime,
            "tenant-owner" => &self.tenant_owner,
            "agent" => &self.agent,
            "replier" => &self.replier,
            "outsider" => &self.outsider,
            other => panic!("unexpected create-gate actor: {other}"),
        }
    }
}

async fn seed_docs(
    acp: &ZanzibarDocumentACP,
    policy_id: &str,
    docs: &[(&identity::Did, &str, &str)],
) -> TestResult {
    for &(owner, res, id) in docs {
        acp.register_doc_object(owner, policy_id, res, id, &[])
            .await?;
    }
    Ok(())
}

async fn seed_rels(
    acp: &ZanzibarDocumentACP,
    policy_id: &str,
    rels: Vec<(&identity::Did, &str, &str, &str, Subject)>,
) -> TestResult {
    for (owner, res, id, rel, subj) in rels {
        acp.add_relationship(owner, subj, policy_id, res, id, rel, &[])
            .await?;
    }
    Ok(())
}

async fn build_rc9_zanzibar_stage(
    stage: MigrationStage,
    actors: &Rc9Actors,
) -> TestResult<(ZanzibarDocumentACP, String)> {
    let policy = build_policy(
        &parse_policy_yaml(gents_protocol::schemas::AGENT_OWNERSHIP_POLICY)
            .map_err(|e| std::io::Error::other(e.to_string()))?,
        0,
    )?;
    let policy_id = policy.id.clone();
    let store = Arc::new(MemoryZanzibarStore::new());
    store.store_policy(&policy).await?;
    let acp = ZanzibarDocumentACP::new(store);
    if stage == MigrationStage::Stage0Roots {
        return Ok((acp, policy_id));
    }

    let u = &actors.user;
    let rt = &actors.runtime;
    let ag = &actors.agent;
    let rp = &actors.replier;
    let es = Subject::entity_set;
    let ent = |d: &identity::Did| Subject::Entity(d.clone());

    seed_docs(
        &acp,
        &policy_id,
        &[(u, "nodes", "new-node"), (ag, "questions", "new-question")],
    )
    .await?;
    seed_rels(
        &acp,
        &policy_id,
        vec![
            (u, "nodes", "new-node", "administrator", ent(&actors.admin)),
            (u, "nodes", "new-node", "runtime_reader", ent(rt)),
            (u, "nodes", "new-node", "attestor", ent(rt)),
            (u, "nodes", "new-node", "tenant_creator", ent(rt)),
            (ag, "questions", "new-question", "recipient", ent(u)),
        ],
    )
    .await?;
    if stage == MigrationStage::Stage1NodeChildren {
        return Ok((acp, policy_id));
    }

    seed_docs(
        &acp,
        &policy_id,
        &[
            (rt, "tenants", "new-tenant"),
            (u, "tenant_registrations", "new-treg"),
            (u, "shared_inference_backends", "new-backend-meta"),
            (u, "secret_configuration", "new-backend"),
            (u, "command_task_runs", "new-cmd-run"),
            (rt, "owed_deliveries", "new-owed"),
            (rt, "source_receipts", "new-receipt"),
            (ag, "question_answers", "new-answer"),
            (u, "source_workspaces", "new-ws"),
            (u, "agents", "new-agent"),
        ],
    )
    .await?;
    seed_rels(
        &acp,
        &policy_id,
        vec![
            (
                rt,
                "tenants",
                "new-tenant",
                "parent",
                es("nodes", "new-node", ""),
            ),
            (
                rt,
                "tenants",
                "new-tenant",
                "tenant_owner",
                ent(&actors.tenant_owner),
            ),
            (
                ag,
                "question_answers",
                "new-answer",
                "parent",
                es("questions", "new-question", ""),
            ),
            (ag, "question_answers", "new-answer", "recipient", ent(u)),
            (
                u,
                "source_workspaces",
                "new-ws",
                "parent",
                es("nodes", "new-node", ""),
            ),
            (
                u,
                "agents",
                "new-agent",
                "parent",
                es("nodes", "new-node", ""),
            ),
            (u, "agents", "new-agent", "executor", ent(ag)),
            (
                u,
                "agents",
                "new-agent",
                "administrator",
                es("nodes", "new-node", "owner"),
            ),
            (
                u,
                "agents",
                "new-agent",
                "administrator",
                es("nodes", "new-node", "administrator"),
            ),
            (u, "agents", "new-agent", "host", ent(rt)),
        ],
    )
    .await?;
    if stage == MigrationStage::Stage2ScopedChildren {
        return Ok((acp, policy_id));
    }

    seed_docs(
        &acp,
        &policy_id,
        &[
            (
                &actors.tenant_owner,
                "tenant_secret_configuration",
                "new-pack-secret",
            ),
            (u, "source_files", "new-src-file"),
            (u, "sessions", "new-user-sess"),
            (ag, "sessions", "new-agent-sess"),
            (u, "goal_policies", "new-goal-pol"),
            (ag, "agent_children", "new-cb"),
            (ag, "agent_memory", "new-mem"),
            (ag, "agent_memory_facts", "new-fact"),
        ],
    )
    .await?;
    seed_rels(
        &acp,
        &policy_id,
        vec![
            (
                u,
                "sessions",
                "new-user-sess",
                "parent",
                es("agents", "new-agent", ""),
            ),
            (u, "sessions", "new-user-sess", "working_agent", ent(ag)),
            (u, "sessions", "new-user-sess", "replier", ent(rp)),
            (
                u,
                "sessions",
                "new-user-sess",
                "reader_manager",
                es("agents", "new-agent", "administrator"),
            ),
            (
                ag,
                "sessions",
                "new-agent-sess",
                "parent",
                es("agents", "new-agent", ""),
            ),
            (ag, "sessions", "new-agent-sess", "working_agent", ent(ag)),
            (
                ag,
                "sessions",
                "new-agent-sess",
                "reader_manager",
                es("agents", "new-agent", "administrator"),
            ),
        ],
    )
    .await?;
    if stage == MigrationStage::Stage3SessionChildren {
        return Ok((acp, policy_id));
    }

    seed_docs(
        &acp,
        &policy_id,
        &[
            (u, "session_access_grants", "new-grant"),
            (rp, "delivered_requests", "new-req"),
            (ag, "session_interrupts", "new-int"),
            (u, "goal_controls", "new-ctrl"),
            (ag, "children", "new-msg"),
        ],
    )
    .await?;
    seed_rels(
        &acp,
        &policy_id,
        vec![
            (
                u,
                "session_access_grants",
                "new-grant",
                "session",
                es("sessions", "new-user-sess", ""),
            ),
            (
                rp,
                "delivered_requests",
                "new-req",
                "parent",
                es("agents", "new-agent", ""),
            ),
            (
                rp,
                "delivered_requests",
                "new-req",
                "session",
                es("sessions", "new-user-sess", ""),
            ),
            (
                rp,
                "delivered_requests",
                "new-req",
                "working_agent",
                ent(ag),
            ),
            (
                ag,
                "session_interrupts",
                "new-int",
                "parent",
                es("sessions", "new-user-sess", ""),
            ),
            (
                u,
                "goal_controls",
                "new-ctrl",
                "parent",
                es("sessions", "new-user-sess", ""),
            ),
            (u, "goal_controls", "new-ctrl", "working_agent", ent(ag)),
            (
                ag,
                "children",
                "new-msg",
                "parent",
                es("sessions", "new-user-sess", ""),
            ),
            (ag, "children", "new-msg", "working_agent", ent(ag)),
        ],
    )
    .await?;
    Ok((acp, policy_id))
}

#[nuclei::test]
async fn store_migration_rc9_create_gates_match_lean_model_against_real_zanzibar_acp() -> TestResult
{
    let cases: families::store_migration_rc9_create_gates_family::Cases<
        CreateGateVerdict,
        MigrationStage,
        ParentField,
    > = families::store_migration_rc9_create_gates_family::cases();
    let actors = Rc9Actors::new();
    let mut doc_map: RapidHashMap<(String, String), String> = RapidHashMap::new();
    for (res, old_id, new_id) in [
        ("nodes", "old-node", "new-node"),
        ("questions", "old-question", "new-question"),
        ("tenants", "old-tenant", "new-tenant"),
        ("agents", "old-agent", "new-agent"),
        ("source_workspaces", "old-ws", "new-ws"),
        ("sessions", "old-user-sess", "new-user-sess"),
        ("sessions", "old-agent-sess", "new-agent-sess"),
        ("delivered_requests", "old-req", "new-req"),
        ("goal_controls", "old-ctrl", "new-ctrl"),
    ] {
        doc_map.insert((res.to_owned(), old_id.to_owned()), new_id.to_owned());
    }

    for case in cases {
        let (acp, policy_id) = build_rc9_zanzibar_stage(case.input.stage, &actors).await?;
        let actor = actors.resolve(&case.input.actor);
        let parent_link = match (case.input.parent_field, case.input.old_parent_id.as_deref()) {
            (Some(field), Some(old_id)) => Some((field, old_id)),
            _ => None,
        };
        let actual = check_migrated_create(
            &acp,
            &policy_id,
            &doc_map,
            actor,
            &case.input.resource,
            parent_link,
        )
        .await?;
        case.check(actual);
    }
    Ok(())
}
