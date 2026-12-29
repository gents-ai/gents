use gents_documents::skills::{
    find_skill, render_activated_skill, skill_label, Skill, SkillToolCeiling,
};
use gents_loop::tool_call_lifecycle::FailureClass;

#[derive(Debug, thiserror::Error)]
pub enum LoadSkillError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Unavailable(String),
}

#[derive(Debug, serde::Deserialize)]
pub struct LoadSkillArgs {
    pub name: String,
}

#[derive(Clone)]
pub struct LoadSkillTool {
    skills: Vec<Skill>,
    ceiling: SkillToolCeiling,
    selection: Option<gents_inference::resolved::SelectedConfiguration>,
}

impl LoadSkillTool {
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn new(skills: Vec<Skill>, ceiling: SkillToolCeiling) -> Self {
        Self {
            skills,
            ceiling,
            selection: None,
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
        }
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
        _context: &gents_loop::tool::ToolCallEnvelope,
    ) -> std::result::Result<Self::Output, Self::Error> {
        match find_skill(&self.skills, &args.name) {
            Some(skill) => {
                if let Some(selection) = &self.selection {
                    selection.check_skill(&skill.skill_id).await.map_err(|_| {
                        LoadSkillError::Unavailable("selected skill is unavailable".into())
                    })?;
                }
                Ok(render_activated_skill(skill, &self.ceiling))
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
                        .map_err(|_| {
                            LoadSkillError::Unavailable("selected skill is unavailable".into())
                        })?;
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
                Err(LoadSkillError::NotFound(format!(
                    "No skill named {:?}. Available skills: {available}.",
                    args.name.trim()
                )))
            }
        }
    }

    fn into_dyn_error(error: Self::Error) -> gents_loop::tool::ToolError {
        let (class, text) = match error {
            LoadSkillError::NotFound(text) => (FailureClass::ToolReturnedError, text),
            LoadSkillError::Unavailable(text) => (FailureClass::ServiceUnavailable, text),
        };
        gents_loop::tool::ToolError::ReportedFailure { class, text }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_loop::tool::Tool;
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
    async fn unavailable_skill_error_classifies_as_service_unavailable() {
        let outcome = ToolOutcome::from_dispatch(
            "load_skill",
            Err(LoadSkillTool::into_dyn_error(LoadSkillError::Unavailable(
                "selected skill is unavailable".into(),
            ))),
        );
        match outcome {
            ToolOutcome::Failed { class, .. } => {
                assert_eq!(class, FailureClass::ServiceUnavailable);
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[nuclei::test]
    async fn load_skill_accepts_slug_short_name_and_display_name() {
        let tool = sample_tool();
        let by_slug = tool
            .call(
                LoadSkillArgs {
                    name: "living-knowledge".into(),
                },
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("slug matches Living knowledge");
        assert!(
            by_slug.contains("Follow the living knowledge rules."),
            "{by_slug}"
        );
        let by_name = tool
            .call(
                LoadSkillArgs {
                    name: "Living knowledge".into(),
                },
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("display name matches Living knowledge");
        assert!(
            by_name.contains("Follow the living knowledge rules."),
            "{by_name}"
        );
    }
}
