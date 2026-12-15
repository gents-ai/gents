use serde::{Deserialize, Serialize};

pub const QUESTION_MIN_OPTIONS: usize = 2;
pub const QUESTION_MAX_OPTIONS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionOption {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    pub prompt: String,
    #[serde(default)]
    pub options: Vec<QuestionOption>,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default)]
    pub allow_free_text: bool,
    #[serde(default)]
    pub optional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_order: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionResponse {
    #[serde(default)]
    pub option_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_text: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skip: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QuestionError {
    #[error("question prompt must not be empty")]
    EmptyPrompt,
    #[error("question needs {QUESTION_MIN_OPTIONS}-{QUESTION_MAX_OPTIONS} options, or no options with allow_free_text")]
    OptionCount,
    #[error("question option ids and labels must be non-empty")]
    EmptyOption,
    #[error("question option id {0:?} is duplicated")]
    DuplicateOption(String),
    #[error("an option prompt needs non-empty text, allow_free_text and a single choice")]
    PromptNotAllowed,
    #[error("recommended_order needs multi_select and lists every option id exactly once")]
    RecommendedOrder,
}

impl Question {
    pub fn validate(&self) -> Result<(), QuestionError> {
        if self.prompt.trim().is_empty() {
            return Err(QuestionError::EmptyPrompt);
        }
        if !((QUESTION_MIN_OPTIONS..=QUESTION_MAX_OPTIONS).contains(&self.options.len())
            || (self.options.is_empty() && self.allow_free_text))
        {
            return Err(QuestionError::OptionCount);
        }
        let mut seen = std::collections::BTreeSet::new();
        for option in &self.options {
            if option.id.trim().is_empty() || option.label.trim().is_empty() {
                return Err(QuestionError::EmptyOption);
            }
            if !seen.insert(option.id.trim()) {
                return Err(QuestionError::DuplicateOption(option.id.clone()));
            }
            if option.prompt.as_deref().is_some_and(|prompt| {
                !self.allow_free_text || self.multi_select || prompt.trim().is_empty()
            }) {
                return Err(QuestionError::PromptNotAllowed);
            }
        }
        if let Some(order) = &self.recommended_order {
            if !self.multi_select
                || self.options.is_empty()
                || order.len() != self.options.len()
                || order
                    .iter()
                    .map(|id| id.trim())
                    .collect::<std::collections::BTreeSet<_>>()
                    != seen
            {
                return Err(QuestionError::RecommendedOrder);
            }
        }
        Ok(())
    }
}
