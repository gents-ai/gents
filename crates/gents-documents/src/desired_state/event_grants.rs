use super::plan::document_tenant_id;
use super::read::read_record_scoped;
use crate::{
    document_identity, read_desired_state_record_in_txn as read_record, DesiredStateApplyPlan,
};
use anyhow::{Context, Result};
use gents_protocol::trigger_delivery::scoped_automation_key;
use gents_store::collection::Collection;
use gents_store::config_client::ConfigApplyTxn;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, PartialEq, Eq)]
struct Selection {
    agent: String,
    source: Option<String>,
    collection: Option<String>,
    callback: Option<String>,
    module: Option<String>,
}

pub(crate) struct ObservedTrigger {
    doc_id: String,
    selected: Option<Selection>,
}

type ScopedKey = (String, String, String);

pub(crate) struct Capture {
    triggers: BTreeMap<ScopedKey, Option<ObservedTrigger>>,
    callbacks: BTreeMap<ScopedKey, Option<Selection>>,
}

async fn source_collection(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    tenant_id: &str,
    id: &str,
) -> Result<Option<String>> {
    Ok(
        read_record_scoped(txn, Collection::EventSource, owner, tenant_id, id)
            .await?
            .and_then(|(_, value)| value["source_collection"].as_str().map(str::to_owned)),
    )
}

async fn observe_callback(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    tenant_id: &str,
    id: &str,
) -> Result<Option<Selection>> {
    let Some((_, value)) =
        read_record_scoped(txn, Collection::CallbackBinding, owner, tenant_id, id).await?
    else {
        return Ok(None);
    };
    let binding: crate::CallbackBinding = super::projection::decode_desired_state_document(&value)?;
    let collection = source_collection(txn, owner, tenant_id, &binding.event_source_id).await?;
    let module = match read_record_scoped(
        txn,
        Collection::Callback,
        owner,
        tenant_id,
        &binding.callback_id,
    )
    .await?
    {
        Some((_, value)) => {
            let callback: crate::Callback =
                super::projection::decode_desired_state_document(&value)?;
            match callback.handler {
                crate::CallbackHandler::Module { module_id, .. } => Some(module_id),
                _ => None,
            }
        }
        None => None,
    };
    Ok(Some(Selection {
        agent: binding.agent_did,
        source: Some(binding.event_source_id),
        collection,
        callback: Some(binding.callback_id),
        module,
    }))
}

async fn observe(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    tenant_id: &str,
    id: &str,
) -> Result<Option<ObservedTrigger>> {
    let Some((doc_id, value)) =
        read_record_scoped(txn, Collection::Trigger, owner, tenant_id, id).await?
    else {
        return Ok(None);
    };
    let trigger: crate::Trigger = super::projection::decode_desired_state_document(&value)?;
    let selected = match read_record_scoped(
        txn,
        Collection::Task,
        owner,
        tenant_id,
        &trigger.task_id,
    )
    .await?
    {
        // A command Task has no Agent to read an event source as.
        Some((_, task))
            if task
                .get("command")
                .is_some_and(|command| !command.is_null()) =>
        {
            None
        }
        Some((_, task)) => {
            let task: crate::Task = super::projection::decode_desired_state_document(&task)?;
            let source = match trigger.source {
                crate::TriggerSource::Event { event_source_id } => Some(event_source_id),
                crate::TriggerSource::Schedule { .. } => None,
            };
            let collection = match source.as_deref() {
                Some(id) => source_collection(txn, owner, tenant_id, id).await?,
                None => None,
            };
            Some(Selection {
                agent: task.agent_did,
                source,
                collection,
                callback: None,
                module: None,
            })
        }
        None => None,
    };
    Ok(Some(ObservedTrigger { doc_id, selected }))
}

