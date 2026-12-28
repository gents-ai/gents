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

fn level_tuples(participant: Option<&Vec<String>>) -> Vec<EnrollmentGrantTuple> {
    match participant {
        Some(agents) => EnrollmentGrantTuple::of_level(&EnrollmentLevel::Participant {
            agents: agents.clone(),
        }),
        None => operator(),
    }
}

use gents_lean_vocab::families::enrollment_grant_traces_cases as family;

fn observe(
    subjects: &[String],
    universe: &[String],
    held: &[(String, EnrollmentGrantTuple)],
    receipts: &[EnrollmentGrantReceipt],
) -> family::StepObservation {
    family::StepObservation {
        holdings: subjects
            .iter()
            .map(|subject| family::Holding {
                subject: subject.clone(),
                tuples: universe
                    .iter()
                    .filter(|name| {
                        let tuple = EnrollmentGrantTuple::parse(name).unwrap();
                        held.contains(&(subject.clone(), tuple))
                    })
                    .cloned()
                    .collect(),
            })
            .collect(),
        receipts: receipts
            .iter()
            .map(|receipt| family::ReceiptObservation {
                request: receipt.request_id.clone(),
                member: receipt.member_did.clone(),
                requested: names(&receipt.requested),
                tuples: names(&receipt.tuples),
                withdrawn: receipt.withdrawn,
                owed: receipt.owed,
                restore: receipt.restore,
            })
            .collect(),
    }
}

/// The trace's members as the DIDs a withdrawal plan addresses.
fn as_did(member: &str) -> String {
    format!("did:key:{member}")
}

fn addressed(receipts: &[EnrollmentGrantReceipt]) -> Vec<EnrollmentGrantReceipt> {
    receipts
        .iter()
        .cloned()
        .map(|receipt| EnrollmentGrantReceipt {
            member_did: as_did(&receipt.member_did),
            ..receipt
        })
        .collect()
}

/// Apply the restorations the production plan of a revocation closes.
fn close_restorations(
    planned: Result<Option<EnrollmentGrantWithdrawal>, EnrollmentGrantError>,
    receipts: &mut [EnrollmentGrantReceipt],
) {
    let closed = planned
        .unwrap()
        .map_or_else(Vec::new, |withdrawal| withdrawal.restoring_doc_ids);
    for receipt in receipts {
        receipt.restore &= !closed.contains(&receipt.doc_id);
    }
}

fn owe(
    member: &str,
    retired: &[String],
    removed: &[EnrollmentGrantTuple],
    held: &mut Vec<(String, EnrollmentGrantTuple)>,
    receipts: &mut [EnrollmentGrantReceipt],
) {
    let retiring: Vec<_> = receipts
        .iter()
        .filter(|receipt| retired.contains(&receipt.doc_id))
        .cloned()
        .collect();
    let owing = plan_owing(member, &retiring.iter().collect::<Vec<_>>(), removed);
    held.retain(|(subject, tuple)| {
        !(subject == member && !tuple.is_relation() && removed.contains(tuple))
    });
    for receipt in receipts {
        if retired.contains(&receipt.doc_id) {
            receipt.withdrawn = true;
            receipt.owed |= owing.contains(&receipt.doc_id);
        }
    }
}

fn take_over(member: &str, receipts: &mut [EnrollmentGrantReceipt]) {
    for receipt in receipts {
        if receipt.member_did == member && receipt.owed {
            receipt.owed = false;
            receipt.restore = true;
        }
    }
}

fn relations(
    member: &str,
    receipts: &[EnrollmentGrantReceipt],
    flagged: fn(&EnrollmentGrantReceipt) -> bool,
) -> Vec<EnrollmentGrantTuple> {
    receipts
        .iter()
        .filter(|receipt| receipt.member_did == member && flagged(receipt))
        .flat_map(|receipt| receipt.tuples.iter().filter(|tuple| tuple.is_relation()))
        .cloned()
        .collect()
}

