use std::collections::BTreeSet;

use super::partial_read::{load_partial_read_on, PartialRead};
use super::*;
use gents_documents::views::agents::AgentList;
use gents_documents::views::config::{
    AgentContextList, AgentTargetList, CompactionConfigList, DatastoreToolSurfaceList,
    DefaultAgentSelectionList, NodeList, SkillList, ToolsList,
};
use gents_documents::views::tasks::{EventSourceList, ScheduleList, TaskList, TriggerList};
use gents_inference::views::backends::{BackendList, ObservationList};
use gents_inference::views::profiles::ProfileList;
use gents_inference::views::settings::{ExecutionList, SamplingList};
use gents_protocol::document_query::QuerySet;
use gents_protocol::views::View;
use gents_store::config_client::ConfigAccess;
use gents_store::views::runtime::{NodeReadinessList, NodeRuntimeList};
use gents_store::views::ViewError;

/// One self-contained root of the node snapshot: the view the snapshot reads
/// for it, the rows it fills and how a reload of it replaces them. The full
/// snapshot and a collection reload both read the root through this one
/// definition, so a collection reload shows exactly the rows a full load would.
pub(super) trait Root {
    type View<'n>: View;

    fn view(node_did: &str) -> Self::View<'_>;

    fn store<'n>(
        rows: Vec<<Self::View<'n> as View>::Row>,
        into: &mut ClientStoreRows,
    ) -> Result<()>;

    fn take(from: &mut ClientStoreRows, into: &mut ClientStoreRows);
}

pub(super) fn decode_view_root<V>(
    view: &V,
    response: &serde_json::Value,
    root: &str,
) -> std::result::Result<Vec<V::Row>, ViewError>
where
    V: View,
{
    let collection = <V::Collection as gents_protocol::document_query::Collection>::NAME;
    let data = response.get("data").unwrap_or(response);
    if !data.is_object() {
        return Err(ViewError::InvalidResponse);
    }
    let value = match data.get(root) {
        None | Some(serde_json::Value::Null) => return Ok(view.finish(Vec::new())),
        Some(value @ serde_json::Value::Array(_)) => value.clone(),
        Some(_) => {
            return Err(ViewError::Decode {
                collection,
                source: <serde_json::Error as serde::de::Error>::custom("expected view rows"),
            });
        }
    };
    let rows = view
        .decode_rows(value)
        .map_err(|source| ViewError::Decode { collection, source })?;
    Ok(view.finish(rows))
}

macro_rules! collection_roots {
    ($lt:lifetime; $($root:ident($collection:pat) => $field:ident: $view:ty =
        |$node:ident| $make:expr, |$row:ident| $map:expr;)+
     @extra $($extra_root:ident($extra_collection:pat) => $extra_view:ty =
        |$extra_node:ident| $extra_make:expr,
        store($extra_rows:ident, $extra_into:ident) $extra_store:block,
        take($extra_from:ident, $extra_take_into:ident) $extra_take:block;)*) => {
        /// A configuration collection whose node snapshot root is one
        /// self-contained view (`ObserverResync.Change.collection`): its rows
        /// depend on no other root and no other root's follow-up read depends
        /// on them, so a change to it re-reads that root alone.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum CollectionRoot {
            $($root,)+
            $($extra_root,)*
        }

        pub(super) mod root {
            use super::*;

            $(
                pub(in crate::client_projection::query) struct $root;

                impl Root for $root {
                    type View<$lt> = $view;

                    fn view($node: &str) -> Self::View<'_> {
                        $make
                    }

                    fn store<$lt>(
                        rows: Vec<<Self::View<$lt> as View>::Row>,
                        into: &mut ClientStoreRows,
                    ) -> Result<()> {
                        into.$field = rows.into_iter().map(|$row| $map).collect::<Result<_>>()?;
                        Ok(())
                    }

                    fn take(from: &mut ClientStoreRows, into: &mut ClientStoreRows) {
                        into.$field = std::mem::take(&mut from.$field);
                    }
                }
            )+

            $(
                pub(in crate::client_projection::query) struct $extra_root;

                impl Root for $extra_root {
                    type View<$lt> = $extra_view;

                    fn view($extra_node: &str) -> Self::View<'_> {
                        $extra_make
                    }

                    fn store<$lt>(
                        $extra_rows: Vec<<Self::View<$lt> as View>::Row>,
                        $extra_into: &mut ClientStoreRows,
                    ) -> Result<()> $extra_store

                    fn take($extra_from: &mut ClientStoreRows, $extra_take_into: &mut ClientStoreRows) $extra_take
                }
            )*
        }

        impl CollectionRoot {
            /// The root a change to `collection` re-reads alone, if it has one.
            pub fn of(collection: &str) -> Option<Self> {
                match collection {
                    $($collection => Some(Self::$root),)+
                    $($extra_collection => Some(Self::$extra_root),)*
                    _ => None,
                }
            }

            pub(super) fn add_to_query_set(
                self,
                queries: QuerySet,
                index: usize,
                node_did: &str,
                reader_did: &str,
            ) -> QuerySet {
                match self {
                    $(Self::$root => queries.indexed(index, &<root::$root as Root>::view(node_did).query(reader_did)),)+
                    $(Self::$extra_root => queries.indexed(index, &<root::$extra_root as Root>::view(node_did).query(reader_did)),)*
                }
            }

            pub(super) fn decode_into(
                self,
                response: &serde_json::Value,
                index: usize,
                node_did: &str,
                reader_did: &str,
                into: &mut ClientStoreRows,
            ) -> std::result::Result<(), SnapshotReadError> {
                let alias = format!("view_{index}");
                match self {
                    $(Self::$root => {
                        let view = <root::$root as Root>::view(node_did);
                        let _ = reader_did;
                        let rows = decode_view_root(&view, response, &alias)
                            .map_err(anyhow::Error::from)?;
                        <root::$root as Root>::store(rows, into)?;
                        Ok(())
                    })+
                    $(Self::$extra_root => {
                        let view = <root::$extra_root as Root>::view(node_did);
                        let _ = reader_did;
                        let rows = decode_view_root(&view, response, &alias)
                            .map_err(anyhow::Error::from)?;
                        <root::$extra_root as Root>::store(rows, into)?;
                        Ok(())
                    })*
                }
            }

            fn take(self, from: &mut ClientStoreRows, into: &mut ClientStoreRows) {
                match self {
                    $(Self::$root => <root::$root as Root>::take(from, into),)+
                    $(Self::$extra_root => <root::$extra_root as Root>::take(from, into),)*
                }
            }
        }
    };
}

