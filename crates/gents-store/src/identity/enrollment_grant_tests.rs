use super::*;

fn names(tuples: &[EnrollmentGrantTuple]) -> Vec<String> {
    tuples
        .iter()
        .map(|tuple| tuple.name().into_owned())
        .collect()
}

fn operator() -> Vec<EnrollmentGrantTuple> {
    EnrollmentGrantTuple::of_level(&EnrollmentLevel::Operator)
}

fn level_tuples(level: &str, agents: &[String]) -> Vec<EnrollmentGrantTuple> {
    EnrollmentGrantTuple::of_level(&EnrollmentLevel::named(Some(level), agents.to_vec()).unwrap())
}

use gents_lean_vocab::families::enrollment_grant_traces_cases as family;

/// Replays every Lean trace against a real embedded DefraDB home, calling the
/// production owners (`grant_with`, `record_or_load_receipt`, `abandon_grant`,
/// `EnrollmentGrantWithdrawal`, `settlement::settle_owed_only`,
/// `settlement::restore_member`, `grant_node_permission`, and
/// `add_actor_relationship`) and observing real DAC relations, NAC
/// permissions, and stored `NetworkEnrollmentGrant` receipts.
#[cfg(feature = "embedded-node")]
#[nuclei::test]
async fn grant_and_revocation_planners_replay_lean_traces() -> anyhow::Result<()> {
    use rapidhash::RapidHashMap;
    use withdrawal_tests::{held_client, home, Provider};

    let cases = family::cases();
    let home = home(Provider::Local).await?;
    let owner = home.owner().await?;
    let runtime = home.runtime()?;
    let (agent_a_doc, _agent_a_did) = home.create_agent("agent-a", true).await?;
    let (agent_b_doc, _agent_b_did) = home.create_agent("agent-b", true).await?;

    let to_real_tuple = |tuple: &EnrollmentGrantTuple| -> EnrollmentGrantTuple {
        match tuple {
            EnrollmentGrantTuple::AgentInvoker(name) if name == "agent-a" => {
                EnrollmentGrantTuple::AgentInvoker(agent_a_doc.clone())
            }
            EnrollmentGrantTuple::AgentInvoker(name) if name == "agent-b" => {
                EnrollmentGrantTuple::AgentInvoker(agent_b_doc.clone())
            }
            other => other.clone(),
        }
    };
    let to_logical_tuple = |tuple: &EnrollmentGrantTuple| -> EnrollmentGrantTuple {
        match tuple {
            EnrollmentGrantTuple::AgentInvoker(doc) if doc == &agent_a_doc => {
                EnrollmentGrantTuple::AgentInvoker("agent-a".to_owned())
            }
            EnrollmentGrantTuple::AgentInvoker(doc) if doc == &agent_b_doc => {
                EnrollmentGrantTuple::AgentInvoker("agent-b".to_owned())
            }
            other => other.clone(),
        }
    };

    let derived = operator();
    for (case_idx, case) in cases.into_iter().enumerate() {
        let input = &case.input;
        let req_prefix = format!("c{case_idx}-");
        let real_req = |logical: &str| format!("{req_prefix}{logical}");
        let logical_req = |real: &str| real.strip_prefix(&req_prefix).unwrap_or(real).to_owned();
        for name in &input.observed {
            assert_eq!(EnrollmentGrantTuple::parse(name).unwrap().name(), *name);
        }
        let mut subject_dids: RapidHashMap<String, identity::Did> = RapidHashMap::default();
        let mut did_to_subject: RapidHashMap<String, String> = RapidHashMap::default();
        for subject in &input.subjects {
            let (_, cap) = held_client()?;
            let did: identity::Did = cap.did().parse()?;
            did_to_subject.insert(did.as_str().to_owned(), subject.clone());
            subject_dids.insert(subject.clone(), did);
        }
        let mut request_member: RapidHashMap<String, identity::Did> = RapidHashMap::default();
        let mut created_order: Vec<String> = Vec::new();
        let mut steps = Vec::new();

        for (step_idx, step) in input.steps.iter().enumerate() {
            match step.action.as_str() {
                "grant" => {
                    let member = &subject_dids[&step.member];
                    let want: Vec<_> = level_tuples(&step.level, &step.agents)
                        .iter()
                        .map(&to_real_tuple)
                        .collect();
                    let tuples = NativeTuples {
                        owner: &owner,
                        runtime: &runtime,
                        nac_owner: &runtime,
                        node_doc_id: &home.node_doc,
                        member,
                    };
                    match grant_with(
                        &tuples,
                        &owner,
                        &runtime,
                        &home.node_doc,
                        &real_req(&step.request),
                        member,
                        &want,
                    )
                    .await
                    {
                        Ok(_) => {
                            request_member.insert(step.request.clone(), member.clone());
                            if !created_order.contains(&step.request) {
                                created_order.push(step.request.clone());
                            }
                        }
                        Err(
                            EnrollmentGrantError::Withdrawn { .. }
                            | EnrollmentGrantError::LevelDiffers { .. }
                            | EnrollmentGrantError::LevelExceeded
                            | EnrollmentGrantError::LevelUnsettled,
                        ) => {}
                        Err(error) => {
                            panic!(
                                "{}: step {step_idx} (grant {}): {error:?}",
                                input.name, step.request
                            );
                        }
                    }
                }
                "grant_interrupted" => {
                    let member = &subject_dids[&step.member];
                    let want: Vec<_> = level_tuples(&step.level, &step.agents)
                        .iter()
                        .map(&to_real_tuple)
                        .collect();
                    let issued_limit = usize::try_from(step.issued)?;
                    match record_or_load_receipt(
                        &owner,
                        &runtime,
                        &home.node_doc,
                        &real_req(&step.request),
                        member,
                        &want,
                    )
                    .await
                    {
                        Ok((receipt, _, _)) => {
                            request_member.insert(step.request.clone(), member.clone());
                            if !created_order.contains(&step.request) {
                                created_order.push(step.request.clone());
                            }
                            let tuples = NativeTuples {
                                owner: &owner,
                                runtime: &runtime,
                                nac_owner: &runtime,
                                node_doc_id: &home.node_doc,
                                member,
                            };
                            let currently_held = observe_subject_tuples(
                                &owner,
                                &runtime,
                                &home.node_doc,
                                member,
                                &agent_a_doc,
                                &agent_b_doc,
                            )
                            .await?;
                            let to_issue: Vec<_> = plan_reissue(&receipt)
                                .into_iter()
                                .filter(|tuple| !currently_held.contains(tuple))
                                .take(issued_limit)
                                .collect();
                            for tuple in to_issue {
                                tuples.issue(&tuple).await?;
                            }
                        }
                        Err(
                            EnrollmentGrantError::Withdrawn { .. }
                            | EnrollmentGrantError::LevelDiffers { .. }
                            | EnrollmentGrantError::LevelExceeded
                            | EnrollmentGrantError::LevelUnsettled,
                        ) => {}
                        Err(error) => {
                            return Err(anyhow::anyhow!(
                                "{}: step {step_idx} (grant_interrupted {}): {error:?}",
                                input.name,
                                step.request
                            ));
                        }
                    }
                }
                "abandon" => {
                    if let Some(member) = request_member.get(&step.request) {
                        let receipts =
                            load_enrollment_grant_receipts(&runtime, member.as_str()).await?;
                        let req = real_req(&step.request);
                        if let Some(live) = receipts
                            .iter()
                            .find(|receipt| receipt.request_id == req && !receipt.withdrawn)
                            .cloned()
                        {
                            let tuples = NativeTuples {
                                owner: &owner,
                                runtime: &runtime,
                                nac_owner: &runtime,
                                node_doc_id: &home.node_doc,
                                member,
                            };
                            abandon_grant(&tuples, &live, &receipts).await.map_err(
                                |(tuple, error)| {
                                    anyhow::anyhow!(
                                        "{}: abandon {} failed removing {}: {error:?}",
                                        input.name,
                                        step.request,
                                        tuple.name()
                                    )
                                },
                            )?;
                        }
                    }
                }
                "independent" => {
                    let member = &subject_dids[&step.member];
                    let tuple = to_real_tuple(&EnrollmentGrantTuple::parse(&step.tuple).unwrap());
                    if let Some(relation) = tuple.relation(&home.node_doc) {
                        owner
                            .add_actor_relationship(
                                relation.collection,
                                relation.doc_id,
                                relation.relation,
                                member,
                            )
                            .await
                            .unwrap_or_else(|e| {
                                panic!(
                                    "{}: step {step_idx} independent add_actor_relationship: {e:?}",
                                    input.name
                                )
                            });
                    } else if let EnrollmentGrantTuple::Permission(permission) = tuple {
                        runtime
                            .grant_node_permission(member, permission)
                            .await
                            .unwrap_or_else(|e| {
                                panic!(
                                    "{}: step {step_idx} independent grant_node_permission: {e:?}",
                                    input.name
                                )
                            });
                    }
                }
                "revoke" => {
                    if let Some(member) = request_member.get(&step.request) {
                        let receipts =
                            load_enrollment_grant_receipts(&runtime, member.as_str()).await?;
                        if let Some(withdrawal) =
                            EnrollmentGrantWithdrawal::plan(&real_req(&step.request), &receipts)
                                .unwrap()
                        {
                            withdrawal
                                .withdraw_as(&owner, &runtime, &runtime, &home.node_doc)
                                .await
                                .unwrap_or_else(|e| {
                                    panic!(
                                        "{}: step {step_idx} revoke withdraw_as: {e:?}",
                                        input.name
                                    )
                                });
                        }
                    }
                }
                "revoke_member" => {
                    let member = &subject_dids[&step.member];
                    let receipts =
                        load_enrollment_grant_receipts(&runtime, member.as_str()).await?;
                    if let Some(withdrawal) =
                        EnrollmentGrantWithdrawal::plan_membership(member.as_str(), &receipts)?
                    {
                        withdrawal
                            .withdraw_as(&owner, &runtime, &runtime, &home.node_doc)
                            .await?;
                    }
                }
                "owe_revoke" => {
                    if let Some(member) = request_member.get(&step.request) {
                        let receipts =
                            load_enrollment_grant_receipts(&runtime, member.as_str()).await?;
                        if let Some(withdrawal) =
                            EnrollmentGrantWithdrawal::plan(&real_req(&step.request), &receipts)?
                        {
                            withdrawal.revoke_node_permissions(&runtime).await?;
                            runtime
                                .transact_write("test.trace.owe_revoke", |txn| {
                                    let withdrawal = &withdrawal;
                                    Box::pin(
                                        async move { withdrawal.retire_owing_in_txn(txn).await },
                                    )
                                })
                                .await?;
                        }
                    }
                }
                "owe_revoke_member" | "expire" => {
                    let member = &subject_dids[&step.member];
                    let receipts =
                        load_enrollment_grant_receipts(&runtime, member.as_str()).await?;
                    if let Some(withdrawal) =
                        EnrollmentGrantWithdrawal::plan_membership(member.as_str(), &receipts)?
                    {
                        withdrawal.revoke_node_permissions(&runtime).await?;
                        runtime
                            .transact_write("test.trace.owe_revoke_member", |txn| {
                                let withdrawal = &withdrawal;
                                Box::pin(async move { withdrawal.retire_owing_in_txn(txn).await })
                            })
                            .await?;
                    }
                }
                "settle" => {
                    let member = &subject_dids[&step.member];
                    settlement::settle_owed_only(&owner, &runtime, &home.node_doc, member.as_str())
                        .await?;
                }
                "settle_by_node" => {
                    let member = &subject_dids[&step.member];
                    settlement::settle_owed_only(
                        &runtime,
                        &runtime,
                        &home.node_doc,
                        member.as_str(),
                    )
                    .await?;
                }
                "grant_other" => {
                    let member = &subject_dids[&step.member];
                    let tuple = to_real_tuple(&EnrollmentGrantTuple::parse(&step.tuple).unwrap());
                    if let Some(relation) = tuple.relation(&home.node_doc) {
                        owner
                            .add_actor_relationship(
                                relation.collection,
                                relation.doc_id,
                                relation.relation,
                                member,
                            )
                            .await?;
                    } else if let EnrollmentGrantTuple::Permission(permission) = tuple {
                        match runtime.grant_node_permission(member, permission).await {
                            Ok(())
                            | Err(ConfigClientError::AdministrationRemovalPending { .. }) => {}
                            Err(error) => return Err(error.into()),
                        }
                    }
                }
                "overtaking_removal" => {
                    let member = &subject_dids[&step.member];
                    let tuple = to_real_tuple(&EnrollmentGrantTuple::parse(&step.tuple).unwrap());
                    if let Some(relation) = tuple.relation(&home.node_doc) {
                        owner
                            .delete_actor_relationship(
                                relation.collection,
                                relation.doc_id,
                                relation.relation,
                                member,
                            )
                            .await?;
                    }
                }
                "restore" => {
                    let member = &subject_dids[&step.member];
                    settlement::restore_member(&owner, &runtime, &home.node_doc, member.as_str())
                        .await?;
                }
                other => panic!("{}: unknown action {other}", input.name),
            }

            let mut holdings = Vec::new();
            let mut all_receipts = Vec::new();
            for subject in &input.subjects {
                let member = &subject_dids[subject];
                let held_real = observe_subject_tuples(
                    &owner,
                    &runtime,
                    &home.node_doc,
                    member,
                    &agent_a_doc,
                    &agent_b_doc,
                )
                .await?;
                let held_logical: Vec<_> = held_real.iter().map(&to_logical_tuple).collect();
                holdings.push(family::Holding {
                    subject: subject.clone(),
                    tuples: input
                        .observed
                        .iter()
                        .filter(|name| {
                            let tuple = EnrollmentGrantTuple::parse(name).unwrap();
                            held_logical.contains(&tuple)
                        })
                        .cloned()
                        .collect(),
                });
                let member_receipts =
                    load_enrollment_grant_receipts(&runtime, member.as_str()).await?;
                all_receipts.extend(member_receipts);
            }
            all_receipts.sort_by_key(|receipt| {
                let logical = logical_req(&receipt.request_id);
                created_order
                    .iter()
                    .position(|id| id == &logical)
                    .unwrap_or(usize::MAX)
            });
            let receipts = all_receipts
                .into_iter()
                .map(|receipt| {
                    let logical_requested: Vec<_> =
                        receipt.requested.iter().map(&to_logical_tuple).collect();
                    let logical_tuples: Vec<_> =
                        receipt.tuples.iter().map(&to_logical_tuple).collect();
                    family::ReceiptObservation {
                        request: logical_req(&receipt.request_id),
                        member: did_to_subject[&receipt.member_did].clone(),
                        requested: names(&logical_requested),
                        tuples: names(&logical_tuples),
                        withdrawn: receipt.withdrawn,
                        owed: receipt.owed,
                        restore: receipt.restore,
                    }
                })
                .collect();
            steps.push(family::StepObservation { holdings, receipts });
        }

        let actual = family::TraceOutput {
            derived: names(&derived),
            steps,
        };
        case.check(actual);
    }

    home.shutdown().await?;
    Ok(())
}