fn restore(
    member: &str,
    held: &mut Vec<(String, EnrollmentGrantTuple)>,
    receipts: &mut [EnrollmentGrantReceipt],
) {
    if !receipts
        .iter()
        .any(|receipt| receipt.restore && receipt.member_did == member)
    {
        return;
    }
    for tuple in relations(member, receipts, |receipt| receipt.restore) {
        let entry = (member.to_owned(), tuple);
        let owed = owes_tuple(member, &entry.1, receipts);
        let accounted = receipts
            .iter()
            .any(|receipt| receipt.accounts(member, &entry.1));
        if restoration_step(owed, held.contains(&entry), accounted) == RestorationStep::Restore {
            held.push(entry);
        }
    }
    for receipt in receipts {
        if receipt.member_did == member {
            receipt.restore = false;
        }
    }
}

fn settle(
    member: &str,
    held: &mut Vec<(String, EnrollmentGrantTuple)>,
    receipts: &mut [EnrollmentGrantReceipt],
) {
    for tuple in relations(member, receipts, |receipt| receipt.owed) {
        let accounted = receipts
            .iter()
            .any(|receipt| receipt.accounts(member, &tuple));
        if settlement_step(true, accounted) == SettlementStep::Issue {
            held.retain(|(subject, held)| !(subject == member && *held == tuple));
            assert_eq!(after_removal(accounted), AfterRemoval::Close);
        }
    }
    for receipt in receipts {
        if receipt.member_did == member {
            receipt.owed = false;
        }
    }
}

