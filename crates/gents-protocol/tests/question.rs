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
