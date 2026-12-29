use std::collections::BTreeSet;
use std::sync::Arc;

use gents_loop::tool::ToolDefinition;
use gents_loop::tool_effects::parallel::MAX_PARALLEL_READ_TOOLS;
use gents_loop::tool_effects::{ToolEffectCall, ToolEffectDispatcher, ToolEffectError};
use gents_protocol::plugin_tool_call_limits::{MAX_EFFECTS, MAX_PAYLOAD_BYTES};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use gents_loop::tool_call_lifecycle::ToolOutcome;
use gents_pack::plugin::{PluginOutcome, PluginVerdict};

/// Lean: `ToolPolicy.PluginCalls.maxForwardedParts`.
pub const MAX_FORWARDED_PARTS: usize = 8;
/// Lean: `ToolPolicy.PluginCalls.maxForwardedTotalBytes`.
pub const MAX_FORWARDED_TOTAL_BYTES: usize = 4 * 1024 * 1024;
/// Outer byte cap before parsing a child JSON payload for image hoisting so a
/// pathological payload cannot allocate an unbounded `serde_json::Value` AST.
const MAX_CHILD_IMAGE_ENVELOPE_BYTES: usize =
    MAX_PAYLOAD_BYTES + MAX_FORWARDED_TOTAL_BYTES + 64 * 1024;

/// Lean: `ToolPolicy.PluginCalls.ParentOutputShape`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParentOutputShape {
    EnvelopeWithParts,
    ObjectWithPartsAndSiblings,
    BareImage,
    Other,
}

/// Lean: `ToolPolicy.PluginCalls.MergeForwardedPlan`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeForwardedPlan {
    PassThrough,
    AppendParts,
    FoldSiblingsAndAppendParts,
    PromoteBareImage,
    WrapResponse,
}

/// Lean: `ToolPolicy.PluginCalls.admitForwardedPart`.
pub fn admit_forwarded_part(current_count: usize, current_bytes: usize, part_bytes: usize) -> bool {
    current_count < MAX_FORWARDED_PARTS
        && current_bytes
            .checked_add(part_bytes)
            .is_some_and(|total| total <= MAX_FORWARDED_TOTAL_BYTES)
}

/// Lean: `ToolPolicy.PluginCalls.mergeForwardedParts`.
pub fn merge_forwarded_parts(
    parent_success: bool,
    has_forwarded: bool,
    shape: ParentOutputShape,
) -> MergeForwardedPlan {
    if !parent_success || !has_forwarded {
        MergeForwardedPlan::PassThrough
    } else {
        match shape {
            ParentOutputShape::EnvelopeWithParts => MergeForwardedPlan::AppendParts,
            ParentOutputShape::ObjectWithPartsAndSiblings => {
                MergeForwardedPlan::FoldSiblingsAndAppendParts
            }
            ParentOutputShape::BareImage => MergeForwardedPlan::PromoteBareImage,
            ParentOutputShape::Other => MergeForwardedPlan::WrapResponse,
        }
    }
}

fn image_part_fields(value: &Value) -> Option<(&str, &str)> {
    let is_image = value
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t == "image");
    if !is_image {
        return None;
    }
    let data = value.get("data").and_then(Value::as_str)?;
    let mime = value.get("mimeType").and_then(Value::as_str)?;
    Some((mime, data))
}

fn forwarded_placeholder_index(value: &Value) -> Option<usize> {
    let obj = value.as_object()?;
    if obj.get("type").and_then(Value::as_str) != Some("image") || obj.contains_key("data") {
        return None;
    }
    obj.get("forwarded_part")
        .and_then(Value::as_u64)
        .and_then(|idx| usize::try_from(idx).ok())
}

fn classify_parent_output(output: &Value, preserve_writes: bool) -> ParentOutputShape {
    if let Some(map) = output.as_object() {
        if map.get("parts").is_some_and(Value::is_array) {
            let has_siblings = map.keys().any(|key| {
                key != "response" && key != "parts" && !(preserve_writes && key == "writes")
            });
            return if has_siblings {
                ParentOutputShape::ObjectWithPartsAndSiblings
            } else {
                ParentOutputShape::EnvelopeWithParts
            };
        }
        let is_pure_bare_image = image_part_fields(output).is_some()
            && map.keys().all(|key| {
                matches!(key.as_str(), "type" | "mimeType" | "data")
                    || (preserve_writes && key == "writes")
            });
        if is_pure_bare_image {
            return ParentOutputShape::BareImage;
        }
    }
    ParentOutputShape::Other
}

fn is_host_omitted_image_placeholder(value: &Value) -> bool {
    value.as_object().is_some_and(|obj| {
        obj.get("type").and_then(Value::as_str) == Some("image")
            && !obj.contains_key("data")
            && obj.get("forwarded_part") == Some(&Value::Null)
            && obj.get("omitted_reason").and_then(Value::as_str)
                == Some("forwarded_image_limit_reached")
    })
}

fn merge_parts_array(parent_parts: &mut Vec<Value>, forwarded: Vec<Value>) {
    let mut consumed = vec![false; forwarded.len()];
    let mut forwarded_attached = 0usize;
    let mut merged = Vec::with_capacity(parent_parts.len() + forwarded.len());
    for part in parent_parts.drain(..) {
        if let Some(idx) = forwarded_placeholder_index(&part) {
            if let Some(real) = forwarded.get(idx) {
                if !consumed[idx] && forwarded_attached < MAX_FORWARDED_PARTS {
                    consumed[idx] = true;
                    forwarded_attached += 1;
                    merged.push(real.clone());
                }
            }
            continue;
        }
        if is_host_omitted_image_placeholder(&part) {
            continue;
        }
        merged.push(part);
    }
    for (idx, part) in forwarded.into_iter().enumerate() {
        if consumed[idx] {
            continue;
        }
        if forwarded_attached >= MAX_FORWARDED_PARTS {
            break;
        }
        forwarded_attached += 1;
        merged.push(part);
    }
    *parent_parts = merged;
}

pub fn available(granted: bool, live_dispatcher: bool) -> bool {
    granted && live_dispatcher
}

