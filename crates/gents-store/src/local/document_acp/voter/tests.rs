use vera_embedded::{AdministrativeCommand, AdministrativeRequest};

use super::{fits, Unfit};

const GENESIS: [u8; 32] = [7; 32];
const DEVICE: [u8; 32] = [9; 32];

fn request(command: AdministrativeCommand) -> AdministrativeRequest {
    AdministrativeRequest {
        genesis_id: GENESIS,
        sequence: 3,
        expires_at: 100,
        command,
    }
}

#[test]
fn an_enrolment_of_another_home_is_not_put_before_the_account() {
    let request = request(AdministrativeCommand::EnrollDeviceVoterKey(Vec::new()));
    assert_eq!(fits(&request, [8; 32], DEVICE, 100), Err(Unfit::OtherHome));
}

#[test]
fn an_enrolment_that_outlives_what_was_asked_is_not_put_before_the_account() {
    let request = request(AdministrativeCommand::EnrollDeviceVoterKey(Vec::new()));
    assert_eq!(fits(&request, GENESIS, DEVICE, 99), Err(Unfit::Outlives));
}

#[test]
fn bytes_that_are_no_enrolment_are_not_put_before_the_account() {
    let request = request(AdministrativeCommand::EnrollDeviceVoterKey(vec![1, 2, 3]));
    assert_eq!(
        fits(&request, GENESIS, DEVICE, 100),
        Err(Unfit::OtherCommand)
    );
}
