use crate::event_source_cursor::{self, CursorJournal};
use crate::{
    document_identity, read_desired_state_record_in_txn as read_record, DesiredStateApplyPlan,
};
use anyhow::{Context, Result};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigApplyTxn;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, PartialEq, Eq)]
struct JournalSelection {
    collection: String,
    kind: CursorJournal,
}

#[derive(Clone, PartialEq, Eq)]
struct Selection {
    agent: String,
    source: Option<String>,
    journal: Option<JournalSelection>,
    callback: Option<String>,
    module: Option<String>,
}

pub(crate) struct ObservedTrigger {
    doc_id: String,
    selected: Option<Selection>,
}

pub(crate) struct Capture {
    triggers: BTreeMap<(String, String), Option<ObservedTrigger>>,
    callbacks: BTreeMap<(String, String), Option<Selection>>,
}

async fn source_journal(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    id: &str,
) -> Result<Option<JournalSelection>> {
    let Some((_, value)) = read_record(txn, Collection::EventSource, owner, id).await? else {
        return Ok(None);
    };
    let Some(collection) = value["source_collection"].as_str() else {
        return Ok(None);
    };
    let kind = CursorJournal::from_event_kind(value["event_kind"].as_str())?;
    Ok(Some(JournalSelection {
        collection: collection.to_owned(),
        kind,
    }))
}

async fn observe_callback(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    id: &str,
) -> Result<Option<Selection>> {
    let Some((_, value)) = read_record(txn, Collection::CallbackBinding, owner, id).await? else {
        return Ok(None);
    };
    let binding: crate::CallbackBinding = serde_json::from_value(value)?;
    let journal = source_journal(txn, owner, &binding.event_source_id).await?;
    let module = match read_record(txn, Collection::Callback, owner, &binding.callback_id).await? {
        Some((_, value)) => {
            let callback: crate::Callback = serde_json::from_value(value)?;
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
        journal,
        callback: Some(binding.callback_id),
        module,
    }))
}

async fn observe(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    id: &str,
) -> Result<Option<ObservedTrigger>> {
    let Some((doc_id, value)) = read_record(txn, Collection::Trigger, owner, id).await? else {
        return Ok(None);
    };
    let trigger: crate::Trigger = serde_json::from_value(value)?;
    let selected = match read_record(txn, Collection::Task, owner, &trigger.task_id).await? {
        // A command Task has no Agent to read an event source as.
        Some((_, task))
            if task
                .get("command")
                .is_some_and(|command| !command.is_null()) =>
        {
            None
        }
        Some((_, task)) => {
            let task: crate::Task = serde_json::from_value(task)?;
            let source = match trigger.source {
                crate::TriggerSource::Event { event_source_id } => Some(event_source_id),
                crate::TriggerSource::Schedule { .. } => None,
            };
            let journal = match source.as_deref() {
                Some(id) => source_journal(txn, owner, id).await?,
                None => None,
            };
            Some(Selection {
                agent: task.agent_did,
                source,
                journal,
                callback: None,
                module: None,
            })
        }
        None => None,
    };
    Ok(Some(ObservedTrigger { doc_id, selected }))
}