/// Replays each Lean trace through the production planners. The fixture
/// only applies their decisions to a native-shaped tuple set: grants insert,
/// a revocation removes exactly what `plan_withdrawal` returns.
#[test]
fn grant_and_revocation_planners_replay_lean_traces() {
    family::replay(|input| {
        let derived = operator();
        for name in &input.observed {
            assert_eq!(EnrollmentGrantTuple::parse(name).unwrap().name(), *name);
        }
        let mut held: Vec<(String, EnrollmentGrantTuple)> = Vec::new();
        let mut receipts: Vec<EnrollmentGrantReceipt> = Vec::new();
        let mut steps = Vec::new();
        for step in &input.steps {
            let revocation = match step.action.as_str() {
                "revoke" | "owe_revoke" => {
                    EnrollmentGrantWithdrawal::plan(&step.request, &addressed(&receipts))
                }
                "revoke_member" | "owe_revoke_member" | "expire" => {
                    EnrollmentGrantWithdrawal::plan_membership(
                        &as_did(&step.member),
                        &addressed(&receipts),
                    )
                }
                _ => Ok(None),
            };
            match step.action.as_str() {
                "grant" | "grant_interrupted" => {
                    let request = step.request.as_str();
                    let member = step.member.as_str();
                    let issued = if step.action == "grant" {
                        usize::MAX
                    } else {
                        usize::try_from(step.issued).unwrap()
                    };
                    let existing = receipts
                        .iter()
                        .find(|receipt| receipt.request_id == request)
                        .cloned();
                    let to_issue = match &existing {
                        Some(receipt) if receipt.withdrawn => Vec::new(),
                        Some(receipt) => plan_reissue(receipt),
                        None => {
                            let member_held: Vec<_> = held
                                .iter()
                                .filter(|(subject, _)| subject == member)
                                .map(|(_, tuple)| tuple.clone())
                                .collect();
                            let want = level_tuples(step.participant.as_ref());
                            let recorded = plan_grant(member, &want, &member_held, &receipts);
                            take_over(member, &mut receipts);
                            receipts.push(EnrollmentGrantReceipt {
                                doc_id: format!("receipt-{request}"),
                                request_id: request.to_owned(),
                                member_did: member.to_owned(),
                                requested: want,
                                tuples: recorded.clone(),
                                withdrawn: false,
                                owed: false,
                                restore: false,
                            });
                            recorded
                        }
                    };
                    let new: Vec<_> = to_issue
                        .into_iter()
                        .filter(|tuple| !held.contains(&(member.to_owned(), tuple.clone())))
                        .take(issued)
                        .collect();
                    for tuple in new {
                        held.push((member.to_owned(), tuple));
                    }
                }
                "abandon" => {
                    let request = step.request.as_str();
                    let live = receipts
                        .iter()
                        .find(|receipt| receipt.request_id == request && !receipt.withdrawn)
                        .cloned();
                    if let Some(abandoned) = live {
                        let removed = plan_withdrawal(&abandoned, &receipts);
                        held.retain(|(subject, tuple)| {
                            !(*subject == abandoned.member_did && removed.contains(tuple))
                        });
                    }
                }
                "independent" => {
                    let member = step.member.clone();
                    let tuple = EnrollmentGrantTuple::parse(&step.tuple).unwrap();
                    if !held.contains(&(member.clone(), tuple.clone())) {
                        held.push((member, tuple));
                    }
                }
                "revoke" => {
                    let request = step.request.as_str();
                    let live = receipts
                        .iter()
                        .find(|receipt| receipt.request_id == request && !receipt.withdrawn)
                        .cloned();
                    if let Some(revoked) = live {
                        let withdrawn = plan_withdrawal(&revoked, &receipts);
                        held.retain(|(subject, tuple)| {
                            !(*subject == revoked.member_did && withdrawn.contains(tuple))
                        });
                        for receipt in &mut receipts {
                            if receipt.request_id == request {
                                receipt.withdrawn = true;
                            }
                        }
                    }
                }
                "revoke_member" => {
                    let member = step.member.as_str();
                    let withdrawn = plan_membership_withdrawal(member, &receipts);
                    held.retain(|(subject, tuple)| {
                        !(subject == member && withdrawn.contains(tuple))
                    });
                    for receipt in &mut receipts {
                        if receipt.member_did == member {
                            receipt.withdrawn = true;
                        }
                    }
                }
                "owe_revoke" => {
                    let live = receipts
                        .iter()
                        .find(|receipt| receipt.request_id == step.request && !receipt.withdrawn)
                        .cloned();
                    if let Some(revoked) = live {
                        let removed = plan_withdrawal(&revoked, &receipts);
                        let member = revoked.member_did.clone();
                        owe(
                            &member,
                            &[revoked.doc_id],
                            &removed,
                            &mut held,
                            &mut receipts,
                        );
                    }
                }
                "owe_revoke_member" => {
                    let member = step.member.as_str();
                    let removed = plan_membership_withdrawal(member, &receipts);
                    let retired: Vec<_> = receipts
                        .iter()
                        .filter(|receipt| receipt.member_did == member)
                        .map(|receipt| receipt.doc_id.clone())
                        .collect();
                    owe(member, &retired, &removed, &mut held, &mut receipts);
                }
                "settle" => settle(&step.member, &mut held, &mut receipts),
                "grant_other" => {
                    let member = step.member.clone();
                    let tuple = EnrollmentGrantTuple::parse(&step.tuple).unwrap();
                    let owed = withdrawal_owed(&member, &receipts);
                    let admitted = match tuple {
                        EnrollmentGrantTuple::Permission(_) => permission_grant_admitted(owed),
                        EnrollmentGrantTuple::NodeAdministrator => {
                            for receipt in &mut receipts {
                                if receipt.member_did == member && receipt.tuples.contains(&tuple) {
                                    receipt.owed = false;
                                }
                            }
                            true
                        }
                        EnrollmentGrantTuple::AgentInvoker(_) => true,
                    };
                    if admitted && !held.contains(&(member.clone(), tuple.clone())) {
                        held.push((member, tuple));
                    }
                }
                "expire" => {
                    let member = step.member.as_str();
                    let removed = plan_membership_withdrawal(member, &receipts);
                    let retired: Vec<_> = receipts
                        .iter()
                        .filter(|receipt| receipt.member_did == member)
                        .map(|receipt| receipt.doc_id.clone())
                        .collect();
                    owe(member, &retired, &removed, &mut held, &mut receipts);
                }
                "settle_by_node" => {}
                "overtaking_removal" => {
                    let removal = EnrollmentGrantTuple::parse(&step.tuple).unwrap();
                    held.retain(|(subject, tuple)| !(*subject == step.member && *tuple == removal));
                }
                "restore" => restore(&step.member, &mut held, &mut receipts),
                other => panic!("{}: unknown action {other}", input.name),
            }
            close_restorations(revocation, &mut receipts);
            steps.push(observe(&input.subjects, &input.observed, &held, &receipts));
        }
        family::TraceOutput {
            derived: names(&derived),
            steps,
        }
    });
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
            &level_tuples(input.participant.as_ref()),
        )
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
