use gents_store::config_client::account_recovery::{AccountRecoveryError, RecoveryExpectation};

use super::{record_recovery_vote, verify_proposal, RecordedRecoveryVote};
use crate::AccountRecoveryProposal;

fn sample_vote(holder: &str, cut_height: u64) -> RecordedRecoveryVote {
    RecordedRecoveryVote {
        account: "did:key:zAccount".to_owned(),
        genesis: "aa".repeat(32),
        term: 3,
        holder: holder.to_owned(),
        cut_height,
        cut_block: "bb".repeat(32),
    }
}

fn proposal() -> AccountRecoveryProposal {
    serde_json::from_value(serde_json::json!({
        "genesis_id": format!("0x{}", "aa".repeat(32)),
        "term": 3,
        "holder": format!("0x{}", "cc".repeat(32)),
        "cut": {"height": 12, "block": format!("0x{}", "bb".repeat(32))},
    }))
    .expect("a recovery proposal")
}

#[test]
fn recovery_vote_journal_allows_idempotent_retry_and_refuses_conflict_or_corruption() {
    let dir = tempfile::tempdir().expect("tempdir");
    let votes = dir.path().join("account-recovery-votes.json");
    let lock = dir.path().join("account-recovery-votes.lock");

    let first = sample_vote("holder-a", 12);
    record_recovery_vote(&votes, &lock, &first).expect("initial vote persists");
    record_recovery_vote(&votes, &lock, &first).expect("idempotent retry succeeds");

    assert!(matches!(
        record_recovery_vote(&votes, &lock, &sample_vote("holder-b", 12)),
        Err(AccountRecoveryError::ConflictingVote { .. })
    ));
    assert!(matches!(
        record_recovery_vote(&votes, &lock, &sample_vote("holder-a", 13)),
        Err(AccountRecoveryError::ConflictingVote { .. })
    ));

    std::fs::write(&votes, b"{not valid json").expect("corrupt journal");
    assert!(matches!(
        record_recovery_vote(&votes, &lock, &first),
        Err(AccountRecoveryError::DamagedJournal { .. })
    ));
}

#[test]
fn a_proposal_is_signed_only_for_the_expected_home_and_device() {
    let genesis = "aa".repeat(32);
    let holder = "cc".repeat(32);
    let expect = |genesis: Option<&str>, holder: Option<&str>| RecoveryExpectation {
        genesis: genesis.map(str::to_owned),
        holder: holder.map(str::to_owned),
    };
    verify_proposal(
        &proposal(),
        &format!("0x{genesis}"),
        Some(&genesis),
        &expect(Some(&genesis.to_uppercase()), Some(&format!("0x{holder}"))),
    )
    .expect("the expected home and device");
    assert!(matches!(
        verify_proposal(&proposal(), &"dd".repeat(32), None, &expect(None, None)),
        Err(AccountRecoveryError::GenesisMismatch { .. })
    ));
    assert!(matches!(
        verify_proposal(
            &proposal(),
            &genesis,
            None,
            &expect(Some(&"dd".repeat(32)), None)
        ),
        Err(AccountRecoveryError::GenesisMismatch { .. })
    ));
    assert!(matches!(
        verify_proposal(
            &proposal(),
            &genesis,
            Some(&"dd".repeat(32)),
            &expect(None, None)
        ),
        Err(AccountRecoveryError::GenesisMismatch { .. })
    ));
    assert!(matches!(
        verify_proposal(
            &proposal(),
            &genesis,
            None,
            &expect(None, Some(&"00".repeat(32)))
        ),
        Err(AccountRecoveryError::HolderMismatch { .. })
    ));
}

#[cfg(feature = "vera")]
#[test]
fn wire_types_and_signing_digest_match_vera_embedded_term_certificate() {
    let proposal = proposal();
    let term_change = proposal.to_term_change().expect("convert to TermChange");
    assert_eq!(proposal.signing_digest(), term_change.signing_digest());
    assert_eq!(
        AccountRecoveryProposal::from_term_change(term_change),
        proposal
    );

    let proposal_json = serde_json::to_value(proposal).expect("serialize proposal");
    let term_change_json = serde_json::to_value(term_change).expect("serialize term change");
    assert_eq!(proposal_json, term_change_json);

    let signature = [0x42u8; 64];
    let vera_cert = vera_embedded::TermCertificate::by_operators(
        term_change,
        vec![vera_embedded::TermApproval {
            signer: 0,
            signature: signature.into(),
            webauthn: None,
        }],
    );
    let wire_json = serde_json::to_value(&vera_cert).expect("serialize vera certificate");
    let decoded: crate::AccountRecoveryApproval =
        serde_json::from_value(wire_json.clone()).expect("decode into AccountRecoveryApproval");
    assert_eq!(
        serde_json::to_value(&decoded).expect("re-serialize AccountRecoveryApproval"),
        wire_json
    );
}
