use super::DocumentRuntimeView;
use gents_automation::triggers::runtime_snapshot::UnavailableAgent;
use gents_documents::automation::{
    resolved_task_from, EventTriggerFireMode, ResolvedAutomation, ResolvedEventTrigger,
    ResolvedSchedule, ResolvedTask,
};
use gents_documents::ConcurrencyMode;
use gents_protocol::trigger_delivery::scoped_automation_key;
use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};

pub(super) fn resolve_automation(
    view: &DocumentRuntimeView,
    unavailable_agents: &RapidHashMap<String, UnavailableAgent>,
) -> ResolvedAutomation {
    let tasks = resolve_tasks(view, unavailable_agents);
    let mut schedules = RapidHashMap::new();
    let mut unavailable_schedules = RapidHashSet::new();
    let mut event_triggers = RapidHashMap::new();
    let mut unavailable_event_triggers = RapidHashSet::new();
    let mut unavailable_triggers = RapidHashSet::new();

    let mut trigger_tasks: RapidHashMap<String, ResolvedTask> = RapidHashMap::new();
    for trigger_record in view.triggers.values() {
        let trigger = &trigger_record.value;
        let trigger_tenant = trigger_record.tenant_id.as_str();
        let trigger_key = scoped_automation_key(trigger_tenant, &trigger.trigger_id);

        if !trigger.enabled {
            unavailable_triggers.insert(trigger_key);
            continue;
        }

        let task_id = trigger.task_id.as_str();
        if task_id.is_empty() {
            unavailable_triggers.insert(trigger_key);
            continue;
        }
        let Some(task_record) = view.tasks.get_for_tenant(trigger_tenant, task_id) else {
            unavailable_triggers.insert(trigger_key);
            continue;
        };
        let task = &task_record.value;
        if !task.enabled {
            unavailable_triggers.insert(trigger_key);
            continue;
        }
        if !trigger_tenant.is_empty() && (task.command.is_some() || !task.hooks.is_empty()) {
            unavailable_triggers.insert(trigger_key);
            continue;
        }
        if task.command.is_some() {
            // The Node runs a command Task from its schedule; an event source
            // reads documents as the Task's Agent, and a command Task has none.
            if matches!(trigger.source, gents_documents::TriggerSource::Event { .. }) {
                unavailable_triggers.insert(trigger_key);
            } else {
                trigger_tasks.insert(trigger_key, resolved_task_from(task));
            }
            continue;
        }
        let agent_did = task.agent_did.as_str();
        let Some(behavior_record) = view.agents.get(agent_did) else {
            unavailable_triggers.insert(trigger_key);
            continue;
        };
        if behavior_record.tenant_id != trigger_tenant {
            unavailable_triggers.insert(trigger_key);
            continue;
        }
        if !behavior_record.value.enabled {
            unavailable_triggers.insert(trigger_key);
            continue;
        }
        if unavailable_agents.contains_key(agent_did) {
            unavailable_triggers.insert(trigger_key);
            continue;
        }
        trigger_tasks.insert(trigger_key, resolved_task_from(task));
    }

    for trigger_record in view.triggers.values() {
        let trigger = &trigger_record.value;
        let trigger_tenant = trigger_record.tenant_id.as_str();
        let trigger_key = scoped_automation_key(trigger_tenant, &trigger.trigger_id);
        if unavailable_triggers.contains(&trigger_key) {
            match &trigger.source {
                gents_documents::TriggerSource::Schedule { .. } => {
                    unavailable_schedules.insert(trigger_key);
                }
                gents_documents::TriggerSource::Event { .. } => {
                    unavailable_event_triggers.insert(trigger_key);
                }
            }
            continue;
        }
        let Some(task) = trigger_tasks.get(&trigger_key) else {
            continue;
        };

        let concurrency = trigger.concurrency.unwrap_or_default();

        match &trigger.source {
            gents_documents::TriggerSource::Schedule { schedule_id } => {
                match resolve_schedule_trigger(
                    view,
                    trigger_tenant,
                    schedule_id,
                    &trigger_record.doc_id,
                    &trigger_key,
                    concurrency,
                    task.clone(),
                ) {
                    Some(schedule) => {
                        schedules.insert(trigger_key.clone(), schedule);
                    }
                    None => {
                        unavailable_schedules.insert(trigger_key.clone());
                    }
                }
            }
            gents_documents::TriggerSource::Event { event_source_id } => {
                match resolve_event_trigger(
                    view,
                    trigger_tenant,
                    event_source_id,
                    &trigger_record.doc_id,
                    &trigger_key,
                    concurrency,
                    task.clone(),
                ) {
                    Some(event_trigger) => {
                        event_triggers.insert(trigger_key.clone(), event_trigger);
                    }
                    None => {
                        unavailable_event_triggers.insert(trigger_key.clone());
                    }
                }
            }
        }
        let create_session = trigger.create_session.unwrap_or(false);
        let budget = trigger.effective_max_fires_per_hour();
        if let Some(schedule) = schedules.get_mut(&trigger_key) {
            schedule.session_id_template = trigger.session_id_template.clone();
            schedule.create_session = create_session;
            schedule.max_fires_per_hour = budget;
        }
        if let Some(event) = event_triggers.get_mut(&trigger_key) {
            event.session_id_template = trigger.session_id_template.clone();
            event.create_session = create_session;
            event.max_fires_per_hour = budget;
        }
    }

    ResolvedAutomation {
        tasks,
        schedules,
        unavailable_schedules,
        event_triggers,
        unavailable_event_triggers,
    }
}