pub(crate) async fn capture(
    txn: &ConfigApplyTxn<'_>,
    plan: &DesiredStateApplyPlan,
) -> Result<Capture> {
    let mut triggers = BTreeSet::new();
    let mut callbacks = BTreeMap::new();
    for document in plan.documents() {
        let (owner, id) = document_identity(document.collection, &document.add)?;
        match document.collection {
            Collection::Trigger => {
                triggers.insert((owner.to_owned(), id.to_owned()));
            }
            Collection::CallbackBinding => {
                callbacks.insert(
                    (owner.to_owned(), id.to_owned()),
                    observe_callback(txn, owner, id).await?,
                );
            }
            Collection::Callback => {
                let rendered = {
                    use gents_protocol::document_query::{
                        fields::callback_binding as fields, Filter, Query, Selection,
                    };
                    Query::select(Selection::new().field(fields::BINDING_ID))
                        .filter(Filter::eq(fields::NODE_DID, owner))
                        .filter(Filter::eq(fields::CALLBACK_ID, id))
                        .render()
                };
                let response = txn.run(&rendered).await?;
                for row in response["data"]["CallbackBinding"]
                    .as_array()
                    .context("Callback consumers omitted bindings")?
                {
                    let binding = row["binding_id"]
                        .as_str()
                        .context("Callback consumer lacks binding ID")?;
                    callbacks.insert(
                        (owner.to_owned(), binding.to_owned()),
                        observe_callback(txn, owner, binding).await?,
                    );
                }
            }
            Collection::Task => {
                let before = read_record(txn, Collection::Task, owner, id).await?;
                let changed = before
                    .as_ref()
                    .is_none_or(|(_, value)| value["agent_did"] != document.update["agent_did"]);
                if changed {
                    let rendered = {
                        use gents_protocol::document_query::{
                            fields::trigger as fields, Filter, Query, Selection,
                        };
                        Query::select(Selection::new().field(fields::TRIGGER_ID))
                            .filter(Filter::eq(fields::NODE_DID, owner))
                            .filter(Filter::eq(fields::TASK_ID, id))
                            .render()
                    };
                    let response = txn.run(&rendered).await?;
                    for row in response["data"]["Trigger"]
                        .as_array()
                        .context("Task consumers omitted Trigger rows")?
                    {
                        let trigger_id = row["trigger_id"]
                            .as_str()
                            .context("Task consumer lacks Trigger ID")?;
                        triggers.insert((owner.to_owned(), trigger_id.to_owned()));
                    }
                }
            }
            Collection::EventSource => {
                let before = read_record(txn, Collection::EventSource, owner, id).await?;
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
                                        .field(trigger::SOURCE),
                                )
                                .filter(Filter::eq(trigger::NODE_DID, owner)),
                            )
                            .plain(
                                &Query::select(
                                    Selection::new().field(callback_binding::BINDING_ID),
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
                        if row["source"]["kind"] == "event"
                            && row["source"]["event_source_id"] == id
                        {
                            triggers.insert((
                                owner.to_owned(),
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
                        let binding = row["binding_id"]
                            .as_str()
                            .context("source consumer lacks CallbackBinding ID")?;
                        callbacks.insert(
                            (owner.to_owned(), binding.to_owned()),
                            observe_callback(txn, owner, binding).await?,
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
                triggers.insert((owner.clone(), id.clone()));
            }
            Collection::CallbackBinding => {
                callbacks.insert(
                    (owner.clone(), id.clone()),
                    observe_callback(txn, owner, id).await?,
                );
            }
            _ => {}
        }
    }
    let mut captured = BTreeMap::new();
    for (owner, id) in triggers {
        let prior = observe(txn, &owner, &id).await?;
        captured.insert((owner, id), prior);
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
            .journal
            .as_ref()
            .map(|journal| (selection.agent.as_str(), journal))
    });
    let new = after.and_then(|selection| {
        selection
            .journal
            .as_ref()
            .map(|journal| (selection.agent.as_str(), journal))
    });
    if old == new {
        return Ok(());
    }
    if let Some((agent, journal)) = old {
        if let Some(cursor) = event_source_cursor::load_for_journal(
            txn,
            owner,
            consumer,
            &journal.collection,
            journal.kind,
        )
        .await?
        {
            txn.request_owner_staged(
                &gents_protocol::owner_staged::OwnerStagedChange::EventCursorWriter {
                    cursor_doc_id: cursor.doc_id.clone(),
                    agent_did: identity::Did::new(agent)?.to_string(),
                },
                false,
            )
            .await?;
        }
    }
    if let Some((agent, journal)) = new {
        if let Some(cursor) = event_source_cursor::load_for_journal(
            txn,
            owner,
            consumer,
            &journal.collection,
            journal.kind,
        )
        .await?
        {
            txn.request_owner_staged(
                &gents_protocol::owner_staged::OwnerStagedChange::EventCursorWriter {
                    cursor_doc_id: cursor.doc_id.clone(),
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
    for ((owner, id), prior) in captured.triggers {
        let current = observe(txn, &owner, &id).await?;
        let Some(current) = current else {
            rebind_cursor(
                txn,
                &owner,
                &gents_protocol::event_delivery::EventConsumer::Trigger { trigger_id: id },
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
                trigger_id: id.clone(),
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
                    || (before.journal.is_none() && selected.journal.is_some())
            });
            if agent_changed || source_changed {
                let (source_doc, _) = read_record(txn, Collection::EventSource, &owner, source_id)
                    .await?
                    .context("selected EventSource is unavailable")?;
                txn.change_configuration_reader(
                    gents_protocol::owner_staged::SelectedConfiguration::EventSource,
                    &source_doc,
                    &identity::Did::new(&selected.agent)?,
                    true,
                )
                .await?;
            }
        }
    }
    for ((owner, id), prior) in captured.callbacks {
        let Some(selected) = observe_callback(txn, &owner, &id).await? else {
            rebind_cursor(
                txn,
                &owner,
                &gents_protocol::event_delivery::EventConsumer::CallbackBinding { binding_id: id },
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
                binding_id: id.clone(),
            },
            prior.as_ref(),
            Some(&selected),
        )
        .await?;
        let selection_changed = prior.as_ref().is_none_or(|before| {
            before.agent != selected.agent
                || before.source != selected.source
                || (before.journal.is_none() && selected.journal.is_some())
        });
        if selection_changed {
            let source = selected
                .source
                .as_deref()
                .context("callback EventSource is missing")?;
            let (source_doc, _) = read_record(txn, Collection::EventSource, &owner, source)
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
            let (binding_doc, _) = read_record(txn, Collection::CallbackBinding, &owner, &id)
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
            let (callback_doc, _) = read_record(txn, Collection::Callback, &owner, callback_id)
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
                let (module_doc, _) =
                    read_record(txn, Collection::CallbackModule, &owner, module_id)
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
