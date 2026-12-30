use serde::{Deserialize, Serialize};

/// The version of the core question contract: the `ask` tool, `Question` and
/// `QuestionAnswer`, and a reply naming a question as its source.
pub const QUESTION_CONTRACT_VERSION: u32 = 1;
pub const STATUS_QUESTION_CONTRACT_FIELD: &str = "question_contract_version";
pub const QUESTION_MIN_OPTIONS: usize = 2;
pub const QUESTION_MAX_OPTIONS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct QuestionOption {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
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
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub recommended_order: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct QuestionResponse {
    #[serde(default, deserialize_with = "crate::row::deserialize_null_default")]
    pub option_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub free_text: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "typescript", ts(as = "Option<bool>", optional))]
    pub skip: bool,
}

/// The response a request carries to a question: the question it answers,
/// the hash of that question as filed, and the response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionReply {
    pub source_doc_id: String,
    pub question_hash: String,
    #[serde(serialize_with = "serialize_stored_response")]
    pub answer: QuestionResponse,
}

/// The store reads an empty nested list back as null, so a signed reply
/// writes it as null.
fn serialize_stored_response<S>(
    response: &QuestionResponse,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    let mut value =
        serde_json::to_value(response).map_err(<S::Error as serde::ser::Error>::custom)?;
    if response.option_ids.is_empty() {
        value["option_ids"] = serde_json::Value::Null;
    }
    value.serialize(serializer)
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
    #[error("answer names unknown option {0:?}")]
    UnknownOption(String),
    #[error("answer repeats option {0:?}")]
    RepeatedSelection(String),
    #[error("answer selects more than one option of a single-select question")]
    MultipleSelected,
    #[error("question does not accept a free-text answer")]
    FreeTextNotAllowed,
    #[error("answer selects nothing; choose an option or write an answer")]
    Empty,
    #[error("answer this question; only an optional question can be skipped")]
    SkipNotAllowed,
    #[error("send either Skip or an answer, not both")]
    SkipHasAnswer,
    #[error("payload is not a question: {0}")]
    Decode(String),
}

impl Question {
    pub fn from_payload(payload: &str) -> Result<Self, QuestionError> {
        let question: Self = serde_json::from_str(payload)
            .map_err(|error| QuestionError::Decode(error.to_string()))?;
        question.validate()?;
        Ok(question)
    }

    pub fn reply_content(
        &self,
        title: &str,
        answer: &QuestionResponse,
    ) -> Result<String, QuestionError> {
        self.validate()?;
        let free_text = answer
            .free_text
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty());
        if answer.skip {
            if !self.optional {
                return Err(QuestionError::SkipNotAllowed);
            }
            if !answer.option_ids.is_empty() || free_text.is_some() {
                return Err(QuestionError::SkipHasAnswer);
            }
            return Ok(format!("Skipped optional decision on {}.", title.trim()));
        }
        if free_text.is_some() && !self.allow_free_text {
            return Err(QuestionError::FreeTextNotAllowed);
        }
        if answer.option_ids.len() > 1 && !self.multi_select {
            return Err(QuestionError::MultipleSelected);
        }
        let mut chosen: Vec<&QuestionOption> = Vec::with_capacity(answer.option_ids.len());
        for id in &answer.option_ids {
            let option = self
                .options
                .iter()
                .find(|option| option.id.trim() == id.trim())
                .ok_or_else(|| QuestionError::UnknownOption(id.clone()))?;
            if chosen.iter().any(|seen| seen.id == option.id) {
                return Err(QuestionError::RepeatedSelection(id.clone()));
            }
            chosen.push(option);
        }
        let choice = match (chosen.is_empty(), free_text) {
            (true, None) => return Err(QuestionError::Empty),
            (true, Some(_)) => "Other".to_owned(),
            (false, _) => chosen
                .iter()
                .map(|option| format!("{} ({})", option.label.trim(), option.id.trim()))
                .collect::<Vec<_>>()
                .join(", "),
        };
        let mut content = format!("Decision on {}: {choice}", title.trim());
        if let Some(note) = free_text {
            content.push_str("\n\n");
            content.push_str(note);
        }
        Ok(content)
    }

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
