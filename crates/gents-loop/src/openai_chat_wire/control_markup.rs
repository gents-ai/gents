const OPENER: &str = "<｜";

/// Lean: `ProviderControlMarkup.isControlMarkup`. External premise: an
/// OpenAI-compatible Chat Completions server for DeepSeek may return the
/// model's special tokens, such as a DSML tool-call block, as message content.
pub fn is_control_markup(text: &str) -> bool {
    text.contains(OPENER)
}