collection_roots! { 'n;
    DefaultAgentSelections(DEFAULT_AGENT_SELECTION_NAME) => default_agent_selections:
        DefaultAgentSelectionList = |node| DefaultAgentSelectionList::new(node),
        |row| Ok(row.document);
    Agents(AGENT_NAME) => agents: AgentList = |node| AgentList::new(node), |row| Ok(row.agent);
    Runtimes(NODE_RUNTIME_NAME) => runtimes: NodeRuntimeList<'n> =
        |node| NodeRuntimeList::new(node), |row| Ok(row);
    NodeReadiness(NODE_READINESS_NAME) => node_readiness: NodeReadinessList<'n> =
        |node| NodeReadinessList::new(node), |row| Ok(row);
    Goals(GOAL_NAME) => goals: gents_documents::views::automation::GoalRows =
        |node| gents_documents::views::automation::GoalRows::new(node), |row| Ok(row);
    Questions(QUESTION_NAME) => questions: gents_documents::views::automation::QuestionRows =
        |node| gents_documents::views::automation::QuestionRows::new(node).open().for_reader(),
        |row| Ok(row);
    QuestionAnswers(QUESTION_ANSWER_NAME) => question_answers:
        gents_documents::views::automation::QuestionAnswerRows =
        |node| gents_documents::views::automation::QuestionAnswerRows::for_node(node).for_reader(),
        |row| Ok(row);
    Tasks(TASK_NAME) => tasks: TaskList = |node| TaskList::new(node), |row| Ok(row.task);
    Schedules(SCHEDULE_NAME) => schedules: ScheduleList =
        |node| ScheduleList::new(node), |row| Ok(row.schedule);
    Skills(SKILL_NAME) => skills: SkillList = |node| SkillList::new(node), |row| Ok(row.document);
    Tools(TOOLS_NAME) => tools: ToolsList = |node| ToolsList::new(node), |row| Ok(row.document);
    Contexts("AgentContext") => contexts: AgentContextList =
        |node| AgentContextList::new(node), |row| Ok(row.document);
    Compactions("CompactionConfig") => compactions: CompactionConfigList =
        |node| CompactionConfigList::new(node), |row| Ok(row.document);
    InferenceBackends(INFERENCE_BACKEND_NAME) => inference_backends: BackendList =
        |node| BackendList::new(node),
        |row| row.metadata.into_backend().map_err(anyhow::Error::from);
    BackendObservations(INFERENCE_BACKEND_OBSERVATION_NAME) => backend_observations:
        ObservationList = |node| ObservationList::new(node), |row| Ok(row.observation);
    InferenceProfiles(INFERENCE_PROFILE_NAME) => inference_profiles: ProfileList =
        |node| ProfileList::new(node), |row| Ok(row.profile);
    InferenceSampling("InferenceSampling") => inference_sampling: SamplingList =
        |node| SamplingList::new(node), |row| Ok(row.settings);
    InferenceExecution("InferenceExecution") => inference_execution: ExecutionList =
        |node| ExecutionList::new(node), |row| Ok(row.settings);
    ToolServiceRegistries(TOOL_SERVICE_REGISTRY_NAME) => tool_service_registries:
        gents_documents::views::mcp::Services<'n> = |node| gents_documents::views::mcp::Services {
            node_did: node,
            service_id: None,
            enabled_only: false,
        },
        |row| Ok(row);
    EventSources("EventSource") => event_sources: EventSourceList =
        |node| EventSourceList::new(node), |row| Ok(row.event_source);
    AgentTargets(AGENT_TARGET_NAME) => agent_targets: AgentTargetList =
        |node| AgentTargetList::new(node), |row| Ok(row.document);
    DatastoreToolSurfaces("DatastoreToolSurface") => datastore_tool_surfaces:
        DatastoreToolSurfaceList = |node| DatastoreToolSurfaceList::new(node),
        |row| Ok(row.document);
    @extra
    Nodes(NODE_NAME) => NodeList =
        |node| NodeList::new(node),
        store(rows, into) {
            into.nodes = rows.into_iter().map(|row| row.document).collect();
            Ok(())
        },
        take(from, into) {
            into.nodes = std::mem::take(&mut from.nodes);
        };
    Triggers(TRIGGER_NAME) => TriggerList =
        |node| TriggerList::new(node),
        store(rows, into) {
            into.triggers.clear();
            into.trigger_observations.clear();
            into.schedule_observations.clear();
            for row in rows {
                let (trigger, observation, schedule) = row.into_parts();
                into.triggers.push(trigger);
                into.trigger_observations.push(observation);
                into.schedule_observations.push(schedule);
            }
            Ok(())
        },
        take(from, into) {
            into.triggers = std::mem::take(&mut from.triggers);
            into.trigger_observations = std::mem::take(&mut from.trigger_observations);
            into.schedule_observations = std::mem::take(&mut from.schedule_observations);
        };
}