#[cfg(feature = "embedded-node")]
async fn observe_subject_tuples(
    owner: &ConfigAccess,
    runtime: &ConfigAccess,
    node_doc_id: &str,
    member: &identity::Did,
    agent_a_doc: &str,
    agent_b_doc: &str,
) -> anyhow::Result<Vec<EnrollmentGrantTuple>> {
    let mut held = Vec::new();
    if owner
        .observe_actor_relationship("Node", node_doc_id, NODE_ADMINISTRATOR_RELATION, member)
        .await?
    {
        held.push(EnrollmentGrantTuple::NodeAdministrator);
    }
    for agent_doc in [agent_a_doc, agent_b_doc] {
        if owner
            .observe_actor_relationship("Agent", agent_doc, AGENT_INVOKER_RELATION, member)
            .await?
        {
            held.push(EnrollmentGrantTuple::AgentInvoker(agent_doc.to_owned()));
        }
    }
    for provenance in runtime.explain_node_subject(member).await? {
        if matches!(provenance.via, acp::nac::PermissionVia::Direct) {
            held.push(EnrollmentGrantTuple::Permission(provenance.permission));
        }
    }
    Ok(held)
}

#[test]
fn withdrawal_plan_retires_only_the_live_receipt_for_its_request() {
    let receipt = |request: &str, withdrawn: bool| EnrollmentGrantReceipt {
        doc_id: format!("doc-{request}"),
        request_id: request.to_owned(),
        member_did: "did:key:z6MkktTX7oEjtsXwBJXEBPnrDCj6J917M1ERALJQriozAes4".to_owned(),
        requested: operator(),
        tuples: operator(),
        withdrawn,
        owed: false,
        restore: false,
    };
    assert!(EnrollmentGrantWithdrawal::plan("a", &[receipt("a", true)])
        .unwrap()
        .is_none());
    let planned = EnrollmentGrantWithdrawal::plan("a", &[receipt("a", false), receipt("b", false)])
        .unwrap()
        .unwrap();
    assert_eq!(planned.receipt_doc_ids, ["doc-a"]);
    assert!(
        planned.tuples.is_empty(),
        "b still accounts for every tuple"
    );
}