fn resolve_tasks(
    view: &DocumentRuntimeView,
    unavailable_agents: &RapidHashMap<String, UnavailableAgent>,
) -> RapidHashMap<String, ResolvedTask> {
    let mut active_tasks = RapidHashMap::new();

    for ((task_tenant, task_id), task_record) in view.tasks.iter() {
        let task = &task_record.value;

        if !task.enabled {
            continue;
        }

        if !task_tenant.is_empty() && (task.command.is_some() || !task.hooks.is_empty()) {
            continue;
        }

        if task.command.is_some() {
            active_tasks.insert(
                scoped_automation_key(task_tenant, task_id),
                resolved_task_from(task),
            );
            continue;
        }

        if task.agent_did.trim().is_empty() {
            continue;
        }

        let behavior_record = match view.agents.get(&task.agent_did) {
            Some(record) => record,
            None => continue,
        };
        if behavior_record.tenant_id != *task_tenant {
            continue;
        }
        if !behavior_record.value.enabled {
            continue;
        }
        if unavailable_agents.contains_key(&task.agent_did) {
            continue;
        }

        active_tasks.insert(
            scoped_automation_key(task_tenant, task_id),
            resolved_task_from(task),
        );
    }

    active_tasks
}

fn resolve_schedule_trigger(
    view: &DocumentRuntimeView,
    tenant_id: &str,
    schedule_id: &str,
    trigger_doc_id: &str,
    trigger_id: &str,
    concurrency: ConcurrencyMode,
    task: ResolvedTask,
) -> Option<ResolvedSchedule> {
    let Some(schedule_record) = view.schedules.get_for_tenant(tenant_id, schedule_id) else {
        tracing::warn!(
            trigger_id = %trigger_id,
            schedule_id = %schedule_id,
            "schedule quarantined: referenced schedule document is missing",
        );
        return None;
    };
    let schedule = &schedule_record.value;

    if let Err(error) = schedule.cadence.validate() {
        tracing::warn!(
            trigger_id = %trigger_id,
            schedule_id = %schedule_id,
            %error,
            "schedule quarantined: invalid cadence",
        );
        return None;
    }

    if task_template_references_group(&task.prompt_template) {
        tracing::warn!(
            trigger_id = %trigger_id,
            schedule_id = %schedule_id,
            "schedule quarantined: group.* template scope is only available to \
             per_group event triggers",
        );
        return None;
    }

    Some(ResolvedSchedule {
        session_id_template: None,
        create_session: false,
        max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
        trigger_doc_id: trigger_doc_id.to_string(),
        schedule_doc_id: schedule_record.doc_id.clone(),
        schedule_id: schedule.schedule_id.clone(),
        task,
        cadence: schedule.cadence.clone(),
        concurrency,
    })
}

fn resolve_event_trigger(
    view: &DocumentRuntimeView,
    tenant_id: &str,
    event_source_id: &str,
    trigger_doc_id: &str,
    trigger_id: &str,
    concurrency: ConcurrencyMode,
    task: ResolvedTask,
) -> Option<ResolvedEventTrigger> {
    let Some(source_record) = view
        .event_sources
        .get_for_tenant(tenant_id, event_source_id)
    else {
        tracing::warn!(
            trigger_id = %trigger_id,
            event_source_id = %event_source_id,
            "event trigger quarantined: referenced event source is missing",
        );
        return None;
    };
    let source = &source_record.value;
    let task_record = view.tasks.get_for_tenant(tenant_id, &task.task_id)?;

    let source_collection = source.source_collection.clone();
    let event_kind = source
        .event_kind
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("created")
        .to_string();
    if let Err(error) = source.validate() {
        tracing::warn!(trigger_id = %trigger_id, %error,
            "event trigger quarantined: invalid event source configuration");
        return None;
    }
    let correlation_field = source
        .correlation_field
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned);
    let group = source.group.as_ref();
    let fire_mode = if group.is_some() {
        EventTriggerFireMode::PerGroup
    } else {
        EventTriggerFireMode::PerDocument
    };
    if fire_mode != EventTriggerFireMode::PerGroup
        && task_template_references_group(&task.prompt_template)
    {
        tracing::warn!(
            trigger_id = %trigger_id,
            "event trigger quarantined: group.* template scope requires per_group mode",
        );
        return None;
    }
    let (expected_count, expected_count_field, group_timeout_secs, group_min_count) =
        source.group_projection();

    Some(ResolvedEventTrigger {
        event_source_id: event_source_id.to_owned(),
        event_source_doc_id: source_record.doc_id.clone(),
        task_doc_id: task_record.doc_id.clone(),
        session_id_template: None,
        create_session: false,
        max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
        trigger_doc_id: trigger_doc_id.to_string(),
        trigger_id: trigger_id.to_string(),
        task,
        source_collection,
        event_kind,
        filter: source.filter.clone(),
        concurrency,
        fire_mode,
        correlation_field,
        expected_count,
        expected_count_field,
        group_timeout_secs,
        group_min_count,
        workspace_authority: source
            .workspace_authority
            .as_ref()
            .map(|authority| authority.as_str().to_string()),
    })
}

fn task_template_references_group(template: &str) -> bool {
    gents_documents::template::parse_template_for_validation(template).is_ok_and(|refs| {
        refs.iter()
            .any(|reference| reference.root() == Some("group"))
    })
}
