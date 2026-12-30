use anyhow::{Context, Result};
use gents_protocol::canonical::is_retired_reserved_id;
use gents_protocol::event_delivery::EventConsumer;

use crate::event_source_cursor::{self, CursorRecord, ResolvedConsumerBinding};
use crate::ConfigurationNodeBinding;
use crate::{
    Callback, CallbackBinding, ConcurrencyMode, EventSource, MissingReference, Task, Trigger,
    TriggerSource,
};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigApplyTxn;

async fn trigger_binding(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    trigger_id: &str,
) -> Result<(Trigger, EventSource)> {
    let (_, trigger, _, source) = trigger_binding_with_ids(txn, owner, trigger_id).await?;
    Ok((trigger, source))
}

async fn trigger_binding_with_ids(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    trigger_id: &str,
) -> Result<(String, Trigger, String, EventSource)> {
    let (tenant_id, raw_trigger_id) =
        gents_protocol::trigger_delivery::split_scoped_automation_key(trigger_id);
    let (trigger_doc, value) = crate::desired_state::read_record_scoped(
        txn,
        Collection::Trigger,
        owner,
        tenant_id,
        raw_trigger_id,
    )
    .await?
    .context("cursor trigger disappeared")?;
    let trigger: Trigger = crate::decode_desired_state_document(&value)?;
    let TriggerSource::Event { event_source_id } = &trigger.source else {
        anyhow::bail!("arrival cursor requires an event trigger")
    };
    let (source_doc, source) = crate::desired_state::read_record_scoped(
        txn,
        Collection::EventSource,
        owner,
        tenant_id,
        event_source_id,
    )
    .await?
    .ok_or_else(|| MissingReference {
        collection: Collection::Trigger,
        id: raw_trigger_id.to_owned(),
        field: "source.event_source_id".into(),
        target: Collection::EventSource,
        target_id: event_source_id.clone(),
        node_did: owner.to_owned(),
    })?;
    Ok((
        trigger_doc,
        trigger,
        source_doc,
        crate::decode_desired_state_document(&source)?,
    ))
}

struct ResolvedConsumer {
    enabled: bool,
    serial: bool,
    source: EventSource,
    agent_did: String,
}

async fn trigger_agent(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    tenant_id: &str,
    trigger: &Trigger,
) -> Result<String> {
    Ok(trigger_task(txn, owner, tenant_id, trigger)
        .await?
        .agent_did)
}

async fn trigger_task(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    tenant_id: &str,
    trigger: &Trigger,
) -> Result<Task> {
    Ok(trigger_task_with_id(txn, owner, tenant_id, trigger)
        .await?
        .1)
}

async fn trigger_task_with_id(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    tenant_id: &str,
    trigger: &Trigger,
) -> Result<(String, Task)> {
    let (doc, task) = crate::desired_state::read_record_scoped(
        txn,
        Collection::Task,
        owner,
        tenant_id,
        &trigger.task_id,
    )
    .await?
    .context("trigger Task is unavailable")?;
    Ok((doc, crate::decode_desired_state_document(&task)?))
}

async fn callback_binding(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    binding_id: &str,
) -> Result<(CallbackBinding, EventSource)> {
    let (tenant_id, raw_binding_id) =
        gents_protocol::trigger_delivery::split_scoped_automation_key(binding_id);
    let (_, value) = crate::desired_state::read_record_scoped(
        txn,
        Collection::CallbackBinding,
        owner,
        tenant_id,
        raw_binding_id,
    )
    .await?
    .context("cursor callback binding disappeared")?;
    let binding: CallbackBinding = crate::decode_desired_state_document(&value)?;
    let (_, source) = crate::desired_state::read_record_scoped(
        txn,
        Collection::EventSource,
        owner,
        tenant_id,
        &binding.event_source_id,
    )
    .await?
    .ok_or_else(|| MissingReference {
        collection: Collection::CallbackBinding,
        id: raw_binding_id.to_owned(),
        field: "event_source_id".into(),
        target: Collection::EventSource,
        target_id: binding.event_source_id.clone(),
        node_did: owner.to_owned(),
    })?;
    Ok((binding, crate::decode_desired_state_document(&source)?))
}