/// A receipt an earlier build wrote, naming a permission this build no longer
/// derives, is withdrawn in full by either revocation and reissues only what is
/// still derived (Lean `retiredCases`).
#[test]
fn receipts_naming_retired_permissions_replay_lean() {
    use gents_lean_vocab::families::enrollment_grant_traces_retired_cases as retired;
    retired::replay(|input| {
        let receipt = EnrollmentGrantReceipt {
            doc_id: "receipt".to_owned(),
            request_id: "request".to_owned(),
            member_did: "member".to_owned(),
            requested: operator(),
            tuples: input
                .recorded
                .iter()
                .map(|name| EnrollmentGrantTuple::parse(name).unwrap())
                .collect(),
            withdrawn: false,
            owed: false,
            restore: false,
        };
        let receipts = [receipt.clone()];
        let owned = |tuples: Vec<EnrollmentGrantTuple>| names(&tuples);
        match input.action.as_str() {
            "reissue" => retired::RetiredOutput {
                withdrawn: Vec::new(),
                reissued: owned(plan_reissue(&receipt)),
            },
            "revoke" => retired::RetiredOutput {
                withdrawn: owned(plan_withdrawal(&receipt, &receipts)),
                reissued: Vec::new(),
            },
            _ => retired::RetiredOutput {
                withdrawn: owned(plan_membership_withdrawal("member", &receipts)),
                reissued: Vec::new(),
            },
        }
    });
}

