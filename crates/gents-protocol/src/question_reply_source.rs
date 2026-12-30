/// Identify a question reply from the request's recorded source and its
/// signed evidence (Lean `ClientShell.QuestionReply.source`): a reply answers
/// the question both name, and a request without evidence answers nothing.
pub fn question_reply_source<'a>(
    person: bool,
    request_source: Option<&'a str>,
    evidence_source: Option<&str>,
) -> Option<&'a str> {
    if !person {
        return None;
    }
    match (request_source, evidence_source) {
        (Some(request), Some(evidence)) if !request.is_empty() && request == evidence => {
            Some(request)
        }
        _ => None,
    }
}

#[cfg(test)]
mod conformance {
    #[test]
    fn generated_question_reply_source_cases_preserve_attribution() {
        gents_lean_vocab::families::question_reply_source::replay(|i| {
            gents_lean_vocab::families::question_reply_source::QuestionOutput {
                source: super::question_reply_source(
                    i.person,
                    i.request_source.as_deref(),
                    i.evidence_source.as_deref(),
                )
                .map(str::to_owned),
            }
        });
    }
}
