use gents_lean_vocab::families::question_contracts_questions::QuestionOutput;
use gents_protocol::question::{Question, QuestionOption};

fn choice(index: u64) -> String {
    format!("choice-{index}")
}

#[test]
fn a_question_is_valid_exactly_when_the_model_says() {
    gents_lean_vocab::families::question_contracts_questions::replay(|shape| {
        let question = Question {
            prompt: "Which approach?".into(),
            options: shape
                .prompts
                .iter()
                .zip(0..)
                .map(|(prompt, index)| QuestionOption {
                    id: choice(index),
                    label: format!("Choice {index}"),
                    description: None,
                    prompt: prompt.clone(),
                })
                .collect(),
            multi_select: shape.multi_select,
            allow_free_text: shape.free_text,
            optional: shape.optional,
            recommended_order: shape
                .recommended_order
                .as_ref()
                .map(|ranks| ranks.iter().copied().map(choice).collect()),
        };
        QuestionOutput {
            valid: question.validate().is_ok(),
        }
    });
}

#[test]
fn an_answer_is_accepted_exactly_when_the_model_says() {
    use gents_lean_vocab::families::question_contracts_answers::AnswerOutput;
    use gents_protocol::question::QuestionResponse;
    gents_lean_vocab::families::question_contracts_answers::replay(|case| {
        let shape = &case.shape;
        let question = Question {
            prompt: "Which approach?".into(),
            options: (0..shape.prompts.len() as u64)
                .map(|index| QuestionOption {
                    id: choice(index),
                    label: format!("Choice {index}"),
                    description: None,
                    prompt: None,
                })
                .collect(),
            multi_select: shape.multi_select,
            allow_free_text: shape.free_text,
            optional: shape.optional,
            recommended_order: None,
        };
        let answer = QuestionResponse {
            option_ids: (0..case.response.selected).map(choice).collect(),
            free_text: case.response.text.then(|| "My answer".into()),
            skip: case.response.skip,
        };
        AnswerOutput {
            accepted: question.reply_content("Plan", &answer).is_ok(),
        }
    });
}

#[test]
fn the_reply_text_a_model_reads_is_pinned() {
    use gents_protocol::question::QuestionResponse;
    let question: Question = serde_json::from_value(serde_json::json!({
        "prompt": "Which plan?",
        "options": [
            {"id": "small", "label": "Small change"},
            {"id": "large", "label": "Large change"}
        ],
        "allow_free_text": true,
        "optional": true
    }))
    .unwrap();
    let choice = QuestionResponse {
        option_ids: vec!["small".into()],
        ..Default::default()
    };
    assert_eq!(
        question.reply_content("Plan", &choice).unwrap(),
        "Decision on Plan: Small change (small)"
    );
    let free_text = QuestionResponse {
        free_text: Some("Neither; split it".into()),
        ..Default::default()
    };
    assert_eq!(
        question.reply_content("Plan", &free_text).unwrap(),
        "Decision on Plan: Other\n\nNeither; split it"
    );
    let with_note = QuestionResponse {
        option_ids: vec!["large".into()],
        free_text: Some("After the release".into()),
        ..Default::default()
    };
    assert_eq!(
        question.reply_content("Plan", &with_note).unwrap(),
        "Decision on Plan: Large change (large)\n\nAfter the release"
    );
    let skip = QuestionResponse {
        skip: true,
        ..Default::default()
    };
    assert_eq!(
        question.reply_content("Plan", &skip).unwrap(),
        "Skipped optional decision on Plan."
    );
}