#[test]
fn a_receipt_naming_a_retired_permission_decodes_and_an_unknown_name_is_refused() {
    let row = |tuples: Value| {
        json!({
            "_docID": "doc", "request_id": "request", "member_did": "member",
            "requested": names(&operator()), "tuples": tuples, "withdrawn_at": null, "withdrawal_owed_at": null,
            "restoration_owed_at": null,
        })
    };
    let decoded = decode_receipt(&row(json!(["node-administrator", "get-nac-status"]))).unwrap();
    assert_eq!(
        decoded.tuples,
        [
            EnrollmentGrantTuple::NodeAdministrator,
            EnrollmentGrantTuple::Permission(NodePermission::NacStatus),
        ]
    );
    assert!(matches!(
        decode_receipt(&row(json!(["not-a-permission"]))),
        Err(EnrollmentGrantError::MalformedReceipt(_))
    ));
}

#[test]
fn level_steps_match_lean() {
    use gents_lean_vocab::families::enrollment_grant_traces_level_cases as levels;
    levels::replay(|input| {
        let receipts: Vec<_> = input
            .receipts
            .iter()
            .map(|receipt| EnrollmentGrantReceipt {
                doc_id: receipt.request.clone(),
                request_id: receipt.request.clone(),
                member_did: receipt.member.clone(),
                requested: receipt
                    .requested
                    .iter()
                    .map(|name| EnrollmentGrantTuple::parse(name).unwrap())
                    .collect(),
                tuples: receipt
                    .tuples
                    .iter()
                    .map(|name| EnrollmentGrantTuple::parse(name).unwrap())
                    .collect(),
                withdrawn: receipt.withdrawn,
                owed: receipt.owed,
                restore: receipt.restore,
            })
            .collect();
        level_step(
            &receipts,
            &input.request,
            "member",
            &level_tuples(&input.level, &input.agents),
        )
    });
}

#[test]
fn a_receipt_names_the_level_lean_names() {
    use gents_lean_vocab::families::enrollment_grant_traces_named_cases as named;
    named::replay(|input| {
        let receipt = EnrollmentGrantReceipt {
            doc_id: input.name.clone(),
            request_id: input.name.clone(),
            member_did: "member".to_owned(),
            requested: input
                .requested
                .iter()
                .map(|name| EnrollmentGrantTuple::parse(name).unwrap())
                .collect(),
            tuples: Vec::new(),
            withdrawn: false,
            owed: false,
            restore: false,
        };
        let level = receipt.level();
        named::NamedLevel {
            level: level.name().to_owned(),
            agents: match level {
                EnrollmentLevel::Participant { agents } => agents,
                EnrollmentLevel::Peer | EnrollmentLevel::Operator => Vec::new(),
            },
        }
    });
}

#[test]
fn retries_require_the_independent_access_they_relied_on() {
    gents_lean_vocab::families::enrollment_grant_traces_retry_cases::replay(|i| {
        let tuples = |names: &[String]| {
            names
                .iter()
                .map(|name| EnrollmentGrantTuple::parse(name).unwrap())
                .collect::<Vec<_>>()
        };
        retry_admitted(
            &tuples(&i.requested),
            &tuples(&i.recorded),
            &tuples(&i.held),
        )
    });
}

#[test]
fn shareable_agents_match_lean() {
    use gents_lean_vocab::families::enrollment_grant_traces_share_cases as shares;
    shares::replay(|input| {
        let agents: Vec<_> = input
            .agents
            .iter()
            .map(|agent| AgentReach {
                agent: agent.agent.clone(),
                administers: agent.administers,
                controls: agent.controls.clone(),
            })
            .collect();
        shareable_agents(&agents)
    });
}

