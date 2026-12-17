use super::*;
use crate::client_journal::records;
use crate::client_journal::store::ClientJournalStore;
use crate::local::store_key::StoreKey;

#[nuclei::test]
async fn generated_goal_delivery_histories_survive_the_existing_journal() -> Result<()> {
    for case in gents_lean_vocab::families::goal_client_delivery_contracts_durable_trace::cases() {
        let input = serde_json::to_value(&case.input)?;
        let actions = input["actions"].as_array().context("actions")?;
        // Each history runs against the journal of the desktop whose client
        // issues its first command.
        let mut facts = Facts::new()?;
        let client = facts.client(number(&actions[0]["intent"], "client")?)?;
        let home = tempfile::tempdir()?;
        let store =
            ClientJournalStore::open_ephemeral(&home.path().join("journal"), &client).await?;
        let mut steps = Vec::new();
        for action in actions {
            let before = facts.records_json(&records::goal::list(&store, &client).await?)?;
            let output = match action["kind"].as_str().context("action")? {
                "reserve" => {
                    let proposal = facts.record(&proposal(action)).await?;
                    let decision = match records::goal::reserve(&store, &proposal).await {
                        Ok(record) => record.decision(),
                        Err(_) => Decision::Refused,
                    };
                    facts.output(decision, None)?
                }
                "query" | "resume" => {
                    let intent = facts.intent(&action["intent"])?;
                    match records::goal::recover(&store, &intent).await {
                        Ok(record) => {
                            let records = record.into_iter().collect::<Vec<_>>();
                            let (decision, effect) = if action["kind"] == "resume" {
                                resume(&records, &intent)
                            } else {
                                (query(&records, &intent), None)
                            };
                            facts.output(decision, effect)?
                        }
                        Err(_) => facts.output(Decision::Refused, None)?,
                    }
                }
                "observe" => {
                    let intent = facts.intent(&action["intent"])?;
                    let receipt = facts.receipt(&action["receipt"], &action["intent"]).await?;
                    let record = records::goal::recover(&store, &intent)
                        .await?
                        .context("reservation")?;
                    records::goal::update(&store, &intent, &record.reference, Some(&receipt))
                        .await?;
                    Value::Null
                }
                "acknowledge" => {
                    let intent = facts.intent(&action["intent"])?;
                    let command = facts
                        .command(&action["prepared"], &action["intent"])
                        .await?;
                    records::goal::update(&store, &intent, &reference_of(command)?, None).await?;
                    Value::Null
                }
                "reconnect" => Value::Null,
                other => anyhow::bail!("unknown action {other}"),
            };
            let records = records::goal::list(&store, &client).await?;
            steps.push(
                json!({"before":before,"after":facts.records_json(&records)?,"output":output}),
            );
            for record in records {
                let retained = records::goal::recover(&store, &record.intent)
                    .await?
                    .context("retained")?;
                assert_eq!(
                    facts.records_json(&[retained])?,
                    facts.records_json(std::slice::from_ref(&record))?
                );
            }
        }
        store.close().await;
        case.check(serde_json::from_value(Value::Array(steps))?);
    }
    Ok(())
}

#[nuclei::test]
async fn competing_goal_reservations_and_acknowledgement_survive_reopen() -> Result<()> {
    for case in
        gents_lean_vocab::families::goal_client_delivery_contracts_reopened_acknowledgement::cases()
    {
        let input = serde_json::to_value(&case.input)?;
        let actions = input["actions"].as_array().context("actions")?;
        let mut facts = Facts::new()?;
        let proposal = facts.record(&proposal(&actions[0])).await?;
        let signed = serde_json::to_vec(proposal.prepared.as_ref().unwrap())?;
        let home = tempfile::tempdir()?;
        let key = StoreKey::generate_for_test();
        let open = || {
            ClientJournalStore::open(
                home.path(),
                &proposal.intent.client_did,
                key.clone_for_test(),
                None,
            )
        };
        let store = open().await?;
        let (left, right) = nuclei::join!(
            records::goal::reserve(&store, &proposal),
            records::goal::reserve(&store, &proposal)
        );
        assert_eq!(left?.reference, right?.reference);
        store.close().await;
        drop(store);
        let store = open().await?;
        let record = records::goal::recover(&store, &proposal.intent)
            .await?
            .context("reopened reservation")?;
        assert_eq!(
            serde_json::to_vec(record.prepared.as_ref().unwrap())?,
            signed
        );
        let reserved = facts.records_json(&[record])?;
        let receipt = facts
            .receipt(&actions[1]["receipt"], &actions[1]["intent"])
            .await?;
        let settled = records::goal::update(
            &store,
            &proposal.intent,
            &proposal.reference,
            Some(&receipt),
        )
        .await?;
        let settled = facts.records_json(&[settled])?;
        let acknowledged =
            records::goal::update(&store, &proposal.intent, &proposal.reference, None).await?;
        let acknowledged = facts.records_json(&[acknowledged])?;
        store.close().await;
        drop(store);
        let store = open().await?;
        let record = records::goal::recover(&store, &proposal.intent)
            .await?
            .context("reopened acknowledgement")?;
        assert_eq!(
            facts.records_json(std::slice::from_ref(&record))?,
            acknowledged
        );
        let replay = records::goal::reserve(&store, &proposal).await?;
        assert_eq!(replay.reference, record.reference);
        assert!(replay.prepared.is_none());
        store.close().await;
        case.check(serde_json::from_value(json!([
            reserved,
            settled,
            acknowledged
        ]))?);
    }
    Ok(())
}

#[nuclei::test]
async fn competing_distinct_signed_proposals_share_one_committed_goal_preparation() -> Result<()> {
    for case in gents_lean_vocab::families::goal_client_delivery_contracts_racing_proposals::cases()
    {
        let input = serde_json::to_value(&case.input)?;
        let mut facts = Facts::new()?;
        let mut proposals = Vec::new();
        for action in input["actions"].as_array().context("actions")? {
            proposals.push(facts.record(&proposal(action)).await?);
        }
        let home = tempfile::tempdir()?;
        let client = proposals[0].intent.client_did.clone();
        let store =
            ClientJournalStore::open_ephemeral(&home.path().join("journal"), &client).await?;
        let checked = async {
            assert_ne!(proposals[0].reference, proposals[1].reference);
            let (left, right) = nuclei::join!(
                records::goal::reserve(&store, &proposals[0]),
                records::goal::reserve(&store, &proposals[1]),
            );
            let left = left?;
            let right = right?;
            let rows = records::goal::list(&store, &client).await?;
            assert!(rows.iter().all(|row| row.reference == left.reference));
            let winner = proposals
                .iter()
                .find(|proposal| proposal.reference == left.reference)
                .context("a signed proposal must win")?;
            assert_eq!(
                serde_json::to_vec(&left.prepared)?,
                serde_json::to_vec(&winner.prepared)?
            );
            assert_eq!(
                serde_json::to_vec(&right.prepared)?,
                serde_json::to_vec(&winner.prepared)?
            );
            Ok::<_, anyhow::Error>(
                gents_lean_vocab::families::goal_client_delivery_contracts_racing_proposals::RacingOutput {
                    shared_preparation: left.reference == right.reference,
                    records: rows.len() as u64,
                },
            )
        }
        .await;
        store.close().await;
        case.check(checked?);
    }
    Ok(())
}