async fn event_binding(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
) -> Result<ResolvedConsumer> {
    match consumer {
        EventConsumer::Trigger { trigger_id } => {
            let (tenant_id, _) =
                gents_protocol::trigger_delivery::split_scoped_automation_key(trigger_id);
            let (trigger, source) = trigger_binding(txn, owner, trigger_id).await?;
            let agent_did = trigger_agent(txn, owner, tenant_id, &trigger).await?;
            Ok(ResolvedConsumer {
                enabled: trigger.enabled,
                serial: trigger.concurrency == Some(ConcurrencyMode::Serial),
                source,
                agent_did,
            })
        }
        EventConsumer::CallbackBinding { binding_id } => {
            let (tenant_id, _) =
                gents_protocol::trigger_delivery::split_scoped_automation_key(binding_id);
            let (binding, source) = callback_binding(txn, owner, binding_id).await?;
            let callback = crate::desired_state::read_record_scoped(
                txn,
                Collection::Callback,
                owner,
                tenant_id,
                &binding.callback_id,
            )
            .await?
            .map(|(_, value)| crate::decode_desired_state_document::<Callback>(&value))
            .transpose()?;
            Ok(ResolvedConsumer {
                enabled: binding.enabled && callback.is_some_and(|callback| callback.enabled),
                serial: false,
                source,
                agent_did: binding.agent_did,
            })
        }
    }
}