#[test]
fn reach_change_admitted_matches_lean() {
    use gents_lean_vocab::families::enrollment_grant_traces_reach_change_cases as reach;
    reach::replay(|input| {
        let receipts: Vec<_> = input
            .receipts
            .iter()
            .map(|receipt| EnrollmentGrantReceipt {
                doc_id: receipt.request.clone(),
                request_id: receipt.request.clone(),
                member_did: receipt.member.clone(),
                requested: receipt
                    .requested
                    .iter()
                    .map(|name| EnrollmentGrantTuple::parse(name).unwrap())
                    .collect(),
                tuples: receipt
                    .tuples
                    .iter()
                    .map(|name| EnrollmentGrantTuple::parse(name).unwrap())
                    .collect(),
                withdrawn: receipt.withdrawn,
                owed: receipt.owed,
                restore: receipt.restore,
            })
            .collect();
        let agents: Vec<_> = input
            .agents
            .iter()
            .map(|agent| AgentReach {
                agent: agent.agent.clone(),
                administers: agent.administers,
                controls: agent.controls.clone(),
            })
            .collect();
        reach_change_admitted(&receipts, &agents)
    });
}

#[test]
fn settlement_steps_match_lean() {
    gents_lean_vocab::families::identity_enrollment_grant_settlement_step::replay(|i| {
        settlement_step(i.owed, i.taken_over)
    });
    gents_lean_vocab::families::identity_enrollment_grant_restoration_step::replay(|i| {
        restoration_step(i.owed, i.held, i.accounted_for)
    });
    gents_lean_vocab::families::identity_enrollment_grant_after_removal::replay(|i| {
        after_removal(i.taken_over)
    });
}

#[test]
fn the_permission_rule_and_lapse_match_lean() {
    gents_lean_vocab::families::identity_enrollment_grant_permission_grant_admitted::replay(|i| {
        permission_grant_admitted(i.owed)
    });
    gents_lean_vocab::families::enrollment_grant_traces_lapse_cases::replay(|i| {
        membership_lapsed(i.provider, i.wall, &i.leases)
    });
}

#[test]
fn approval_step_matches_lean() {
    gents_lean_vocab::families::identity_enrollment_grant_after_grant::replay(|i| {
        crate::identity::ApprovalStep::after_grant(i.grant_committed)
    });
    gents_lean_vocab::families::identity_enrollment_grant_after_standing::replay(|i| {
        crate::identity::DecisionStep::after_standing(i.standing_admitted)
    });
}

/// An ACP-hidden Agent document (created by the owner without linking `parent`
/// so the runtime cannot query it through GraphQL) is still registered in DAC:
/// `document_deleted` must fail closed (`false`) so settlement never closes
/// removal debt for an inaccessible Agent.
#[cfg(feature = "embedded-node")]
#[nuclei::test]
async fn document_deleted_fails_closed_for_acp_hidden_agent() -> anyhow::Result<()> {
    let home = withdrawal_tests::home(withdrawal_tests::Provider::Local).await?;
    let runtime = home.runtime()?;
    let (hidden_agent_doc, _) = home.create_agent("hidden", false).await?;
    assert!(
        !document_deleted(
            &runtime,
            &EnrollmentGrantTuple::AgentInvoker(hidden_agent_doc)
        )
        .await?,
        "an ACP-hidden Agent is still DAC-registered and must not be treated as deleted"
    );
    home.shutdown().await?;
    Ok(())
}

/// An Agent holding NAC PolicyDelegate permissions (`NacRelationAdd`)
/// administers the Node and is excluded from participant shareability.
#[cfg(feature = "embedded-node")]
#[nuclei::test]
async fn policy_delegate_agent_is_not_shareable() -> anyhow::Result<()> {
    use crate::identity::NodeIdentity as _;

    let home = withdrawal_tests::home(withdrawal_tests::Provider::Local).await?;
    let owner = home.owner().await?;
    let runtime = home.runtime()?;
    let (_worker_doc, _worker_did) = home.create_agent("worker", true).await?;
    let (delegate_doc, delegate_did) = home.create_agent("delegate", true).await?;
    runtime
        .grant_node_permission(&delegate_did, NodePermission::NacRelationAdd)
        .await?;

    let resolved = resolve_level(
        &owner,
        home.runtime.did(),
        &home.node_doc,
        &EnrollmentLevel::Participant { agents: Vec::new() },
    )
    .await?;
    assert!(
        !resolved.contains(&EnrollmentGrantTuple::AgentInvoker(delegate_doc.clone())),
        "PolicyDelegate Agent must be excluded from default shareable set: {resolved:?}"
    );
    let named = resolve_level(
        &owner,
        home.runtime.did(),
        &home.node_doc,
        &EnrollmentLevel::Participant {
            agents: vec![delegate_doc],
        },
    )
    .await;
    assert!(
        matches!(named, Err(EnrollmentLevelError::AgentAdministers(_))),
        "naming a PolicyDelegate Agent explicitly must fail with AgentAdministers: {named:?}"
    );
    home.shutdown().await?;
    Ok(())
}

