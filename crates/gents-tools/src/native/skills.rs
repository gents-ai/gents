use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use gents_documents::skills::{
    find_skill, render_activated_skill, skill_label, Skill, SkillToolCeiling,
};
use gents_loop::tool_call_lifecycle::FailureClass;

const MAX_TRACKED_REQUESTS: usize = 32;

#[derive(Debug)]
pub struct LoadSkillError(pub String);

impl std::fmt::Display for LoadSkillError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LoadSkillError {}

#[derive(Debug, serde::Deserialize)]
pub struct LoadSkillArgs {
    pub name: String,
}

type LoadedSkillsByRequest = Arc<Mutex<VecDeque<(String, Vec<String>)>>>;

#[derive(Clone)]
pub struct LoadSkillTool {
    skills: Vec<Skill>,
    ceiling: SkillToolCeiling,
    selection: Option<gents_inference::resolved::SelectedConfiguration>,
    loaded_by_request: LoadedSkillsByRequest,
}

impl LoadSkillTool {
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn new(skills: Vec<Skill>, ceiling: SkillToolCeiling) -> Self {
        Self {
            skills,
            ceiling,
            selection: None,
            loaded_by_request: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    pub fn for_agent(
        skills: Vec<Skill>,
        ceiling: SkillToolCeiling,
        configuration: &gents_inference::resolved::ResolvedConfiguration,
    ) -> Self {
        let selection = match configuration {
            gents_inference::resolved::ResolvedConfiguration::Static => None,
            gents_inference::resolved::ResolvedConfiguration::Documents(selection) => {
                Some(selection.clone())
            }
        };
        Self {
            skills,
            ceiling,
            selection,
            loaded_by_request: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    fn record_load(&self, request_id: &str, skill_id: &str) -> (bool, Vec<String>) {
        let mut guard = self
            .loaded_by_request
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, loaded)) = guard.iter_mut().find(|(id, _)| id == request_id) {
            let already_loaded = loaded.iter().any(|existing| existing == skill_id);
            if !already_loaded {
                loaded.push(skill_id.to_owned());
            }
            return (already_loaded, loaded.clone());
        }
        if guard.len() >= MAX_TRACKED_REQUESTS {
            guard.pop_front();
        }
        let loaded = vec![skill_id.to_owned()];
        guard.push_back((request_id.to_owned(), loaded.clone()));
        (false, loaded)
    }
}

impl gents_loop::tool::Tool for LoadSkillTool {
    const NAME: &'static str = "load_skill";
    type Error = LoadSkillError;
    type Args = LoadSkillArgs;
    type Output = String;

    async fn definition(&self, _prompt: String) -> gents_loop::tool::ToolDefinition {
        gents_loop::tool::ToolDefinition {
            name: Self::NAME.to_string(),
            description: "Load a skill's instructions by name or skill_id. Load a matching skill \
                when entering an unfamiliar platform area or authoring/debugging a resource you \
                have not loaded this session; loaded skills stay verbatim in context, so avoid \
                reloading the same skill within one request. Use tool help for current arguments."
                .to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "The skill name or skill_id from the Skills catalog."
                    }
                },
                "required": ["name"]
            }),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        context: &gents_loop::tool::ToolCallEnvelope,
    ) -> std::result::Result<Self::Output, Self::Error> {
        match find_skill(&self.skills, &args.name) {
            Some(skill) => {
                if let Some(selection) = &self.selection {
                    selection
                        .check_skill(&skill.skill_id)
                        .await
                        .map_err(|_| LoadSkillError("selected skill is unavailable".into()))?;
                }
                let body = render_activated_skill(skill, &self.ceiling);
                if let Some(request_id) = context
                    .runtime()
                    .and_then(|runtime| runtime.request_id.clone())
                {
                    let (already_loaded, loaded) = self.record_load(&request_id, &skill.skill_id);
                    if already_loaded {
                        return Ok(format!(
                            "[Note: `{}` was already loaded earlier in this request (loaded skills: {}). Loaded skill instructions remain verbatim in context unless compacted; avoid reloading unnecessarily.]\n\n{body}",
                            skill_label(skill),
                            loaded.join(", "),
                        ));
                    }
                }
                Ok(body)
            }
            None => {
                if let Some(selection) = &self.selection {
                    selection
                        .check_skills(
                            &self
                                .skills
                                .iter()
                                .map(|skill| skill.skill_id.clone())
                                .collect::<Vec<_>>(),
                        )
                        .await
                        .map_err(|_| LoadSkillError("selected skill is unavailable".into()))?;
                }
                let available = self
                    .skills
                    .iter()
                    .map(|skill| {
                        let label = skill_label(skill);
                        if label == skill.skill_id {
                            label.to_owned()
                        } else {
                            format!("{label} ({})", skill.skill_id)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(LoadSkillError(format!(
                    "No skill named {:?}. Available skills: {available}.",
                    args.name.trim()
                )))
            }
        }
    }

    fn into_dyn_error(error: Self::Error) -> gents_loop::tool::ToolError {
        gents_loop::tool::ToolError::ReportedFailure {
            class: FailureClass::ToolReturnedError,
            text: error.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_loop::tool::Tool;
    use gents_loop::tool_call_lifecycle::runtime::{
        CurrentToolRuntimeContext, ToolRequestIdentity, ToolScopeEntry,
    };
    use gents_loop::tool_call_lifecycle::ToolOutcome;

    fn sample_tool() -> LoadSkillTool {
        LoadSkillTool::new(
            vec![Skill {
                skill_id: "gents::living-knowledge".into(),
                node_did: "did:node".into(),
                name: "Living knowledge".into(),
                description: "Knowledge".into(),
                instructions: "Follow the living knowledge rules.".into(),
                source_directory: None,
                tool_refs: Vec::new(),
                covers: Vec::new(),
                display_name: None,
                enabled: true,
            }],
            SkillToolCeiling::default(),
        )
    }

    #[nuclei::test]
    async fn missing_skill_returns_tool_returned_error() {
        let tool = sample_tool();
        let err = tool
            .call(
                LoadSkillArgs {
                    name: "does-not-exist".into(),
                },
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect_err("missing skill must return Err");
        let outcome =
            ToolOutcome::from_dispatch("load_skill", Err(LoadSkillTool::into_dyn_error(err)));
        match outcome {
            ToolOutcome::Failed { class, text, .. } => {
                assert_eq!(class, FailureClass::ToolReturnedError);
                assert!(text.contains("gents::living-knowledge"), "{text}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[nuclei::test]
    async fn duplicate_load_in_same_request_notes_already_loaded() {
        let tool = sample_tool();
        let mut entry = ToolScopeEntry::new(None, nuclei::sync::CancellationToken::new());
        entry.identity = Some(ToolRequestIdentity::new(
            None,
            None,
            None,
            Some("req-42".into()),
        ));
        let envelope = gents_loop::tool::ToolCallEnvelope::new(Some(
            CurrentToolRuntimeContext::entered(None, entry),
        ));
        let first = tool
            .call(
                LoadSkillArgs {
                    name: "living-knowledge".into(),
                },
                &envelope,
            )
            .await
            .expect("slug matches Living knowledge");
        assert!(!first.contains("already loaded earlier"), "{first}");
        let second = tool
            .call(
                LoadSkillArgs {
                    name: "Living knowledge".into(),
                },
                &envelope,
            )
            .await
            .expect("second load succeeds");
        assert!(second.contains("already loaded earlier"), "{second}");
        assert!(
            second.contains("Follow the living knowledge rules."),
            "{second}"
        );
    }
}
