#[cfg(test)]
mod conformance {
    use crate::session::mailbox::recipient::{filing_recipient, Admission, Hop};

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