pub fn supported(_name: &str, _job_tools: &BTreeSet<String>) -> bool {
    true
}

pub fn composition_note() -> String {
    format!(
        "\nCan call up to {MAX_EFFECTS} request tools ({MAX_PARALLEL_READ_TOOLS} parallel reads/batch) with caller permissions. Child calls auto-enable `raw_json: true` when supported and return parsed JS objects/arrays for JSON results (not JSON strings)."
    )
}

fn structured_by_default(offered: bool, chosen: bool) -> bool {
    offered && !chosen
}

/// External premise (`gents-tools` native tools): a tool that can return its
/// result as JSON instead of model-facing text declares this boolean parameter.
const STRUCTURED_RESULT: &str = "raw_json";

fn offers_structured_result(definition: &ToolDefinition) -> bool {
    definition
        .parameters
        .pointer(&format!("/properties/{STRUCTURED_RESULT}/type"))
        .and_then(Value::as_str)
        == Some("boolean")
}

fn reserve(used: u32) -> Option<u32> {
    (used < MAX_EFFECTS).then(|| used + 1)
}

fn result_fits(bytes: usize) -> bool {
    bytes <= MAX_PAYLOAD_BYTES
}

fn settle(outcome: Result<ToolOutcome, ToolEffectError>) -> Result<Value, String> {
    let error = match outcome {
        Err(ToolEffectError::Fatal(reason)) => return Err(reason),
        Err(ToolEffectError::Unavailable(error)) => error,
        Ok(outcome) => {
            let text = outcome.model_facing_text();
            if !result_fits(text.len()) {
                format!(
                    "the tool result exceeds {} MiB; request a smaller result",
                    MAX_PAYLOAD_BYTES >> 20
                )
            } else {
                match outcome {
                    ToolOutcome::Completed(text) => {
                        return Ok(json!({"result": serde_json::from_str::<Value>(&text)
                            .unwrap_or(Value::String(text))}));
                    }
                    ToolOutcome::Failed { text, .. } | ToolOutcome::CommandTimedOut { text } => {
                        text
                    }
                    ToolOutcome::Cancelled => "the tool call was cancelled".to_owned(),
                    ToolOutcome::TimedOut { .. } => "the tool call timed out".to_owned(),
                }
            }
        }
    };
    Ok(json!({ "error": error }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    id: String,
    tool_name: String,
    arguments: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    pub requests: Vec<Request>,
    pub state: Option<Value>,
}

pub fn parse_batch(output: &Value) -> Result<Option<Batch>, String> {
    let Some(value) = output.get("tool_calls").and_then(Value::as_object) else {
        return Ok(None);
    };
    let batch: Batch = serde_json::from_value(Value::Object(value.clone())).map_err(|_| {
        "tool_calls needs requests [{id, tool_name, arguments}] and optional state".to_owned()
    })?;
    if batch.requests.is_empty() || batch.requests.len() > MAX_EFFECTS as usize {
        return Err(format!("tool_calls needs 1 to {MAX_EFFECTS} requests"));
    }
    let mut ids = BTreeSet::new();
    for request in &batch.requests {
        if request.id.is_empty() || request.tool_name.is_empty() || !ids.insert(request.id.as_str())
        {
            return Err(
                "tool_calls needs distinct nonempty ids and nonempty tool_name values".into(),
            );
        }
    }
    Ok(Some(batch))
}

pub struct Session {
    dispatcher: Arc<dyn ToolEffectDispatcher>,
    parent: gents_loop::tool::ToolCallEnvelope,
    used: u32,
    pub fatal: Option<String>,
    definitions: Option<Vec<ToolDefinition>>,
    forwarded_parts: Vec<Value>,
    forwarded_bytes: usize,
    preserve_writes: bool,
}

impl Session {
    pub(crate) fn set_preserve_writes(&mut self, preserve: bool) {
        self.preserve_writes = preserve;
    }

    pub(crate) fn attach_service_lease(&mut self, lease: &crate::service::ServiceLease) {
        self.parent = lease.extend_envelope(self.parent.clone());
    }
    async fn definitions(&mut self) -> &[ToolDefinition] {
        if self.definitions.is_none() {
            self.definitions = Some(self.dispatcher.definitions().await);
        }
        self.definitions.as_deref().unwrap_or_default()
    }

    /// The names on the surface (sorted deterministically), or the definition of the tool `name`.
    pub async fn describe(&mut self, name: Option<&str>) -> Value {
        let definitions = self.definitions().await;
        let Some(name) = name else {
            let mut names: Vec<&str> = definitions.iter().map(|tool| tool.name.as_str()).collect();
            names.sort_unstable();
            return json!({ "result": names });
        };
        match definitions.iter().find(|tool| tool.name == name) {
            Some(definition) => json!({ "result": definition }),
            None => {
                json!({"error": format!("tool '{name}' is not in this request's granted tool surface")})
            }
        }
    }

    /// All definitions on the surface, sorted deterministically by name.
    pub async fn describe_all(&mut self) -> Value {
        let mut definitions = self.definitions().await.to_vec();
        definitions.sort_by(|a, b| a.name.cmp(&b.name));
        let answer = json!({ "result": definitions });
        let bytes = serde_json::to_vec(&answer)
            .map(|b| b.len())
            .unwrap_or(usize::MAX);
        if !result_fits(bytes) {
            return json!({
                "error": format!(
                    "the tool catalog exceeds {} MiB; describe tools individually",
                    MAX_PAYLOAD_BYTES >> 20
                )
            });
        }
        answer
    }

    async fn prepare(
        &mut self,
        name: String,
        mut arguments: Map<String, Value>,
    ) -> Result<ToolEffectCall, Value> {
        let Some(next) = reserve(self.used) else {
            return Err(json!({"error": format!("the plugin used its {MAX_EFFECTS} tool calls")}));
        };
        self.used = next;
        let offered = self
            .definitions()
            .await
            .iter()
            .find(|tool| tool.name == name)
            .is_some_and(offers_structured_result);
        if structured_by_default(offered, arguments.contains_key(STRUCTURED_RESULT)) {
            arguments.insert(STRUCTURED_RESULT.into(), Value::Bool(true));
        }
        Ok(ToolEffectCall {
            ordinal: next,
            name,
            arguments: Value::Object(arguments).to_string(),
        })
    }

    fn hoist_image_part(&mut self, part: &mut Value) -> bool {
        let Some((mime, data)) = image_part_fields(part) else {
            return false;
        };
        let part_bytes = data.len().saturating_add(mime.len());
        let mime = mime.to_owned();
        if admit_forwarded_part(self.forwarded_parts.len(), self.forwarded_bytes, part_bytes) {
            let data = data.to_owned();
            let index = self.forwarded_parts.len();
            self.forwarded_bytes += part_bytes;
            self.forwarded_parts.push(json!({
                "type": "image",
                "mimeType": mime,
                "data": data,
            }));
            *part = json!({
                "type": "image",
                "mimeType": mime,
                "forwarded_part": index,
            });
        } else {
            *part = json!({
                "type": "image",
                "mimeType": mime,
                "forwarded_part": Value::Null,
                "omitted_reason": "forwarded_image_limit_reached",
            });
        }
        true
    }

    fn hoist_child_images(&mut self, value: &mut Value) -> bool {
        if let Some(parts) = value.get_mut("parts").and_then(Value::as_array_mut) {
            let mut hoisted = false;
            for part in parts.iter_mut() {
                if self.hoist_image_part(part) {
                    hoisted = true;
                }
            }
            return hoisted;
        }
        if image_part_fields(value).is_some() {
            return self.hoist_image_part(value);
        }
        false
    }

    fn settle_child(
        &mut self,
        outcome: Result<ToolOutcome, ToolEffectError>,
    ) -> Result<Value, String> {
        let Ok(ToolOutcome::Completed(text)) = outcome else {
            return settle(outcome);
        };
        let may_carry_images = text.trim_start().starts_with('{') && text.contains("\"image\"");
        if !may_carry_images {
            return settle(Ok(ToolOutcome::Completed(text)));
        }
        if text.len() > MAX_CHILD_IMAGE_ENVELOPE_BYTES {
            return Ok(json!({
                "error": format!(
                    "the tool result exceeds {} MiB; request a smaller result",
                    MAX_PAYLOAD_BYTES >> 20
                )
            }));
        }
        let prev_len = self.forwarded_parts.len();
        let prev_bytes = self.forwarded_bytes;
        let Ok(mut parsed) = serde_json::from_str::<Value>(&text) else {
            return settle(Ok(ToolOutcome::Completed(text)));
        };
        let hoisted = self.hoist_child_images(&mut parsed);
        let guest_bytes = if hoisted {
            serde_json::to_vec(&parsed)
                .map(|b| b.len())
                .unwrap_or(usize::MAX)
        } else {
            text.len()
        };
        if !result_fits(guest_bytes) {
            self.forwarded_parts.truncate(prev_len);
            self.forwarded_bytes = prev_bytes;
            return Ok(json!({
                "error": format!(
                    "the tool result exceeds {} MiB; request a smaller result",
                    MAX_PAYLOAD_BYTES >> 20
                )
            }));
        }
        Ok(json!({ "result": parsed }))
    }

    /// Attach host-buffered multimodal image parts collected from child tool
    /// results to the parent plugin's final output envelope while preserving
    /// top-level host-consumed `writes` and any parent fields.
    pub fn attach_forwarded_parts(&mut self, outcome: &mut PluginOutcome) {
        let forwarded = std::mem::take(&mut self.forwarded_parts);
        self.forwarded_bytes = 0;
        let shape = classify_parent_output(&outcome.output, self.preserve_writes);
        match merge_forwarded_parts(
            outcome.verdict == PluginVerdict::Success,
            !forwarded.is_empty(),
            shape,
        ) {
            MergeForwardedPlan::PassThrough => {}
            MergeForwardedPlan::AppendParts => {
                if let Some(parts) = outcome
                    .output
                    .get_mut("parts")
                    .and_then(Value::as_array_mut)
                {
                    merge_parts_array(parts, forwarded);
                }
            }
            MergeForwardedPlan::FoldSiblingsAndAppendParts => {
                if let Value::Object(mut map) = std::mem::replace(&mut outcome.output, Value::Null)
                {
                    let writes = self.preserve_writes.then(|| map.remove("writes")).flatten();
                    let mut parts = match map.remove("parts") {
                        Some(Value::Array(items)) => items,
                        _ => Vec::new(),
                    };
                    merge_parts_array(&mut parts, forwarded);
                    let mut out = Map::new();
                    out.insert("response".into(), Value::Object(map));
                    out.insert("parts".into(), Value::Array(parts));
                    if let Some(writes) = writes {
                        out.insert("writes".into(), writes);
                    }
                    outcome.output = Value::Object(out);
                }
            }
            MergeForwardedPlan::PromoteBareImage => {
                let writes = self
                    .preserve_writes
                    .then(|| {
                        outcome
                            .output
                            .as_object_mut()
                            .and_then(|map| map.remove("writes"))
                    })
                    .flatten();
                let own = std::mem::replace(&mut outcome.output, Value::Null);
                let mut parts = vec![own];
                merge_parts_array(&mut parts, forwarded);
                let mut out = Map::new();
                out.insert("parts".into(), Value::Array(parts));
                if let Some(writes) = writes {
                    out.insert("writes".into(), writes);
                }
                outcome.output = Value::Object(out);
            }
            MergeForwardedPlan::WrapResponse => {
                let writes = self
                    .preserve_writes
                    .then(|| {
                        outcome
                            .output
                            .as_object_mut()
                            .and_then(|map| map.remove("writes"))
                    })
                    .flatten();
                let response = std::mem::replace(&mut outcome.output, Value::Null);
                let mut out = Map::new();
                out.insert("response".into(), response);
                out.insert("parts".into(), Value::Array(forwarded));
                if let Some(writes) = writes {
                    out.insert("writes".into(), writes);
                }
                outcome.output = Value::Object(out);
            }
        }
    }

    pub async fn call(
        &mut self,
        name: &str,
        arguments: Map<String, Value>,
    ) -> Result<Value, String> {
        let call = match self.prepare(name.to_owned(), arguments).await {
            Ok(call) => call,
            Err(refused) => return Ok(refused),
        };
        let outcome = self
            .dispatcher
            .call(&self.parent, call.ordinal, &call.name, &call.arguments)
            .await;
        self.settle_child(outcome)
    }

    /// The answers to `requests`, in request order, dispatched as one batch;
    /// the first fatal result stops the plugin.
    pub async fn call_batch(
        &mut self,
        requests: Vec<(String, Map<String, Value>)>,
    ) -> Result<Vec<Value>, String> {
        let mut calls = Vec::with_capacity(requests.len());
        let mut refused = Vec::with_capacity(requests.len());
        for (name, arguments) in requests {
            match self.prepare(name, arguments).await {
                Ok(call) => {
                    calls.push(call);
                    refused.push(None);
                }
                Err(answer) => refused.push(Some(answer)),
            }
        }
        let mut results = self.dispatcher.batch(&self.parent, calls).await.into_iter();
        let mut settled = Vec::with_capacity(refused.len());
        for item in refused {
            match item {
                Some(answer) => settled.push(answer),
                None => {
                    let outcome = results
                        .next()
                        .ok_or("the tool batch did not settle every member")?;
                    settled.push(self.settle_child(outcome)?);
                }
            }
        }
        Ok(settled)
    }

    /// The `tool_calls` service of the plugin call `parent`, if it is granted
    /// and the call may compose.
    pub fn for_call(granted: bool, parent: &gents_loop::tool::ToolCallEnvelope) -> Option<Self> {
        let dispatcher = parent.effects();
        if !available(granted, dispatcher.is_some()) {
            return None;
        }
        Some(Self {
            dispatcher: dispatcher?,
            parent: parent.clone(),
            used: 0,
            fatal: None,
            definitions: None,
            forwarded_parts: Vec::new(),
            forwarded_bytes: 0,
            preserve_writes: true,
        })
    }

    pub async fn serve(&mut self, requests: Vec<Request>) -> Map<String, Value> {
        let mut results = Map::new();
        for request in requests {
            let result = match self.call(&request.tool_name, request.arguments).await {
                Ok(result) => result,
                Err(reason) => {
                    self.fatal = Some(reason);
                    break;
                }
            };
            results.insert(request.id, result);
        }
        results
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rounds;
    use crate::test_support::doubles::{
        AskingToolEffects, FatalToolEffects, FormCheckingToolEffects, RecordingToolEffects,
        RoundClock, SlowToolEffects,
    };
    use gents_pack::{plugin::PluginBudget, plugin::PluginOutcome, plugin::PluginVerdict};

    #[test]
    fn support_includes_lifecycle_and_job_tools() {
        let job_tools = BTreeSet::from(["workflow_run".to_owned()]);
        assert!(supported("workflow_run", &job_tools));
        assert!(supported("bash", &job_tools));
        assert!(supported("workflow_run", &BTreeSet::new()));
        assert!(supported(
            gents_protocol::goal_names::GOAL_TOOL_NAME,
            &job_tools
        ));
        assert!(supported(
            gents_protocol::goal_names::GOAL_TOOL_NAME,
            &BTreeSet::new()
        ));
    }

    #[nuclei::test]
    async fn a_child_is_asked_for_a_structured_result_only_where_it_offers_one() {
        let forms = Arc::new(FormCheckingToolEffects::default());
        let parent = gents_loop::tool::ToolCallEnvelope::default()
            .with_effects(Some(forms.clone() as Arc<dyn ToolEffectDispatcher>));
        let mut session = Session::for_call(true, &parent).unwrap();
        for (name, arguments) in [
            ("files", json!({"path": "a"})),
            ("files", json!({"path": "a", "raw_json": false})),
            ("named", json!({})),
            ("plain", json!({})),
            ("absent", json!({})),
        ] {
            let arguments = arguments.as_object().unwrap().clone();
            session.call(name, arguments).await.unwrap();
        }
        assert_eq!(
            *forms.0.lock().unwrap(),
            [
                json!({"path": "a", "raw_json": true}),
                json!({"path": "a", "raw_json": false}),
                json!({}),
                json!({}),
                json!({}),
            ]
        );
    }

    #[nuclei::test]
    async fn rounds_chain_a_query_result_into_a_chart_without_model_calls() {
        let tools = Arc::new(RecordingToolEffects::default());
        let parent = gents_loop::tool::ToolCallEnvelope::default()
            .with_effects(Some(tools.clone() as Arc<dyn ToolEffectDispatcher>));
        {
            let session = Session::for_call(true, &parent).unwrap();
            let round: rounds::Round = Arc::new(|input, _| {
                let output = match input.get("state").and_then(Value::as_str) {
                    None => {
                        json!({"tool_calls":{"requests":[{"id":"table","tool_name":"query","arguments":{"sql":"SELECT day, sales FROM sales"}}],"state":"chart"}})
                    }
                    Some("chart") => {
                        json!({"tool_calls":{"requests":[{"id":"image","tool_name":"charts","arguments":{"data":input["tool_results"]["table"]["result"]}}],"state":"done"}})
                    }
                    Some("done") => input["tool_results"]["image"]["result"].clone(),
                    _ => unreachable!(),
                };
                Ok(PluginOutcome {
                    verdict: PluginVerdict::Success,
                    output,
                    diagnostics: String::new(),
                    fuel_used: 1,
                    wall_ms: 0,
                })
            });
            let result = rounds::drive(
                rounds::HostCalls {
                    model: None,
                    http: None,
                    tools: Some(session),
                    data: None,
                    jobs: None,
                    actors: None,
                },
                json!({"state":"forged", "tool_results":{"table":{"result":"forged"}}}),
                PluginBudget::default(),
                round,
            )
            .await
            .unwrap();
            assert_eq!(result.output, json!({"alt":"Sales by day","rendered":true}));
            assert_eq!(result.fuel_used, 3);
        }
        let calls = tools.0.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .map(|(n, name, _)| (*n, name.as_str()))
                .collect::<Vec<_>>(),
            [(1, "query"), (2, "charts")]
        );
    }

    #[nuclei::test]
    async fn an_installed_wasm_plugin_gets_only_explicitly_granted_tool_calls() {
        use gents_loop::tool::ToolDyn;
        use gents_pack::plugin::test_fixtures::{asking_plugin_wat, installed_plugin};
        let request =
            json!({"tool_calls":{"requests":[{"id":"table","tool_name":"query","arguments":{}}]}});
        let wat = asking_plugin_wat("tool_calls", "tool_results", &request, false);
        let (home, _) = installed_plugin(&wat, None);
        let executor = Arc::new(crate::executor::PluginExecutor::new(Some(
            home.path().to_owned(),
        )));
        let tools = Arc::new(RecordingToolEffects::default());
        for granted in [false, true] {
            let selected = gents_documents::PluginToolRef {
                plugin: "team/plugin".into(),
                digest: None,
                input_fields: vec![],
                job: None,
                tool_calls: granted,
            };
            let plugin =
                crate::tool::PluginTool::resolve(executor.clone(), &selected, None).unwrap();
            let parent = gents_loop::tool::ToolCallEnvelope::default()
                .with_effects(Some(tools.clone() as Arc<dyn ToolEffectDispatcher>));
            let output = plugin.call("{}".into(), &parent).await.unwrap();
            let output: Value = serde_json::from_str(&output).unwrap();
            assert_eq!(output.get("tool_results").is_some(), granted);
        }
        assert_eq!(tools.0.lock().unwrap().len(), 1);
        assert!(Session::for_call(true, &gents_loop::tool::ToolCallEnvelope::default()).is_none());
    }

    #[nuclei::test]
    async fn receipt_records_effective_tool_service_and_exact_first_guest_input() {
        use gents_loop::tool::ToolDyn;
        use gents_pack::plugin::test_fixtures::installed_echo;

        let (home, record) = installed_echo();
        let executor = Arc::new(crate::executor::PluginExecutor::new(Some(
            home.path().to_owned(),
        )));
        let tools = Arc::new(RecordingToolEffects::default());
        let input = json!({"value": 1, "state": "caller", "tool_calls": false,
            "tool_results": {"forged": true}});
        for (granted, live) in [(false, true), (true, false), (true, true)] {
            let selected = gents_documents::PluginToolRef {
                plugin: "team/plugin".into(),
                digest: None,
                input_fields: vec![],
                job: None,
                tool_calls: granted,
            };
            let plugin =
                crate::tool::PluginTool::resolve(executor.clone(), &selected, None).unwrap();
            let dispatcher = live.then(|| tools.clone() as Arc<dyn ToolEffectDispatcher>);
            let parent = gents_loop::tool::ToolCallEnvelope::default().with_effects(dispatcher);
            let call = plugin.call_with_receipt(input.to_string(), &parent).await;
            let observed: Value = serde_json::from_str(&call.result.unwrap()).unwrap();
            let expected = if granted && live {
                json!({"value": 1, "tool_calls": true})
            } else {
                input.clone()
            };
            assert_eq!(observed, expected);
            let receipt = call.plugin_receipt.unwrap();
            assert_eq!(receipt.authority.unwrap().host_tools, granted && live);
            let canonical = gents_session::workspace::canonical_json_string(&observed).unwrap();
            assert_eq!(
                receipt.input_digest,
                gents_protocol::digest::sha256_digest(canonical.as_bytes())
            );
        }
        let parent = gents_loop::tool::ToolCallEnvelope::default()
            .with_effects(Some(tools.clone() as Arc<dyn ToolEffectDispatcher>));
        let call = executor.call(&record, input, &parent).await.unwrap();
        assert!(!call.receipt.authority.unwrap().host_tools);
        assert!(tools.0.lock().unwrap().is_empty());
    }

    #[nuclei::test]
    async fn a_fatal_hook_termination_cannot_be_swallowed_by_the_guest() {
        let parent = gents_loop::tool::ToolCallEnvelope::default()
            .with_effects(Some(
                Arc::new(FatalToolEffects) as Arc<dyn ToolEffectDispatcher>
            ));
        {
            let session = Session::for_call(true, &parent).unwrap();
            let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let observed = polls.clone();
            let round: rounds::Round = Arc::new(move |_, _| {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(PluginOutcome {
                    verdict: PluginVerdict::Success,
                    output: json!({"tool_calls":{"requests":[{"id":"x","tool_name":"query","arguments":{}}]}}),
                    diagnostics: String::new(),
                    fuel_used: 1,
                    wall_ms: 0,
                })
            });
            let result = rounds::drive(
                rounds::HostCalls {
                    model: None,
                    http: None,
                    tools: Some(session),
                    data: None,
                    jobs: None,
                    actors: None,
                },
                json!({}),
                PluginBudget::default(),
                round,
            )
            .await
            .unwrap();
            assert_ne!(result.verdict, PluginVerdict::Success);
            assert_eq!(polls.load(std::sync::atomic::Ordering::SeqCst), 1);
        }
    }

    #[nuclei::test]
    async fn tool_call_availability_conforms_to_lean() {
        for case in gents_lean_vocab::families::plugin_resources_availabilities::cases() {
            let granted = case.input.grant;
            let live: Option<Arc<dyn ToolEffectDispatcher>> = match case.input.dispatcher.as_str() {
                "live" => Some(Arc::new(RecordingToolEffects::default())),
                "absent" => None,
                "child_within_limit" => gents_loop::loop_stream::child_dispatcher_at(0)
                    .then(|| Arc::new(RecordingToolEffects::default()) as _),
                "child_at_cap" => gents_loop::loop_stream::child_dispatcher_at(
                    gents_protocol::plugin_tool_call_limits::MAX_COMPOSITION_DEPTH - 1,
                )
                .then(|| Arc::new(RecordingToolEffects::default()) as _),
                dispatcher => panic!("unknown dispatcher scope {dispatcher}"),
            };
            let call = gents_loop::tool::ToolCallEnvelope::default().with_effects(live);
            let availability = Session::for_call(granted, &call).is_some();
            case.check(
                gents_lean_vocab::families::plugin_resources_availabilities::AvailabilityOutput {
                    availability,
                },
            );
        }
    }

    #[test]
    fn reservations_conform_to_lean() {
        gents_lean_vocab::families::plugin_resources_reservations::replay(|i| {
            gents_lean_vocab::families::plugin_resources_reservations::ReservationOutput {
                reservation: reserve(u32::try_from(i.used).unwrap()).map(u64::from),
            }
        });
    }

    #[test]
    fn result_sizes_conform_to_lean() {
        gents_lean_vocab::families::plugin_resources_result_sizes::replay(|i| {
            gents_lean_vocab::families::plugin_resources_result_sizes::BytesOutput {
                result_bytes: result_fits(usize::try_from(i.bytes).unwrap()),
            }
        });
    }

    #[test]
    fn child_settlements_conform_to_lean() {
        gents_lean_vocab::families::plugin_resources_settlements::replay::<String, String>(|i| {
            let outcome = match i.outcome.as_str() {
                "completed" => Ok(ToolOutcome::Completed("{}".into())),
                "failed" => Ok(ToolOutcome::Failed {
                    class: gents_loop::tool_call_lifecycle::FailureClass::External,
                    denial: None,
                    text: "boom".into(),
                }),
                "unavailable" => Err(ToolEffectError::Unavailable("unselected".into())),
                "timed_out" => Ok(ToolOutcome::TimedOut { deadline_at: None }),
                "cancelled" => Ok(ToolOutcome::Cancelled),
                "fatal" => Err(ToolEffectError::Fatal("durable failure".into())),
                outcome => panic!("unknown outcome {outcome}"),
            };
            let settlement = match settle(outcome) {
                Err(_) => "parent_fatal",
                Ok(value) if value.get("result").is_some() => "result",
                Ok(value) => {
                    assert!(value["error"].is_string(), "{}", i.outcome);
                    "guest_error"
                }
            };
            gents_lean_vocab::families::plugin_resources_settlements::SettlementOutput {
                settlement: settlement.to_owned(),
            }
        });
    }

    #[nuclei::test]
    async fn serving_children_is_not_charged_to_the_guest_clock() {
        let clock = RoundClock::new();
        let parent = gents_loop::tool::ToolCallEnvelope::default()
            .with_effects(Some(
                Arc::new(SlowToolEffects(clock.clone())) as Arc<dyn ToolEffectDispatcher>
            ));
        {
            let session = Session::for_call(true, &parent).unwrap();
            let guest_clock = clock.clone();
            let round: rounds::Round = Arc::new(move |input, _| {
                guest_clock.advance(10);
                let output = match input.get("state") {
                    None => json!({"tool_calls":{"requests":[
                        {"id":"a","tool_name":"slow","arguments":{}},
                        {"id":"b","tool_name":"slow","arguments":{}}],"state":"done"}}),
                    Some(_) => json!([input["tool_results"]["a"], input["tool_results"]["b"]]),
                };
                Ok(PluginOutcome {
                    verdict: PluginVerdict::Success,
                    output,
                    diagnostics: String::new(),
                    fuel_used: 1,
                    wall_ms: 0,
                })
            });
            let budget = PluginBudget {
                wall_clock: std::time::Duration::from_millis(200),
                ..PluginBudget::default()
            };
            let result = rounds::drive_with_clock(
                rounds::HostCalls {
                    model: None,
                    http: None,
                    tools: Some(session),
                    data: None,
                    jobs: None,
                    actors: None,
                },
                json!({}),
                budget,
                round,
                || clock.now(),
            )
            .await
            .unwrap();
            assert_eq!(
                result.verdict,
                PluginVerdict::Success,
                "{}",
                result.diagnostics
            );
            assert_eq!(result.output, json!([{"result":"slow"},{"result":"slow"}]));
        }
    }

    #[nuclei::test]
    async fn a_child_parked_on_operator_consent_is_not_charged_to_the_guest_clock() {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("in.json");
        std::fs::write(&target, "{}").unwrap();
        let operator = gents_session::plugin_approval::testing::Operator::answer(
            home.path(),
            gents_session::plugin_approval::Answer::Once,
        )
        .await
        .unwrap();
        let clock = RoundClock::new();
        let parent = gents_loop::tool::ToolCallEnvelope::default().with_effects(Some(Arc::new(
            AskingToolEffects(home.path().to_owned(), target, clock.clone()),
        )
            as Arc<dyn ToolEffectDispatcher>));
        {
            {
                let session = Session::for_call(true, &parent).unwrap();
                let guest_clock = clock.clone();
                let round: rounds::Round = Arc::new(move |input, _| {
                    guest_clock.advance(10);
                    let output = match input.get("state") {
                        None => json!({"tool_calls":{"requests":[
                            {"id":"gate","tool_name":"asking","arguments":{}}],"state":"done"}}),
                        Some(_) => input["tool_results"]["gate"].clone(),
                    };
                    Ok(PluginOutcome {
                        verdict: PluginVerdict::Success,
                        output,
                        diagnostics: String::new(),
                        fuel_used: 1,
                        wall_ms: 0,
                    })
                });
                let budget = PluginBudget {
                    wall_clock: std::time::Duration::from_millis(200),
                    ..PluginBudget::default()
                };
                let result = rounds::drive_with_clock(
                    rounds::HostCalls {
                        model: None,
                        http: None,
                        tools: Some(session),
                        data: None,
                        jobs: None,
                        actors: None,
                    },
                    json!({}),
                    budget,
                    round,
                    || clock.now(),
                )
                .await
                .unwrap();
                assert_eq!(
                    result.verdict,
                    PluginVerdict::Success,
                    "{}",
                    result.diagnostics
                );
                assert_eq!(result.output, json!({"result":"allowed"}));
            }
        }
        let prompt = operator.await.unwrap();
        assert!(prompt.contains("team/plugin"), "{prompt}");
        assert!(
            gents_session::plugin_approval::pending(home.path())
                .unwrap()
                .is_empty(),
            "the answered question is removed from the queue"
        );
    }

    #[test]
    fn batches_require_unique_ids_and_object_arguments() {
        assert!(parse_batch(
            &json!({"tool_calls":{"requests":[{"id":"a","tool_name":"read","arguments":{}}]}})
        )
        .unwrap()
        .is_some());
        for requests in [
            json!([]),
            json!([{"id":"a","tool_name":"read","arguments":[]}]),
            json!([{"id":"a","tool_name":"read","arguments":{}},{"id":"a","tool_name":"read","arguments":{}}]),
        ] {
            assert!(parse_batch(&json!({"tool_calls":{"requests":requests}})).is_err());
        }
    }

    #[nuclei::test]
    async fn child_image_parts_bypass_guest_limit_and_forward_through_parent_output() {
        use crate::test_support::doubles::PayloadToolEffects;
        use gents_protocol::message::ToolResultContent;

        let big_image_b64 = "A".repeat(1_500_000);
        let child_payload = json!({
            "response": {"ok": true, "op": "observe", "image_part": 0},
            "parts": [{
                "type": "image",
                "mimeType": "image/jpeg",
                "data": big_image_b64,
            }]
        })
        .to_string();
        let parent = gents_loop::tool::ToolCallEnvelope::default()
            .with_effects(Some(
                Arc::new(PayloadToolEffects(child_payload)) as Arc<dyn ToolEffectDispatcher>
            ));
        let session = Session::for_call(true, &parent).unwrap();
        let round: rounds::Round = Arc::new(|input, _| {
            let output = match input.get("state").and_then(Value::as_str) {
                None => json!({
                    "tool_calls": {
                        "requests": [{"id": "shot", "tool_name": "darwin", "arguments": {"op": "observe"}}],
                        "state": "done"
                    }
                }),
                Some("done") => {
                    let child_res = &input["tool_results"]["shot"]["result"];
                    assert_eq!(child_res["parts"][0]["forwarded_part"], json!(0));
                    assert!(child_res["parts"][0].get("data").is_none());
                    json!({"summary": "observed desktop", "obs": child_res["response"]})
                }
                _ => unreachable!(),
            };
            Ok(PluginOutcome {
                verdict: PluginVerdict::Success,
                output,
                diagnostics: String::new(),
                fuel_used: 1,
                wall_ms: 0,
            })
        });
        let result = rounds::drive(
            rounds::HostCalls {
                model: None,
                http: None,
                tools: Some(session),
                data: None,
                jobs: None,
                actors: None,
            },
            json!({}),
            PluginBudget::default(),
            round,
        )
        .await
        .unwrap();
        assert_eq!(result.verdict, PluginVerdict::Success);
        assert_eq!(result.output["response"]["summary"], "observed desktop");
        assert_eq!(result.output["parts"].as_array().unwrap().len(), 1);
        let contents = ToolResultContent::from_tool_output(result.output.to_string());
        assert_eq!(contents.len(), 2);
        assert!(matches!(contents[0], ToolResultContent::Text(_)));
        assert!(matches!(contents[1], ToolResultContent::Image(_)));
    }

    #[nuclei::test]
    async fn forwarded_image_merge_preserves_writes_siblings_placeholders_and_rolls_back_oversize()
    {
        use crate::test_support::doubles::PayloadToolEffects;
        use gents_protocol::message::ToolResultContent;

        let img = "B".repeat(64);
        let child_with_extra = json!({
            "response": {"ok": true},
            "parts": [{"type": "image", "mimeType": "image/png", "data": img, "extra": "dropped"}]
        })
        .to_string();
        let parent = gents_loop::tool::ToolCallEnvelope::default()
            .with_effects(Some(
                Arc::new(PayloadToolEffects(child_with_extra)) as Arc<dyn ToolEffectDispatcher>
            ));

        let mut session = Session::for_call(true, &parent).unwrap();
        let res = session.call("darwin", Map::new()).await.unwrap();
        assert_eq!(res["result"]["parts"][0]["forwarded_part"], json!(0));
        let mut outcome = PluginOutcome {
            verdict: PluginVerdict::Success,
            output: json!({"summary": "done", "writes": [{"collection": "Note", "op": "create"}]}),
            diagnostics: String::new(),
            fuel_used: 1,
            wall_ms: 0,
        };
        session.attach_forwarded_parts(&mut outcome);
        assert!(outcome.output.get("writes").is_some());
        assert!(outcome.output["response"].get("writes").is_none());
        assert_eq!(outcome.output["response"]["summary"], "done");
        assert!(outcome.output["parts"][0].get("extra").is_none());

        let mut session = Session::for_call(true, &parent).unwrap();
        let res = session.call("darwin", Map::new()).await.unwrap();
        let placeholder = res["result"]["parts"][0].clone();
        let mut outcome = PluginOutcome {
            verdict: PluginVerdict::Success,
            output: json!({"summary": "kept", "parts": [placeholder]}),
            diagnostics: String::new(),
            fuel_used: 1,
            wall_ms: 0,
        };
        session.attach_forwarded_parts(&mut outcome);
        assert_eq!(outcome.output["response"]["summary"], "kept");
        assert_eq!(outcome.output["parts"].as_array().unwrap().len(), 1);
        let contents = ToolResultContent::from_tool_output(outcome.output.to_string());
        assert_eq!(contents.len(), 2);

        let mut session = Session::for_call(true, &parent).unwrap();
        let _ = session.call("darwin", Map::new()).await.unwrap();
        let mut failed = PluginOutcome {
            verdict: PluginVerdict::Failed,
            output: json!({"error": "boom"}),
            diagnostics: String::new(),
            fuel_used: 1,
            wall_ms: 0,
        };
        session.attach_forwarded_parts(&mut failed);
        assert!(failed.output.get("parts").is_none());

        let huge_text_with_image = json!({
            "response": {"blob": "X".repeat(MAX_PAYLOAD_BYTES + 1024)},
            "parts": [{"type": "image", "mimeType": "image/jpeg", "data": "QUJD"}]
        })
        .to_string();
        let oversize_parent =
            gents_loop::tool::ToolCallEnvelope::default()
                .with_effects(Some(Arc::new(PayloadToolEffects(huge_text_with_image))
                    as Arc<dyn ToolEffectDispatcher>));
        let mut session = Session::for_call(true, &oversize_parent).unwrap();
        let answer = session.call("darwin", Map::new()).await.unwrap();
        assert!(answer["error"].as_str().unwrap().contains("exceeds"));
        let mut ok_outcome = PluginOutcome {
            verdict: PluginVerdict::Success,
            output: json!({"ok": true}),
            diagnostics: String::new(),
            fuel_used: 1,
            wall_ms: 0,
        };
        session.attach_forwarded_parts(&mut ok_outcome);
        assert!(ok_outcome.output.get("parts").is_none());

        // Bare parent image with top-level `writes` preserves `writes` at top level.
        let mut session = Session::for_call(true, &parent).unwrap();
        let _ = session.call("darwin", Map::new()).await.unwrap();
        let mut bare_with_writes = PluginOutcome {
            verdict: PluginVerdict::Success,
            output: json!({
                "type": "image",
                "mimeType": "image/png",
                "data": "QQ==",
                "writes": [{"collection": "Note", "op": "insert", "fields": {}}]
            }),
            diagnostics: String::new(),
            fuel_used: 1,
            wall_ms: 0,
        };
        session.attach_forwarded_parts(&mut bare_with_writes);
        assert!(bare_with_writes.output.get("writes").is_some());
        assert!(bare_with_writes.output["parts"][0].get("writes").is_none());
        assert_eq!(
            bare_with_writes.output["parts"].as_array().unwrap().len(),
            2
        );

        // Parent's own parts (even > MAX_FORWARDED_PARTS and with custom omitted_reason) are never truncated.
        let mut session = Session::for_call(true, &parent).unwrap();
        let _ = session.call("darwin", Map::new()).await.unwrap();
        let mut many_parts: Vec<Value> = (0..10)
            .map(|idx| json!({"type": "text", "text": format!("part-{idx}")}))
            .collect();
        many_parts.push(json!({"type": "note", "omitted_reason": "user_redacted"}));
        let mut outcome = PluginOutcome {
            verdict: PluginVerdict::Success,
            output: json!({"parts": many_parts}),
            diagnostics: String::new(),
            fuel_used: 1,
            wall_ms: 0,
        };
        session.attach_forwarded_parts(&mut outcome);
        let merged_parts = outcome.output["parts"].as_array().unwrap();
        assert_eq!(merged_parts.len(), 12);
        assert_eq!(merged_parts[10]["omitted_reason"], "user_redacted");
        assert_eq!(merged_parts[11]["type"], "image");

        // An image-like object with sibling fields (such as "response") wraps instead of dropping siblings.
        let mut session = Session::for_call(true, &parent).unwrap();
        let _ = session.call("darwin", Map::new()).await.unwrap();
        let mut image_with_sibling = PluginOutcome {
            verdict: PluginVerdict::Success,
            output: json!({
                "type": "image",
                "mimeType": "image/png",
                "data": "QQ==",
                "response": {"kept": true}
            }),
            diagnostics: String::new(),
            fuel_used: 1,
            wall_ms: 0,
        };
        session.attach_forwarded_parts(&mut image_with_sibling);
        assert_eq!(
            image_with_sibling.output["response"]["response"]["kept"],
            json!(true)
        );
        assert_eq!(
            image_with_sibling.output["parts"].as_array().unwrap().len(),
            1
        );

        // Plugins without a data grant keep their own "writes" field inside "response".
        let mut session = Session::for_call(true, &parent).unwrap();
        session.set_preserve_writes(false);
        let _ = session.call("darwin", Map::new()).await.unwrap();
        let mut no_grant_writes = PluginOutcome {
            verdict: PluginVerdict::Success,
            output: json!({"summary": "ok", "writes": ["user-data"]}),
            diagnostics: String::new(),
            fuel_used: 1,
            wall_ms: 0,
        };
        session.attach_forwarded_parts(&mut no_grant_writes);
        assert!(no_grant_writes.output.get("writes").is_none());
        assert_eq!(
            no_grant_writes.output["response"]["writes"],
            json!(["user-data"])
        );

        // Outer byte cap refuses pathological child payloads before JSON parsing.
        let pathological = format!(
            "{{\"type\":\"image\",\"pad\":\"{}\"}}",
            "X".repeat(MAX_CHILD_IMAGE_ENVELOPE_BYTES + 16)
        );
        let pathological_parent =
            gents_loop::tool::ToolCallEnvelope::default()
                .with_effects(Some(
                    Arc::new(PayloadToolEffects(pathological)) as Arc<dyn ToolEffectDispatcher>
                ));
        let mut session = Session::for_call(true, &pathological_parent).unwrap();
        let answer = session.call("darwin", Map::new()).await.unwrap();
        assert!(answer["error"].as_str().unwrap().contains("exceeds"));
    }
}

#[cfg(test)]
mod conformance {
    use super::{
        admit_forwarded_part, available, merge_forwarded_parts, structured_by_default,
        MergeForwardedPlan, ParentOutputShape,
    };

    #[test]
    fn plugin_call_availability_matches_the_lean_model() {
        gents_lean_vocab::families::tool_policy_plugin_calls_available::replay(|i| {
            available(i.selected_grant, i.live_dispatcher)
        });
    }

    #[test]
    fn structured_result_default_matches_the_lean_model() {
        gents_lean_vocab::families::tool_policy_plugin_calls_structured_by_default::replay(|i| {
            structured_by_default(i.offered, i.chosen)
        });
    }

    #[test]
    fn merge_forwarded_parts_matches_the_lean_model() {
        gents_lean_vocab::families::tool_policy_plugin_calls_merge_forwarded_parts::replay::<
            MergeForwardedPlan,
            ParentOutputShape,
        >(|i| merge_forwarded_parts(i.parent_success, i.has_forwarded, i.shape));
    }

    #[test]
    fn admit_forwarded_part_matches_the_lean_model() {
        gents_lean_vocab::families::tool_policy_plugin_calls_admit_forwarded_part_cases::replay(
            |i| {
                admit_forwarded_part(
                    usize::try_from(i.current_count).unwrap(),
                    usize::try_from(i.current_bytes).unwrap(),
                    usize::try_from(i.part_bytes).unwrap(),
                )
            },
        );
    }
}