/// An Agent holding NAC `DacBypass` (or any `ADMIN_CLASS` permission)
/// administers the Node and is excluded from participant shareability.
#[cfg(feature = "embedded-node")]
#[nuclei::test]
async fn dac_bypass_agent_is_not_shareable() -> anyhow::Result<()> {
    use crate::identity::NodeIdentity as _;
    use crate::node_scope::ContextCalls as _;

    let home = withdrawal_tests::home(withdrawal_tests::Provider::Local).await?;
    let owner = home.owner().await?;
    let (_worker_doc, _worker_did) = home.create_agent("worker", true).await?;
    let (bypass_doc, bypass_did) = home.create_agent("bypass", true).await?;
    let as_owner =
        defra_core::RequestContext::default().with_identity(Some(home.owner.did().into()));
    home.node
        .add_nac_actor_relationship_as(
            &as_owner,
            NodePermission::DacBypass.as_str(),
            bypass_did.as_str(),
        )
        .await?;

    let resolved = resolve_level(
        &owner,
        home.runtime.did(),
        &home.node_doc,
        &EnrollmentLevel::Participant { agents: Vec::new() },
    )
    .await?;
    assert!(
        !resolved.contains(&EnrollmentGrantTuple::AgentInvoker(bypass_doc.clone())),
        "DacBypass Agent must be excluded from default shareable set: {resolved:?}"
    );
    let named = resolve_level(
        &owner,
        home.runtime.did(),
        &home.node_doc,
        &EnrollmentLevel::Participant {
            agents: vec![bypass_doc],
        },
    )
    .await;
    assert!(
        matches!(named, Err(EnrollmentLevelError::AgentAdministers(_))),
        "naming a DacBypass Agent explicitly must fail with AgentAdministers: {named:?}"
    );
    home.shutdown().await?;
    Ok(())
}

/// When an Agent named by an owed removal is deleted before settlement,
/// `observe_as` distinguishes authoritative DAC unregistration from an
/// ACP-hidden Agent, closes the owed receipt, and restores surviving
/// participant permissions.
#[cfg(feature = "embedded-node")]
#[nuclei::test]
async fn deleting_an_owed_agent_lets_settlement_close_debt_and_restore_surviving_permissions(
) -> anyhow::Result<()> {
    let home = withdrawal_tests::home(withdrawal_tests::Provider::Local).await?;
    let owner = home.owner().await?;
    let runtime = home.runtime()?;
    let (agent_a_doc, _) = home.create_agent("agent-a", true).await?;
    let (agent_b_doc, _) = home.create_agent("agent-b", true).await?;
    let (_, member_cap) = withdrawal_tests::held_client()?;
    let member: identity::Did = member_cap.did().parse()?;

    let narrow = EnrollmentGrantTuple::of_level(&EnrollmentLevel::Participant {
        agents: vec![agent_a_doc.clone()],
    });
    let wide = EnrollmentGrantTuple::of_level(&EnrollmentLevel::Participant {
        agents: vec![agent_a_doc.clone(), agent_b_doc.clone()],
    });
    grant_enrollment_authority(
        &owner,
        &runtime,
        &runtime,
        &home.node_doc,
        "narrow",
        &member,
        &narrow,
    )
    .await?;
    grant_enrollment_authority(
        &owner,
        &runtime,
        &runtime,
        &home.node_doc,
        "wide",
        &member,
        &wide,
    )
    .await?;

    // Owe removal of `wide` (suspends permissions, leaves `agent_b` owed).
    let receipts = load_enrollment_grant_receipts(&runtime, member.as_str()).await?;
    let withdrawal =
        EnrollmentGrantWithdrawal::plan("wide", &receipts)?.expect("live wide receipt");
    withdrawal.revoke_node_permissions(&runtime).await?;
    runtime
        .transact_write("test.delete_owed_agent.owe", |txn| {
            let withdrawal = &withdrawal;
            Box::pin(async move { withdrawal.retire_owing_in_txn(txn).await })
        })
        .await?;

    // Delete `agent_b` before settlement runs.
    let owner_graphql = ConfigAccess::Graphql(home.owner_endpoint.clone());
    let agent_b_clone = agent_b_doc.clone();
    owner_graphql
        .transact_write("test.delete_owed_agent.delete", |txn| {
            let doc = &agent_b_clone;
            Box::pin(async move { txn.delete_configuration_document("Agent", doc).await })
        })
        .await?;

    // Settlement must observe `Deleted`, close `wide`'s owed debt, and restore `narrow`'s permissions.
    settle_owed_withdrawals(&owner, &runtime, &home.node_doc).await?;
    let after = load_enrollment_grant_receipts(&runtime, member.as_str()).await?;
    assert!(
        !withdrawal_owed(member.as_str(), &after),
        "deleted Agent's owed removal must close on settlement: {after:?}"
    );
    let direct: Vec<_> = runtime
        .explain_node_subject(&member)
        .await?
        .into_iter()
        .filter(|p| matches!(p.via, acp::nac::PermissionVia::Direct))
        .map(|p| p.permission)
        .collect();
    for expected in surviving_permissions(member.as_str(), &after) {
        assert!(
            direct.contains(&expected),
            "surviving permission {expected:?} must be restored after deleted-Agent settlement: {direct:?}"
        );
    }
    home.shutdown().await?;
    Ok(())
}

