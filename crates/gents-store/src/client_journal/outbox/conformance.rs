use super::*;

fn token(reservation: Reservation) -> String {
    serde_json::to_value(reservation)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn authored_outbox_transitions_follow_the_model() {
    gents_lean_vocab::families::client_authored_outbox_reserve::replay(|input| {
        reserve_decision(
            input.local_signer,
            input.binding_valid,
            input.retained_exists,
            input.same,
            input.taken_back,
        )
    });
    for case in gents_lean_vocab::families::client_delegation_outbox_preparation::cases() {
        let input = &case.input;
        case.check(token(prepare_decision(
            input.binding_matches,
            input.pending,
            input.retained_exists,
            input.same,
        )));
    }
    for case in gents_lean_vocab::families::client_authored_outbox_acknowledge::cases() {
        let input = &case.input;
        case.check(acknowledges(input.binding_matches, input.runtime_confirmed));
    }
    for case in
        gents_lean_vocab::families::client_authored_outbox_requires_retained_chat_binding::cases()
    {
        let input = &case.input;
        case.check(requires_retained_chat_binding(
            input.ordinary,
            input.local_binding,
        ));
    }
    for case in gents_lean_vocab::families::client_delegation_outbox_selection::cases() {
        let input = &case.input;
        let pending = input
            .pending
            .iter()
            .map(|send| SavedSend {
                id: send.id.clone(),
                has_files: send.has_files,
            })
            .collect::<Vec<_>>();
        case.check(select(&pending, input.takes_files, input.steer.as_deref()).map(str::to_owned));
    }
    gents_lean_vocab::families::client_authored_outbox_withdraw::replay(|input| {
        withdraw_decision(
            input.binding_matches,
            input.retained_exists,
            input.pending,
            input.taken_back,
            input.sent,
        )
    });
}
