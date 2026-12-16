namespace ProviderControlMarkup

/-- DeepSeek's special tokens open with `<｜` (U+FF5C FULLWIDTH VERTICAL LINE),
including the DSML tool-call block (`<｜DSML｜function_calls>`) and the older
`<｜tool▁calls▁begin｜>`. External premise: an OpenAI-compatible Chat
Completions server may return these tokens as message content when it does
not parse the model's tool call, and no ordinary prose contains the opener. -/
def opener : String := "<｜"

/-- Text carrying a provider control token is wire markup, not model prose. -/
def isControlMarkup (text : String) : Bool := (text.splitOn opener).length > 1

theorem dsml_tool_call_is_markup : isControlMarkup "<｜DSML｜function_calls>" = true := by
  native_decide

theorem prose_is_not_markup : isControlMarkup "Fix the <b> tag | pipe" = false := by
  native_decide

end ProviderControlMarkup