/// If the process crashes or fails after closing an owed removal debt and
/// before re-issuing suspended surviving permissions, the durable
/// `restoration_owed_at` marker on the surviving live receipt ensures the next
/// settlement pass deterministically restores the permissions and clears it.
#[cfg(feature = "embedded-node")]
#[nuclei::test]
async fn surviving_permission_restoration_retries_after_failure_or_crash() -> anyhow::Result<()> {
    let home = withdrawal_tests::home(withdrawal_tests::Provider::Local).await?;
    let owner = home.owner().await?;
    let runtime = home.runtime()?;
    let (agent_a_doc, _) = home.create_agent("agent-a", true).await?;
    let (_, member_cap) = withdrawal_tests::held_client()?;
    let member: identity::Did = member_cap.did().parse()?;

    let narrow = EnrollmentGrantTuple::of_level(&EnrollmentLevel::Participant {
        agents: vec![agent_a_doc.clone()],
    });
    let wide = EnrollmentGrantTuple::of_level(&EnrollmentLevel::Operator);
    grant_enrollment_authority(
        &owner,
        &runtime,
        &runtime,
        &home.node_doc,
        "narrow",
        &member,
        &narrow,
    )
    .await?;
    grant_enrollment_authority(
        &owner,
        &runtime,
        &runtime,
        &home.node_doc,
        "op",
        &member,
        &wide,
    )
    .await?;

    // Deny `op`: suspends all direct node permissions and marks `op` owed.
    let receipts = load_enrollment_grant_receipts(&runtime, member.as_str()).await?;
    let withdrawal = EnrollmentGrantWithdrawal::plan("op", &receipts)?.expect("live op receipt");
    withdrawal.revoke_node_permissions(&runtime).await?;
    runtime
        .transact_write("test.crash_restore.owe", |txn| {
            let withdrawal = &withdrawal;
            Box::pin(async move { withdrawal.retire_owing_in_txn(txn).await })
        })
        .await?;

    // Simulate removing Node#administrator and atomically closing `op`'s owed
    // debt + marking `narrow` for restoration, then crashing before permissions
    // are re-issued.
    owner
        .delete_actor_relationship("Node", &home.node_doc, NODE_ADMINISTRATOR_RELATION, &member)
        .await?;
    let before = load_enrollment_grant_receipts(&runtime, member.as_str()).await?;
    let owed_ids: Vec<String> = before
        .iter()
        .filter(|r| r.owed)
        .map(|r| r.doc_id.clone())
        .collect();
    let surviving_ids: Vec<String> = before
        .iter()
        .filter(|r| !r.withdrawn)
        .map(|r| r.doc_id.clone())
        .collect();
    settlement::close_and_mark_surviving_restoration(&runtime, &owed_ids, &surviving_ids).await?;

    // Verify permissions are still suspended and the durable marker is set.
    let mid = load_enrollment_grant_receipts(&runtime, member.as_str()).await?;
    assert!(!withdrawal_owed(member.as_str(), &mid));
    assert!(mid.iter().any(|r| !r.withdrawn && r.restore));
    let direct_before: Vec<_> = runtime
        .explain_node_subject(&member)
        .await?
        .into_iter()
        .filter(|p| matches!(p.via, acp::nac::PermissionVia::Direct))
        .collect();
    assert!(direct_before.is_empty());

    // A subsequent settlement pass picks up the durable marker, restores every
    // surviving permission, and clears `restore`.
    settle_owed_withdrawals(&owner, &runtime, &home.node_doc).await?;
    let after = load_enrollment_grant_receipts(&runtime, member.as_str()).await?;
    assert!(
        after.iter().all(|r| !r.restore && !r.owed),
        "restoration marker must clear once permissions are restored: {after:?}"
    );
    let direct_after: Vec<_> = runtime
        .explain_node_subject(&member)
        .await?
        .into_iter()
        .filter(|p| matches!(p.via, acp::nac::PermissionVia::Direct))
        .map(|p| p.permission)
        .collect();
    for expected in surviving_permissions(member.as_str(), &after) {
        assert!(
            direct_after.contains(&expected),
            "surviving permission {expected:?} must be restored on settlement retry: {direct_after:?}"
        );
    }
    home.shutdown().await?;
    Ok(())
}