/// The rows of `roots` alone, as the node snapshot reads them
/// (`ObserverResync.startCollections`).
pub async fn load_collection_roots_on(
    access: &ConfigAccess,
    node_did: &str,
    roots: &BTreeSet<CollectionRoot>,
) -> std::result::Result<ClientStore, SnapshotReadError> {
    load_partial_read_on(
        access,
        node_did,
        &PartialRead {
            roots: roots.clone(),
            ..Default::default()
        },
    )
    .await
}

/// `current` with the rows of `roots` replaced by `incoming`'s, every other
/// row kept.
pub fn replace_collection_roots(
    current: &ClientStore,
    roots: &BTreeSet<CollectionRoot>,
    incoming: ClientStore,
) -> ClientStore {
    let mut rows = current.to_rows();
    let mut incoming = incoming.to_rows();
    for root in roots {
        root.take(&mut incoming, &mut rows);
    }
    ClientStore::from_rows(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacing_a_root_keeps_every_other_row() {
        let observation = |backend: &str| {
            serde_json::from_value::<gents_documents::InferenceBackendObservation>(
                serde_json::json!({"backend_id": backend, "probe_status": null, "last_probe": null}),
            )
            .unwrap()
        };
        let session = serde_json::from_value(serde_json::json!({
            "node_did": "did:node", "session_id": "session", "agent_did": "agent",
            "created_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap();
        let current = ClientStore::from_rows(ClientStoreRows {
            sessions: vec![session],
            backend_observations: vec![observation("old"), observation("removed")],
            ..Default::default()
        });
        let incoming = ClientStore::from_rows(ClientStoreRows {
            backend_observations: vec![observation("old")],
            ..Default::default()
        });
        let roots = BTreeSet::from([CollectionRoot::BackendObservations]);
        let replaced = replace_collection_roots(&current, &roots, incoming);
        assert_eq!(replaced.sessions, current.sessions);
        assert_eq!(replaced.backend_observations, vec![observation("old")]);
    }

    #[test]
    fn only_self_contained_roots_reload_alone() {
        let alone: Vec<_> = OBSERVED_COLLECTIONS
            .iter()
            .filter(|collection| CollectionRoot::of(collection).is_some())
            .collect();
        assert!(alone.contains(&&INFERENCE_BACKEND_OBSERVATION_NAME));
        assert!(alone.contains(&&NODE_NAME));
        assert!(alone.contains(&&TRIGGER_NAME));
        assert_eq!(CollectionRoot::of(NODE_NAME), Some(CollectionRoot::Nodes));
        assert_eq!(
            CollectionRoot::of(TRIGGER_NAME),
            Some(CollectionRoot::Triggers)
        );
        assert_eq!(
            CollectionRoot::of(QUESTION_NAME),
            Some(CollectionRoot::Questions)
        );
        assert_eq!(
            CollectionRoot::of(QUESTION_ANSWER_NAME),
            Some(CollectionRoot::QuestionAnswers)
        );
        for collection in [
            AGENT_REQUEST_NAME,
            AGENT_SESSION_NAME,
            AGENT_MESSAGE_NAME,
            AGENT_OUTPUT_SEGMENT_NAME,
            AGENT_TOOL_CALL_NAME,
            COMPACTION_ENTRY_NAME,
        ] {
            assert_eq!(CollectionRoot::of(collection), None, "{collection}");
        }
    }
}
