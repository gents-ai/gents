use vera_embedded::{AdministrativeCommand, AdministrativeRequest, DeviceVoterEnrollment};

use super::{fits, matches_certified, Unfit};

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

#[test]
fn a_certified_enrollment_must_match_the_admission_and_held_key() -> anyhow::Result<()> {
    use vera_crypto::mldsa65::SigningKey;
    let key = SigningKey::from_seed(&[3; 32]);
    let another = SigningKey::from_seed(&[4; 32]);
    let enrollment =
        DeviceVoterEnrollment::sign(&GENESIS, 3, DEVICE, 7, &key, &mut rand::rngs::SysRng)?;
    let request = request(AdministrativeCommand::EnrollDeviceVoterKey(
        enrollment.encode(),
    ));
    let requested = fits(&request, GENESIS, DEVICE, 100)?;
    assert_eq!(
        matches_certified(&requested, &GENESIS, 7, &key.public_key()),
        Ok(())
    );
    assert_eq!(
        matches_certified(&requested, &GENESIS, 8, &key.public_key()),
        Err(Unfit::InstalledOther)
    );
    assert_eq!(
        matches_certified(&requested, &GENESIS, 7, &another.public_key()),
        Err(Unfit::InstalledOther)
    );
    assert_eq!(
        matches_certified(&requested, &[8; 32], 7, &key.public_key()),
        Err(Unfit::InstalledOther)
    );
    let mut wrong_sequence = request;
    wrong_sequence.sequence = 4;
    assert_eq!(
        fits(&wrong_sequence, GENESIS, DEVICE, 100),
        Err(Unfit::InvalidProof)
    );
    Ok(())
}