/// Retrying a participant approval with no named Agents (`agents: []`) resolves
/// from the existing live receipt's `requested` Agents rather than a newly
/// shifted shareable set.
#[cfg(feature = "embedded-node")]
#[nuclei::test]
async fn retry_with_empty_named_agents_preserves_existing_requested() -> anyhow::Result<()> {
    use crate::identity::NodeIdentity as _;
    use gents_protocol::enrollment::{
        derive_enrollment_id, encode_offer, EnrollmentOfferRecord, EnrollmentRequestRecord,
        ENROLLMENT_PROTOCOL_VERSION,
    };

    let home = withdrawal_tests::home(withdrawal_tests::Provider::Local).await?;
    let owner = home.owner().await?;
    let runtime = home.runtime()?;
    let (agent_a_doc, _) = home.create_agent("agent-a", true).await?;
    let (member_key, member_cap) = withdrawal_tests::held_client()?;
    let member_identity = crate::identity::KeyIdentity::from_raw_identity(member_key, None)?;
    let now = chrono::Utc::now();
    let issued_at =
        (now - chrono::Duration::seconds(10)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let expires_at =
        (now + chrono::Duration::seconds(3600)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut offer = EnrollmentOfferRecord {
        version: ENROLLMENT_PROTOCOL_VERSION,
        offer_id: "offer-retry-empty".into(),
        challenge: "challenge-retry-empty".into(),
        network_id: "net-retry-empty".into(),
        admin_did: home.runtime.did().to_owned(),
        server_peer: "peer-server".into(),
        server_ticket: "ticket-server".into(),
        owner_node_did: home.runtime.did().to_owned(),
        profile: "client".into(),
        schema_fingerprint: "schema-fp".into(),
        live_schema_digest: format!("sha256:{}", "0".repeat(64)),
        issued_at: issued_at.clone(),
        expires_at: expires_at.clone(),
        admin_sig: Vec::new(),
    };
    offer.admin_sig = home.runtime.sign(&offer.signing_payload()).await?;
    let offer_token = encode_offer(&offer)?;
    let client_nonce = "nonce-retry-empty";
    let request_id = format!(
        "enroll-{}",
        derive_enrollment_id(
            "gents-enrollment-request-id-v1",
            &[
                &offer.offer_id,
                member_cap.did(),
                "peer-candidate",
                client_nonce,
            ],
        )
    );
    let mut request = EnrollmentRequestRecord {
        protocol_version: ENROLLMENT_PROTOCOL_VERSION,
        request_id,
        request_digest: String::new(),
        offer_id: offer.offer_id.clone(),
        offer_token,
        challenge: offer.challenge.clone(),
        network_id: offer.network_id.clone(),
        admin_did: offer.admin_did.clone(),
        server_peer: offer.server_peer.clone(),
        owner_node_did: home.runtime.did().to_owned(),
        candidate_did: member_cap.did().to_owned(),
        candidate_peer: "peer-candidate".into(),
        candidate_ticket: "ticket-candidate".into(),
        candidate_name: None,
        candidate_listen: None,
        profile: "client".into(),
        client_nonce: client_nonce.into(),
        candidate_sealing_key: None,
        candidate_sealing_kem_key: None,
        issued_at,
        expires_at,
        candidate_sig: Vec::new(),
    };
    request.request_digest = request.computed_digest();
    request.candidate_sig = member_identity.sign(&request.signing_payload()).await?;

    let approval = crate::identity::EnrollmentApproval {
        approver: &owner,
        runtime: &runtime,
        nac_owner: &runtime,
        node: home.runtime.as_ref(),
        request: &request,
        level: &EnrollmentLevel::Participant { agents: Vec::new() },
        lease_seconds: Some(3600),
        expected: None,
    };
    let first = crate::identity::grant_as_approver(&approval).await?;
    assert!(first
        .recorded
        .contains(&EnrollmentGrantTuple::AgentInvoker(agent_a_doc.clone())));

    // A second shareable Agent appears before the retry.
    let (agent_b_doc, _) = home.create_agent("agent-b", true).await?;
    let retry = crate::identity::grant_as_approver(&approval).await?;
    assert!(retry.reissued);
    assert!(retry
        .recorded
        .contains(&EnrollmentGrantTuple::AgentInvoker(agent_a_doc)));
    assert!(!retry
        .recorded
        .contains(&EnrollmentGrantTuple::AgentInvoker(agent_b_doc)));
    home.shutdown().await?;
    Ok(())
}

/// A grant failing at each of its tuples removes everything it alone
/// accounts for, keeps another enrollment's tuples, and a retry then holds
/// every derived tuple (Lean `abandon`, `retried_approval_after_abandon_is_a_clean_approval`).
#[nuclei::test]
async fn a_grant_failing_at_any_tuple_leaves_none_of_its_authority() {
    use crate::test_support::doubles::InMemoryTuples;
    let member = "did:key:z6MkktTX7oEjtsXwBJXEBPnrDCj6J917M1ERALJQriozAes4";
    let derived = operator();
    let other = EnrollmentGrantReceipt {
        doc_id: "doc-other".into(),
        request_id: "other".into(),
        member_did: member.into(),
        requested: derived.clone(),
        tuples: derived[..2].to_vec(),
        withdrawn: false,
        owed: false,
        restore: false,
    };
    let this = EnrollmentGrantReceipt {
        doc_id: "doc-this".into(),
        request_id: "this".into(),
        member_did: member.into(),
        requested: derived.clone(),
        tuples: derived.clone(),
        withdrawn: false,
        owed: false,
        restore: false,
    };
    let receipts = [other.clone(), this.clone()];
    for fail_at in 0..derived.len() {
        let tuples = InMemoryTuples::holding(&other.tuples, Some(fail_at), false);
        let failed = issue_or_abandon(&tuples, &this, &receipts).await;
        assert!(
            matches!(&failed, Err(EnrollmentGrantError::Issue { tuple, .. }) if **tuple == *derived[fail_at].name()),
            "{fail_at}: {failed:?}"
        );
        assert_eq!(tuples.held(), other.tuples, "{fail_at}");
        let retried = InMemoryTuples::holding(&tuples.held(), None, false);
        issue_or_abandon(&retried, &this, &receipts).await.unwrap();
        assert_eq!(retried.held(), derived, "{fail_at}");
    }
}

/// When removing after a failed issue fails too, the error says so and the
/// receipt still accounts for what remains: a retried grant reissues every
/// tuple, and the revocation's withdrawal plan removes them.
#[nuclei::test]
async fn a_grant_whose_abandon_fails_is_repaired_by_a_retry_or_a_revocation() {
    use crate::test_support::doubles::InMemoryTuples;
    let member = "did:key:z6MkktTX7oEjtsXwBJXEBPnrDCj6J917M1ERALJQriozAes4";
    let derived = operator();
    let this = EnrollmentGrantReceipt {
        doc_id: "doc-this".into(),
        request_id: "this".into(),
        member_did: member.into(),
        requested: derived.clone(),
        tuples: derived.clone(),
        withdrawn: false,
        owed: false,
        restore: false,
    };
    let receipts = [this.clone()];
    let tuples = InMemoryTuples::holding(&[], Some(1), true);
    let failed = issue_or_abandon(&tuples, &this, &receipts).await;
    assert!(
        matches!(
            &failed,
            Err(EnrollmentGrantError::IssueNotAbandoned { tuple, removing, .. })
                if **tuple == *derived[1].name() && **removing == *derived[0].name()
        ),
        "{failed:?}"
    );
    assert_eq!(tuples.held(), derived[..1]);
    let retried = InMemoryTuples::holding(&tuples.held(), None, false);
    issue_or_abandon(&retried, &this, &receipts).await.unwrap();
    assert_eq!(retried.held(), derived);
    let revoked = InMemoryTuples::holding(&tuples.held(), None, false);
    for tuple in plan_withdrawal(&this, &receipts) {
        revoked.remove(&tuple).await.unwrap();
    }
    assert!(revoked.held().is_empty());
}