fn row_tenant_id(row: &serde_json::Value) -> &str {
    row.get("tenant_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
}

pub(crate) async fn capture(
    txn: &ConfigApplyTxn<'_>,
    plan: &DesiredStateApplyPlan,
) -> Result<Capture> {
    let mut triggers = BTreeSet::new();
    let mut callbacks = BTreeMap::new();
    for document in plan.documents() {
        let (owner, id) = document_identity(document.collection, &document.add)?;
        let tenant_id = document_tenant_id(document.collection, &document.add);
        match document.collection {
            Collection::Trigger => {
                triggers.insert((owner.to_owned(), tenant_id.to_owned(), id.to_owned()));
            }
            Collection::CallbackBinding => {
                callbacks.insert(
                    (owner.to_owned(), tenant_id.to_owned(), id.to_owned()),
                    observe_callback(txn, owner, tenant_id, id).await?,
                );
            }
            Collection::Callback => {
                let rendered = {
                    use gents_protocol::document_query::{
                        fields::callback_binding as fields, Filter, Query, Selection,
                    };
                    Query::select(
                        Selection::new()
                            .field(fields::BINDING_ID)
                            .field(fields::TENANT_ID),
                    )
                    .filter(Filter::eq(fields::NODE_DID, owner))
                    .filter(Filter::eq(fields::CALLBACK_ID, id))
                    .render()
                };
                let response = txn.run(&rendered).await?;
                for row in response["data"]["CallbackBinding"]
                    .as_array()
                    .context("Callback consumers omitted bindings")?
                {
                    if row_tenant_id(row) != tenant_id {
                        continue;
                    }
                    let binding = row["binding_id"]
                        .as_str()
                        .context("Callback consumer lacks binding ID")?;
                    callbacks.insert(
                        (owner.to_owned(), tenant_id.to_owned(), binding.to_owned()),
                        observe_callback(txn, owner, tenant_id, binding).await?,
                    );
                }
            }
            Collection::Task => {
                let before =
                    read_record_scoped(txn, Collection::Task, owner, tenant_id, id).await?;
                let changed = before
                    .as_ref()
                    .is_none_or(|(_, value)| value["agent_did"] != document.update["agent_did"]);
                if changed {
                    let rendered = {
                        use gents_protocol::document_query::{
                            fields::trigger as fields, Filter, Query, Selection,
                        };
                        Query::select(
                            Selection::new()
                                .field(fields::TRIGGER_ID)
                                .field(fields::TENANT_ID),
                        )
                        .filter(Filter::eq(fields::NODE_DID, owner))
                        .filter(Filter::eq(fields::TASK_ID, id))
                        .render()
                    };
                    let response = txn.run(&rendered).await?;
                    for row in response["data"]["Trigger"]
                        .as_array()
                        .context("Task consumers omitted Trigger rows")?
                    {
                        if row_tenant_id(row) != tenant_id {
                            continue;
                        }
                        let trigger_id = row["trigger_id"]
                            .as_str()
                            .context("Task consumer lacks Trigger ID")?;
                        triggers.insert((
                            owner.to_owned(),
                            tenant_id.to_owned(),
                            trigger_id.to_owned(),
                        ));
                    }
                }
            }
            Collection::EventSource => {
                let before =
                    read_record_scoped(txn, Collection::EventSource, owner, tenant_id, id).await?;
                let changed = before.as_ref().is_none_or(|(_, value)| {
                    value["source_collection"] != document.update["source_collection"]
                });
                if changed {
                    let rendered = {
                        use gents_protocol::document_query::{
                            fields::{callback_binding, trigger},
                            Filter, Query, QuerySet, Selection,
                        };
                        QuerySet::new()
                            .plain(
                                &Query::select(
                                    Selection::new()
                                        .field(trigger::TRIGGER_ID)
                                        .field(trigger::TENANT_ID)
                                        .field(trigger::SOURCE),
                                )
                                .filter(Filter::eq(trigger::NODE_DID, owner)),
                            )
                            .plain(
                                &Query::select(
                                    Selection::new()
                                        .field(callback_binding::BINDING_ID)
                                        .field(callback_binding::TENANT_ID),
                                )
                                .filter(Filter::eq(callback_binding::NODE_DID, owner))
                                .filter(Filter::eq(callback_binding::EVENT_SOURCE_ID, id)),
                            )
                            .render()
                    };
                    let response = txn.run(&rendered).await?;
                    for row in response["data"]["Trigger"]
                        .as_array()
                        .context("EventSource Trigger consumers omitted rows")?
                    {
                        if row_tenant_id(row) == tenant_id
                            && row["source"]["kind"] == "event"
                            && row["source"]["event_source_id"] == id
                        {
                            triggers.insert((
                                owner.to_owned(),
                                tenant_id.to_owned(),
                                row["trigger_id"]
                                    .as_str()
                                    .context("source consumer lacks Trigger ID")?
                                    .to_owned(),
                            ));
                        }
                    }
                    for row in response["data"]["CallbackBinding"]
                        .as_array()
                        .context("EventSource callback consumers omitted rows")?
                    {
                        if row_tenant_id(row) != tenant_id {
                            continue;
                        }
                        let binding = row["binding_id"]
                            .as_str()
                            .context("source consumer lacks CallbackBinding ID")?;
                        callbacks.insert(
                            (owner.to_owned(), tenant_id.to_owned(), binding.to_owned()),
                            observe_callback(txn, owner, tenant_id, binding).await?,
                        );
                    }
                }
            }
            _ => {}
        }
    }
    for (collection, owner, id) in plan.removals() {
        match collection {
            Collection::Trigger => {
                let tenant_id = read_record(txn, Collection::Trigger, owner, id)
                    .await?
                    .map(|(_, value)| row_tenant_id(&value).to_owned())
                    .unwrap_or_default();
                triggers.insert((owner.clone(), tenant_id, id.clone()));
            }
            Collection::CallbackBinding => {
                let tenant_id = read_record(txn, Collection::CallbackBinding, owner, id)
                    .await?
                    .map(|(_, value)| row_tenant_id(&value).to_owned())
                    .unwrap_or_default();
                let observed = observe_callback(txn, owner, &tenant_id, id).await?;
                callbacks.insert((owner.clone(), tenant_id, id.clone()), observed);
            }
            _ => {}
        }
    }
    let mut captured = BTreeMap::new();
    for (owner, tenant_id, id) in triggers {
        let prior = observe(txn, &owner, &tenant_id, &id).await?;
        captured.insert((owner, tenant_id, id), prior);
    }
    Ok(Capture {
        triggers: captured,
        callbacks,
    })
}

async fn rebind_cursor(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &gents_protocol::event_delivery::EventConsumer,
    before: Option<&Selection>,
    after: Option<&Selection>,
) -> Result<()> {
    let old = before.and_then(|selection| {
        selection
            .collection
            .as_deref()
            .map(|collection| (selection.agent.as_str(), collection))
    });
    let new = after.and_then(|selection| {
        selection
            .collection
            .as_deref()
            .map(|collection| (selection.agent.as_str(), collection))
    });
    if old == new {
        return Ok(());
    }
    if let Some((agent, collection)) = old {
        if let Some(cursor_doc_id) =
            crate::event_source_cursor::admitted_doc_id_for_source(txn, owner, consumer, collection)
                .await?
        {
            txn.request_owner_staged(
                &gents_protocol::owner_staged::OwnerStagedChange::EventCursorWriter {
                    cursor_doc_id,
                    agent_did: identity::Did::new(agent)?.to_string(),
                },
                false,
            )
            .await?;
        }
    }
    if let Some((agent, collection)) = new {
        if let Some(cursor_doc_id) =
            crate::event_source_cursor::admitted_doc_id_for_source(txn, owner, consumer, collection)
                .await?
        {
            txn.request_owner_staged(
                &gents_protocol::owner_staged::OwnerStagedChange::EventCursorWriter {
                    cursor_doc_id,
                    agent_did: identity::Did::new(agent)?.to_string(),
                },
                true,
            )
            .await?;
        }
    }
    Ok(())
}

pub(crate) async fn grant_changes(txn: &ConfigApplyTxn<'_>, captured: Capture) -> Result<()> {
    for ((owner, tenant_id, id), prior) in captured.triggers {
        let scoped_trigger_id = scoped_automation_key(&tenant_id, &id);
        let current = observe(txn, &owner, &tenant_id, &id).await?;
        let Some(current) = current else {
            rebind_cursor(
                txn,
                &owner,
                &gents_protocol::event_delivery::EventConsumer::Trigger {
                    trigger_id: scoped_trigger_id,
                },
                prior.as_ref().and_then(|trigger| trigger.selected.as_ref()),
                None,
            )
            .await?;
            continue;
        };
        if prior.is_none() {
            txn.add_actor_relationship(
                "Trigger",
                &current.doc_id,
                "writer",
                &identity::Did::new(&owner)?,
            )
            .await?;
        }
        let prior_selection = prior.as_ref().and_then(|trigger| trigger.selected.as_ref());
        rebind_cursor(
            txn,
            &owner,
            &gents_protocol::event_delivery::EventConsumer::Trigger {
                trigger_id: scoped_trigger_id,
            },
            prior_selection,
            current.selected.as_ref(),
        )
        .await?;
        let Some(selected) = current.selected.as_ref() else {
            if let Some(before) = prior_selection {
                txn.change_configuration_reader(
                    gents_protocol::owner_staged::SelectedConfiguration::Trigger,
                    &current.doc_id,
                    &identity::Did::new(&before.agent)?,
                    false,
                )
                .await?;
            }
            continue;
        };
        let agent_changed = prior_selection.is_none_or(|before| before.agent != selected.agent);
        if agent_changed {
            if let Some(before) = prior_selection {
                txn.change_configuration_reader(
                    gents_protocol::owner_staged::SelectedConfiguration::Trigger,
                    &current.doc_id,
                    &identity::Did::new(&before.agent)?,
                    false,
                )
                .await?;
            }
            txn.change_configuration_reader(
                gents_protocol::owner_staged::SelectedConfiguration::Trigger,
                &current.doc_id,
                &identity::Did::new(&selected.agent)?,
                true,
            )
            .await?;
        }
        if let Some(source_id) = &selected.source {
            let source_changed = prior_selection.is_none_or(|before| {
                before.source.as_ref() != Some(source_id)
                    || (before.collection.is_none() && selected.collection.is_some())
            });
            if agent_changed || source_changed {
                let (source_doc, _) =
                    read_record_scoped(txn, Collection::EventSource, &owner, &tenant_id, source_id)
                        .await?
                        .context("selected EventSource is unavailable")?;
                txn.change_configuration_reader(
                    gents_protocol::owner_staged::SelectedConfiguration::EventSource,
                    &source_doc,
                    &identity::Did::new(&selected.agent)?,
                    true,
                )
                .await
                .with_context(|| {
                    format!(
                        "granting reader access on EventSource {source_id:?} to selected agent {} (if another actor owns {source_id:?}, ask its owner to grant reader access, or create an EventSource you own with the same source_collection/filter and reference it instead)",
                        selected.agent
                    )
                })?;
            }
        }
    }
    for ((owner, tenant_id, id), prior) in captured.callbacks {
        let scoped_binding_id = scoped_automation_key(&tenant_id, &id);
        let Some(selected) = observe_callback(txn, &owner, &tenant_id, &id).await? else {
            rebind_cursor(
                txn,
                &owner,
                &gents_protocol::event_delivery::EventConsumer::CallbackBinding {
                    binding_id: scoped_binding_id,
                },
                prior.as_ref(),
                None,
            )
            .await?;
            continue;
        };
        rebind_cursor(
            txn,
            &owner,
            &gents_protocol::event_delivery::EventConsumer::CallbackBinding {
                binding_id: scoped_binding_id,
            },
            prior.as_ref(),
            Some(&selected),
        )
        .await?;
        let selection_changed = prior.as_ref().is_none_or(|before| {
            before.agent != selected.agent
                || before.source != selected.source
                || (before.collection.is_none() && selected.collection.is_some())
        });
        if selection_changed {
            let source = selected
                .source
                .as_deref()
                .context("callback EventSource is missing")?;
            let (source_doc, _) =
                read_record_scoped(txn, Collection::EventSource, &owner, &tenant_id, source)
                    .await?
                    .context("callback EventSource is unavailable")?;
            txn.change_configuration_reader(
                gents_protocol::owner_staged::SelectedConfiguration::EventSource,
                &source_doc,
                &identity::Did::new(&selected.agent)?,
                true,
            )
            .await?;
        }
        let actor_changed = prior
            .as_ref()
            .is_none_or(|before| before.agent != selected.agent);
        let callback_changed = prior
            .as_ref()
            .is_none_or(|before| before.callback != selected.callback);
        let bound = |collection: Collection| {
            gents_protocol::schemas::IDENTITY_POLICY_BINDINGS
                .iter()
                .any(|(name, resource)| {
                    *name == collection.graphql_type() && *resource == "configuration"
                })
        };
        if prior.is_some() && actor_changed && bound(Collection::CallbackBinding) {
            let (binding_doc, _) =
                read_record_scoped(txn, Collection::CallbackBinding, &owner, &tenant_id, &id)
                    .await?
                    .context("selected CallbackBinding is unavailable")?;
            if let Some(before) = prior.as_ref() {
                txn.change_configuration_reader(
                    gents_protocol::owner_staged::SelectedConfiguration::CallbackBinding,
                    &binding_doc,
                    &identity::Did::new(&before.agent)?,
                    false,
                )
                .await?;
            }
            txn.change_configuration_reader(
                gents_protocol::owner_staged::SelectedConfiguration::CallbackBinding,
                &binding_doc,
                &identity::Did::new(&selected.agent)?,
                true,
            )
            .await?;
        }
        if prior.is_some() && (actor_changed || callback_changed) && bound(Collection::Callback) {
            let callback_id = selected
                .callback
                .as_deref()
                .context("selected Callback is missing")?;
            let (callback_doc, _) =
                read_record_scoped(txn, Collection::Callback, &owner, &tenant_id, callback_id)
                    .await?
                    .context("selected Callback is unavailable")?;
            txn.change_configuration_reader(
                gents_protocol::owner_staged::SelectedConfiguration::Callback,
                &callback_doc,
                &identity::Did::new(&selected.agent)?,
                true,
            )
            .await?;
        }
        let module_changed = prior
            .as_ref()
            .is_none_or(|before| before.module != selected.module);
        if (actor_changed || callback_changed || module_changed)
            && bound(Collection::CallbackModule)
        {
            if let Some(module_id) = selected.module.as_deref() {
                let (module_doc, _) = read_record_scoped(
                    txn,
                    Collection::CallbackModule,
                    &owner,
                    &tenant_id,
                    module_id,
                )
                .await?
                .context("selected CallbackModule is unavailable")?;
                txn.change_configuration_reader(
                    gents_protocol::owner_staged::SelectedConfiguration::CallbackModule,
                    &module_doc,
                    &identity::Did::new(&selected.agent)?,
                    true,
                )
                .await?;
            }
        }
    }
    Ok(())
}
