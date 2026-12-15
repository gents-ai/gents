/// Lean `Question.Addressee.Admission`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Admission {
    Client,
    AutomatedTrigger,
    LocalControl,
    Other,
}

/// Lean `Question.Addressee.Hop`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Hop {
    pub(crate) admission: Admission,
    pub(crate) signer: String,
}

/// Lean `Question.Addressee.LineageRoot`.
pub(crate) enum LineageRoot<'a> {
    Signed(&'a str),
    AutomatedTrigger,
    Other,
}

/// Lean `Question.Addressee.lineageRoot`: the first admission past the
/// filing request's continuations.
pub(crate) fn lineage_root(lineage: &[Hop]) -> LineageRoot<'_> {
    match lineage
        .iter()
        .find(|hop| hop.admission != Admission::LocalControl)
    {
        Some(Hop {
            admission: Admission::Client,
            signer,
        }) => LineageRoot::Signed(signer),
        Some(Hop {
            admission: Admission::AutomatedTrigger,
            ..
        }) => LineageRoot::AutomatedTrigger,
        _ => LineageRoot::Other,
    }
}

/// Lean `Question.Addressee.addressee`: the filing request's
/// admitted signer; for a continuation, the signer of its lineage's root; for
/// a run a trigger started, the Node's owner; else no one. `lineage` holds the
/// filing request's admission, then its parents'.
pub(crate) fn filing_recipient(
    claimed_signer: Option<&str>,
    lineage: &[Hop],
    node_owner: Option<&str>,
) -> Option<String> {
    let continues = lineage
        .first()
        .is_some_and(|hop| hop.admission == Admission::LocalControl);
    match (claimed_signer, lineage_root(lineage)) {
        (Some(signer), _) => Some(signer.to_owned()),
        (None, LineageRoot::AutomatedTrigger) => node_owner.map(str::to_owned),
        (None, LineageRoot::Signed(signer)) if continues => Some(signer.to_owned()),
        (None, _) => None,
    }
}

#[cfg(test)]
mod conformance {
    use super::{filing_recipient, Admission, Hop};

    #[test]
    fn a_question_is_addressed_as_the_model_says() {
        gents_lean_vocab::families::question_access_filing::replay::<Admission>(|input| {
            let lineage: Vec<Hop> = input
                .lineage
                .iter()
                .map(|hop| Hop {
                    admission: hop.admission,
                    signer: hop.signer.clone(),
                })
                .collect();
            filing_recipient(
                input.claimed_signer.as_deref(),
                &lineage,
                input.node_owner.as_deref(),
            )
        });
    }
}