async fn consumer_agent(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
) -> Result<String> {
    match consumer {
        EventConsumer::Trigger { trigger_id } => {
            let (tenant_id, raw_trigger_id) =
                gents_protocol::trigger_delivery::split_scoped_automation_key(trigger_id);
            let (_, trigger) = crate::desired_state::read_record_scoped(
                txn,
                Collection::Trigger,
                owner,
                tenant_id,
                raw_trigger_id,
            )
            .await?
            .context("cursor Trigger is unavailable")?;
            let trigger: Trigger = crate::decode_desired_state_document(&trigger)?;
            trigger_agent(txn, owner, tenant_id, &trigger).await
        }
        EventConsumer::CallbackBinding { binding_id } => {
            let (tenant_id, raw_binding_id) =
                gents_protocol::trigger_delivery::split_scoped_automation_key(binding_id);
            let (_, binding) = crate::desired_state::read_record_scoped(
                txn,
                Collection::CallbackBinding,
                owner,
                tenant_id,
                raw_binding_id,
            )
            .await?
            .context("cursor CallbackBinding is unavailable")?;
            Ok(crate::decode_desired_state_document::<CallbackBinding>(&binding)?.agent_did)
        }
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn load_or_seed(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
) -> Result<CursorRecord> {
    let binding = event_binding(txn, owner, consumer).await?;
    load_or_seed_for_source_with_node_binding(
        txn,
        owner,
        consumer,
        &binding.source.source_collection,
        None,
    )
    .await
}

pub async fn load_or_seed_for_source(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    collection: &str,
) -> Result<CursorRecord> {
    load_or_seed_for_source_with_node_binding(txn, owner, consumer, collection, None).await
}

/// The selected Agent is resolved only when a cursor must be created, so an
/// existing cursor stays readable after its consumer configuration changes.
pub(crate) async fn load_or_seed_for_source_with_node_binding(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    collection: &str,
    node_binding: Option<&ConfigurationNodeBinding>,
) -> Result<CursorRecord> {
    match event_source_cursor::inspect_for_source(txn, owner, consumer, collection).await? {
        event_source_cursor::CursorLoad::Found(record) => return Ok(record),
        event_source_cursor::CursorLoad::UndecodableContained { doc_id } => {
            anyhow::bail!(
                "admitted arrival cursor {doc_id} cannot be decoded; refusing to duplicate cursor_key"
            );
        }
        event_source_cursor::CursorLoad::Absent => {}
    }
    let writer = consumer_agent(txn, owner, consumer).await?;
    match event_source_cursor::seed_for_source(
        txn,
        owner,
        consumer,
        collection,
        &writer,
        node_binding,
    )
    .await?
    {
        event_source_cursor::SeededCursor::Immediate(record) => Ok(record),
        event_source_cursor::SeededCursor::Deferred => {
            anyhow::bail!(
                "arrival cursor seed was deferred over HTTP before document ID was available"
            )
        }
    }
}

async fn seed_once(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    node_binding: Option<&ConfigurationNodeBinding>,
    seeded: &mut rapidhash::RapidHashSet<String>,
) -> Result<()> {
    let binding = event_binding(txn, owner, consumer).await?;
    let collection = &binding.source.source_collection;
    if !seeded.insert(consumer.cursor_key(owner, collection)) {
        return Ok(());
    }
    if !matches!(
        event_source_cursor::inspect_for_source(txn, owner, consumer, collection).await?,
        event_source_cursor::CursorLoad::Absent
    ) {
        return Ok(());
    }
    let _ = event_source_cursor::seed_for_source(
        txn,
        owner,
        consumer,
        collection,
        &binding.agent_did,
        node_binding,
    )
    .await?;
    Ok(())
}

/// Cursor creation belongs to the configuration transaction, including a
/// source-only replacement while its consumers are disabled. Waiting until
/// runtime reconciliation would skip documents arriving after that replacement.
async fn seed_referencing_consumers(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    event_source_tenant_id: &str,
    event_source_id: &str,
    node_binding: Option<&ConfigurationNodeBinding>,
    seeded: &mut rapidhash::RapidHashSet<String>,
) -> Result<()> {
    use gents_protocol::document_query::{
        fields::{callback_binding as callback_fields, trigger as trigger_fields},
        Filter, Query, QuerySet, Selection,
    };
    let triggers = Query::select(
        Selection::new()
            .field(trigger_fields::TRIGGER_ID)
            .field(trigger_fields::TENANT_ID)
            .field(trigger_fields::SOURCE),
    )
    .filter(Filter::eq(trigger_fields::NODE_DID, owner));
    let callback_bindings = Query::select(
        Selection::new()
            .field(callback_fields::BINDING_ID)
            .field(callback_fields::TENANT_ID),
    )
    .filter(Filter::eq(callback_fields::NODE_DID, owner).and(Filter::eq(
        callback_fields::EVENT_SOURCE_ID,
        event_source_id,
    )));
    let response = txn
        .run(
            &QuerySet::new()
                .plain(&triggers)
                .plain(&callback_bindings)
                .render(),
        )
        .await?;
    for row in response["data"]["Trigger"]
        .as_array()
        .context("source consumers omitted rows")?
    {
        if row["source"]["kind"] == "event" && row["source"]["event_source_id"] == event_source_id {
            let trigger_id = row["trigger_id"]
                .as_str()
                .context("source consumer lacks trigger ID")?;
            if is_retired_reserved_id(trigger_id) {
                continue;
            }
            let tenant_id = row["tenant_id"].as_str().unwrap_or("");
            if tenant_id != event_source_tenant_id {
                continue;
            }
            let consumer = EventConsumer::Trigger {
                trigger_id: gents_protocol::trigger_delivery::scoped_automation_key(
                    tenant_id, trigger_id,
                ),
            };
            seed_once(txn, owner, &consumer, node_binding, seeded).await?;
        }
    }
    for row in response["data"]["CallbackBinding"]
        .as_array()
        .context("source callback consumers omitted rows")?
    {
        let binding_id = row["binding_id"]
            .as_str()
            .context("source consumer lacks binding ID")?;
        if is_retired_reserved_id(binding_id) {
            continue;
        }
        let tenant_id = row["tenant_id"].as_str().unwrap_or("");
        if tenant_id != event_source_tenant_id {
            continue;
        }
        let consumer = EventConsumer::CallbackBinding {
            binding_id: gents_protocol::trigger_delivery::scoped_automation_key(
                tenant_id, binding_id,
            ),
        };
        seed_once(txn, owner, &consumer, node_binding, seeded).await?;
    }
    Ok(())
}

/// Seed the cursors of the event consumers a configuration plan writes, after
/// its documents and grants are applied.
pub(crate) async fn seed_planned_consumers(
    txn: &ConfigApplyTxn<'_>,
    plan: &crate::DesiredStateApplyPlan,
    node_binding: Option<&ConfigurationNodeBinding>,
) -> Result<()> {
    let mut seeded = rapidhash::RapidHashSet::default();
    for document in plan.documents() {
        let (owner, id) = crate::document_identity(document.collection, &document.add)?;
        let tenant_id =
            crate::desired_state::plan::document_tenant_id(document.collection, &document.add);
        match document.collection {
            Collection::EventSource => {
                seed_referencing_consumers(txn, owner, tenant_id, id, node_binding, &mut seeded)
                    .await?;
            }
            Collection::Trigger => {
                let trigger: Trigger = crate::decode_desired_state_document(&document.update)?;
                if matches!(trigger.source, TriggerSource::Event { .. }) {
                    let consumer = EventConsumer::Trigger {
                        trigger_id: gents_protocol::trigger_delivery::scoped_automation_key(
                            tenant_id, id,
                        ),
                    };
                    seed_once(txn, owner, &consumer, node_binding, &mut seeded).await?;
                }
            }
            Collection::CallbackBinding => {
                let consumer = EventConsumer::CallbackBinding {
                    binding_id: gents_protocol::trigger_delivery::scoped_automation_key(
                        tenant_id, id,
                    ),
                };
                seed_once(txn, owner, &consumer, node_binding, &mut seeded).await?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Cached runtime snapshots cannot authorize new admissions after a committed
/// disable or source replacement.
#[cfg(feature = "embedded-node")]
pub async fn validate_event_admission(
    txn: &ConfigApplyTxn<'_>,
    fire: &gents_protocol::trigger_delivery::TriggerFire,
    expected_generation: &serde_json::Value,
) -> Result<()> {
    let (tenant_id, _) =
        gents_protocol::trigger_delivery::split_scoped_automation_key(&fire.identity.trigger_id);
    let (trigger_doc, trigger, source_doc, source) =
        trigger_binding_with_ids(txn, &fire.identity.owner_did, &fire.identity.trigger_id).await?;
    let (task_doc, task) =
        trigger_task_with_id(txn, &fire.identity.owner_did, tenant_id, &trigger).await?;
    anyhow::ensure!(
        txn.actor_did() == Some(task.agent_did.as_str()),
        "event trigger selected Agent changed before admission"
    );
    crate::observe_unattended_agent_in_txn(txn, &fire.identity.owner_did, &task.agent_did).await?;
    anyhow::ensure!(
        crate::automation::event_admission_generation(
            &source,
            &trigger,
            &task,
            &crate::automation::EventConfigDocIds {
                trigger: &trigger_doc,
                source: &source_doc,
                task: &task_doc,
            }
        )? == *expected_generation,
        "event source, trigger, or Task changed before admission"
    );
    anyhow::ensure!(trigger.enabled, "event trigger is disabled");
    anyhow::ensure!(task.enabled, "event Task is disabled");
    anyhow::ensure!(
        crate::event_trigger::outcome_source_allowed(&source.source_collection, fire.emit_outcome,),
        "a Task sourced from FireOutcome cannot emit another FireOutcome"
    );
    anyhow::ensure!(
        trigger.task_id == fire.task_id,
        "event trigger Task binding changed before admission"
    );
    anyhow::ensure!(
        if fire.identity.source_collection == "EventGroupState" {
            source.group.is_some()
        } else {
            source.group.is_none() && source.source_collection == fire.identity.source_collection
        },
        "event source binding changed before admission"
    );
    Ok(())
}

pub async fn exclude_arrival(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    expected_collection: &str,
    after: &str,
) -> Result<()> {
    anyhow::ensure!(
        checkpoint_prefix(txn, owner, consumer, expected_collection, after, false).await?,
        "arrival prefix remains unadmitted"
    );
    Ok(())
}

/// Completeness comes from the native receiving-node journal, within the same
/// transaction as the persisted binding, filter, receipts and checkpoint.
pub async fn checkpoint_prefix(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    collection: &str,
    through: &str,
    legacy_serial_busy: bool,
) -> Result<bool> {
    let ResolvedConsumer {
        enabled,
        serial,
        source,
        agent_did,
    } = event_binding(txn, owner, consumer).await?;
    anyhow::ensure!(
        txn.actor_did() == Some(agent_did.as_str()),
        "event consumer selected Agent changed before checkpoint"
    );
    anyhow::ensure!(
        source.source_collection == collection && source.group.is_none(),
        "event source binding changed before checkpoint"
    );
    event_source_cursor::checkpoint_prefix_for_binding(
        txn,
        owner,
        consumer,
        collection,
        through,
        legacy_serial_busy,
        &ResolvedConsumerBinding {
            agent_did,
            enabled,
            serial,
            filter: source.filter,
        },
    )
    .await
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn acknowledge_fire(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    source_collection: &str,
    _source_doc_id: &str,
    after: &str,
) -> Result<()> {
    anyhow::ensure!(
        checkpoint_prefix(txn, owner, consumer, source_collection, after, false).await?,
        "arrival prefix remains unadmitted"
    );
    Ok(())
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn advance(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    collection: &str,
    after: &str,
) -> Result<()> {
    let writer = consumer_agent(txn, owner, consumer).await?;
    event_source_cursor::persist_checkpoint(txn, owner, consumer, collection, after, &writer).await
}
