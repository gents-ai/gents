//! A device acts on a letter only when a listed device signed it for this
//! device and home, within the window and under a new nonce, and approves
//! only a change that names the sender, itself or a listed incumbent nominee; a forged, replayed, stale
//! or misdirected letter is refused, on its own and over the peer transport
//! two nodes share.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use defra_node::Node;

use super::admission::{self, now};
use super::letter::{Answer, Ask, Letter, Sealed};
use super::{admit, fresh, remembered, takes_answer, AskKind, DeviceChannelHandler, Verdict};
use super::{Desk as _, RemoteDevice, PROTOCOL};
use crate::test_support::device_desk::MemoryDesk;
use gents_store::test_support::transport::{
    test_p2p_config, wait_for_listen_addr, TestP2pAdmission,
};

const HOME: &str = "home";

#[test]
fn which_letters_act_matches_the_lean_model() {
    gents_lean_vocab::families::device_channel_admit::replay::<AskKind, Verdict>(|input| {
        admit(
            input.listed,
            input.signed,
            input.addressed,
            input.fresh,
            input.seen,
            input.named,
            input.ask,
        )
    });
}

#[test]
fn who_may_nominate_matches_the_lean_model() {
    gents_lean_vocab::families::device_channel_approval_names::replay(|input| {
        super::approval_names(
            input.sender,
            input.recipient,
            input.incumbent,
            input.listed_successor,
        )
    });
}

#[test]
fn which_answers_are_taken_matches_the_lean_model() {
    gents_lean_vocab::families::device_channel_takes_answer::replay(|input| {
        takes_answer(input.signed_by_asked, input.addressed, input.answers_nonce)
    });
}

#[test]
fn the_window_matches_the_lean_model() {
    gents_lean_vocab::families::device_channel_fresh::replay(|input| fresh(input.first, input.now));
    gents_lean_vocab::families::device_channel_remembered::replay(|input| {
        remembered(input.first, input.now)
    });
}

/// An address of a third device of the home.
fn relayed_book_entry() -> crate::RelayedAddress {
    crate::RelayedAddress {
        key: "33".repeat(32),
        address: "third@127.0.0.1:4100".to_owned(),
        vera_address: std::net::SocketAddr::from(([127, 0, 0, 1], 4101)),
        written: 11,
    }
}

/// A term change whose holder is the device with transport key `holder`.
fn change(holder: &str) -> vera_embedded::TermChange {
    serde_json::from_value(serde_json::json!({
        "genesis_id": format!("0x{}", "11".repeat(32)),
        "term": 1,
        "holder": format!("0x{holder}"),
        "cut": {"height": 3, "block": format!("0x{}", "22".repeat(32))},
    }))
    .expect("a term change")
}

/// A letter from `from` to `to` asking `ask`, written at `written`.
fn letter(from: &MemoryDesk, to: &str, ask: Ask, written: u64) -> Letter<Ask> {
    Letter {
        home: HOME.to_owned(),
        from: from.own_key(),
        to: to.to_owned(),
        nonce: admission::nonce(),
        written,
        answers: None,
        body: ask,
    }
}

fn sealed(letter: &Letter<Ask>, signer: &MemoryDesk) -> Vec<u8> {
    Sealed::seal(letter, |bytes| signer.sign(bytes)).expect("a sealed letter")
}

/// What the device `to` answered, after checking that it signed the answer
/// for the letter `asked`.
fn answered(bytes: Option<Vec<u8>>, to: &MemoryDesk, asked: &Letter<Ask>) -> Answer {
    let (answer, signed) = Sealed::parse(&bytes.expect("an answer"))
        .and_then(|sealed| sealed.open::<Answer>())
        .expect("a letter");
    assert!(takes_answer(
        signed && answer.from == to.own_key(),
        answer.to == asked.from && answer.home == HOME,
        answer.answers.as_deref() == Some(asked.nonce.as_str()),
    ));
    answer.body
}

/// Two devices of a home that list each other, and a third listed nowhere.
fn devices() -> (Arc<MemoryDesk>, Arc<MemoryDesk>, MemoryDesk) {
    let asked = Arc::new(MemoryDesk::new(1, HOME));
    let asking = Arc::new(MemoryDesk::new(2, HOME));
    let stranger = MemoryDesk::new(3, HOME);
    asked.list(&asking.own_key());
    asking.list(&asked.own_key());
    (asked, asking, stranger)
}

#[nuclei::test]
async fn a_listed_device_is_answered_once_per_letter() {
    let (asked, asking, _) = devices();
    let handler = DeviceChannelHandler::new(asked.clone());
    let approve = letter(
        &asking,
        &asked.own_key(),
        Ask::ApproveTerm {
            change: change(&asked.own_key()),
        },
        now(),
    );
    let bytes = sealed(&approve, &asking);
    assert!(matches!(
        answered(
            handler.answer(&bytes, now(), "peer").await,
            &asked,
            &approve
        ),
        Answer::Approved { .. }
    ));
    assert_eq!(
        answered(
            handler.answer(&bytes, now(), "peer").await,
            &asked,
            &approve
        ),
        Answer::Refused {
            verdict: Verdict::Replayed
        },
        "a replayed letter is refused"
    );
    assert_eq!(asked.approvals.load(Ordering::SeqCst), 1);
}

#[nuclei::test]
async fn a_forged_stale_misdirected_or_unconcerned_letter_is_refused() {
    let (asked, asking, stranger) = devices();
    let handler = DeviceChannelHandler::new(asked.clone());
    let own = asked.own_key();
    let approve = |holder: &str| Ask::ApproveTerm {
        change: change(holder),
    };
    let takeover = Ask::TakeOver {
        certificate: Box::new(vera_embedded::TermCertificate::by_devices(
            change(&asking.own_key()),
            Vec::new(),
        )),
    };
    let dropped_cases = [
        (
            "signed by another key",
            sealed(&letter(&asking, &own, approve(&own), now()), &stranger),
        ),
        (
            "from a device the home does not list",
            sealed(&letter(&stranger, &own, approve(&own), now()), &stranger),
        ),
    ];
    for (what, bytes) in dropped_cases {
        assert!(
            handler.answer(&bytes, now(), "peer").await.is_none(),
            "an unauthenticated letter ({what}) receives no signed answer"
        );
    }
    let cases = [
        (
            "written long ago",
            sealed(&letter(&asking, &own, approve(&own), now() - 300), &asking),
            Verdict::Stale,
        ),
        (
            "for another device",
            sealed(
                &letter(&asking, &stranger.own_key(), approve(&own), now()),
                &asking,
            ),
            Verdict::Misaddressed,
        ),
        (
            "for a change naming neither device",
            sealed(
                &letter(&asking, &own, approve(&stranger.own_key()), now()),
                &asking,
            ),
            Verdict::NotNamed,
        ),
        (
            "for a takeover by the sender",
            sealed(&letter(&asking, &own, takeover, now()), &asking),
            Verdict::NotNamed,
        ),
    ];
    for (what, bytes, verdict) in cases {
        let (sent, _) = Sealed::parse(&bytes)
            .and_then(|sealed| sealed.open::<Ask>())
            .expect("a letter");
        assert_eq!(
            answered(handler.answer(&bytes, now(), "peer").await, &asked, &sent),
            Answer::Refused { verdict },
            "a letter {what}"
        );
    }
    assert_eq!(asked.approvals.load(Ordering::SeqCst), 0);
    assert_eq!(asked.takeovers.load(Ordering::SeqCst), 0);
}

#[nuclei::test]
async fn transport_requests_for_another_device_are_refused() {
    let (asked, asking, stranger) = devices();
    let handler = DeviceChannelHandler::new(asked.clone());
    let context = vera_embedded::DeviceTransportEnrollmentContext {
        genesis_id: [0; 32],
        device: hex::decode(stranger.own_key()).unwrap().try_into().unwrap(),
        admission: 1,
        sequence: 1,
    };
    let now = now();
    for ask in [
        Ask::TransportEnrollment {
            context: context.clone(),
            retained: None,
        },
        Ask::TransportBinding {
            context,
            evidence: Box::new(serde_json::Value::Null),
        },
    ] {
        let sent = letter(&asking, &asked.own_key(), ask, now);
        let bytes = sealed(&sent, &asking);
        assert_eq!(
            answered(handler.answer(&bytes, now, "peer").await, &asked, &sent),
            Answer::Refused {
                verdict: Verdict::NotNamed
            },
        );
    }
}

async fn serving(directory: &std::path::Path, desk: Arc<dyn super::Desk>) -> Arc<Node> {
    std::fs::create_dir_all(directory).expect("channel node directory");
    Arc::new(
        Node::builder()
            .data_path(directory)
            .with_pinc(test_p2p_config(&TestP2pAdmission::default(), directory))
            .with_stream_protocol(PROTOCOL, Arc::new(DeviceChannelHandler::new(desk)))
            .build()
            .await
            .expect("a node with the channel"),
    )
}

#[nuclei::test(threads = 4)]
async fn an_incumbent_nominates_a_successor_to_three_other_devices_over_the_channel(
) -> anyhow::Result<()> {
    use crate::{DevicePeer as _, TermApprover as _};
    let directory = tempfile::tempdir()?;
    let incumbent = Arc::new(MemoryDesk::new(1, HOME));
    let successor = Arc::new(MemoryDesk::new(2, HOME));
    let third = Arc::new(MemoryDesk::new(3, HOME));
    let fourth = Arc::new(MemoryDesk::new(4, HOME));
    let devices = [&incumbent, &successor, &third, &fourth];
    for device in devices {
        device.set_incumbent(&incumbent.own_key());
        for other in devices {
            device.list(&other.own_key());
        }
    }
    let sending = serving(&directory.path().join("incumbent"), incumbent.clone()).await;
    let change = change(&successor.own_key());
    let mut approvals = vec![vera_embedded::DeviceApproval::sign(
        &incumbent.seed(),
        &change,
    )];
    let mut hybrid_approvals = vec![
        incumbent
            .approve_hybrid_term(&incumbent.own_key(), &change)
            .await?,
    ];
    let mut nodes = vec![sending.clone()];
    for (name, receiver) in [
        ("successor", successor.clone()),
        ("third", third.clone()),
        ("fourth", fourth.clone()),
    ] {
        let asked = serving(&directory.path().join(name), receiver.clone()).await;
        let address = wait_for_listen_addr(&asked).await;
        let remote = RemoteDevice::new(&sending, incumbent.clone(), receiver.own_key(), address);
        approvals.push(remote.approve_term(&change).await?);
        hybrid_approvals.push(remote.approve_hybrid_term(&change).await?);
        nodes.push(asked);
    }
    assert_eq!(approvals.len(), 4);
    for (approval, device) in approvals.iter().zip(devices) {
        assert_eq!(hex::encode(approval.device.as_slice()), device.own_key());
    }
    assert_eq!(hybrid_approvals.len(), 4);
    for (approval, device) in hybrid_approvals.iter().zip(devices) {
        assert_eq!(hex::encode(approval.device.as_slice()), device.own_key());
        assert_eq!(approval.admission, 1);
    }
    hybrid_approvals.sort_unstable_by_key(|approval| approval.device);
    let successor_address = wait_for_listen_addr(&nodes[1]).await;
    let successor_remote = RemoteDevice::new(
        &sending,
        incumbent.clone(),
        successor.own_key(),
        successor_address,
    );
    let certificate = vera_embedded::HybridTermCertificate {
        change,
        devices: hybrid_approvals,
    };
    successor_remote.take_over_hybrid(&certificate).await?;
    assert_eq!(successor.takeovers.load(Ordering::SeqCst), 1);
    let route = successor_remote.hybrid_route([0x43; 32]).await?;
    assert_eq!(serde_json::to_value(route)?["address"], "127.0.0.1:4200");
    assert!(matches!(
        successor_remote.hybrid_route([0; 32]).await,
        Err(crate::ApprovalError::Refused(_))
    ));
    let unlisted = MemoryDesk::new(5, HOME);
    let third_address = wait_for_listen_addr(&nodes[2]).await;
    let third_remote =
        RemoteDevice::new(&sending, incumbent.clone(), third.own_key(), third_address);
    assert!(matches!(
        third_remote
            .ask(Ask::ApproveTerm {
                change: self::change(&unlisted.own_key())
            })
            .await,
        Err(super::ChannelError::Refused(Verdict::NotNamed))
    ));
    assert!(matches!(
        third_remote
            .ask(Ask::ApproveHybridTerm {
                change: self::change(&unlisted.own_key())
            })
            .await,
        Err(super::ChannelError::Refused(Verdict::NotNamed))
    ));
    assert!(matches!(
        third_remote.take_over_hybrid(&certificate).await,
        Err(crate::TakeOverError::Unconfirmed(_))
    ));
    let bystander = RemoteDevice::new(
        &nodes[2],
        third,
        fourth.own_key(),
        wait_for_listen_addr(&nodes[3]).await,
    );
    assert!(matches!(
        bystander.ask(Ask::ApproveTerm { change }).await,
        Err(super::ChannelError::Refused(Verdict::NotNamed))
    ));
    assert!(matches!(
        bystander.ask(Ask::ApproveHybridTerm { change }).await,
        Err(super::ChannelError::Refused(Verdict::NotNamed))
    ));
    for node in nodes {
        node.shutdown().await?;
    }
    Ok(())
}

#[nuclei::test(threads = 4)]
async fn the_largest_hybrid_quorum_certificate_fits_the_signed_device_channel() -> anyhow::Result<()>
{
    use crate::DevicePeer as _;
    let (asked, asking, _) = devices();
    let change = vera_embedded::TermChange {
        term: u64::MAX,
        ..change(&asked.own_key())
    };
    let required = vera_embedded::term_device_quorum(vera_embedded::MAX_TERM_DEVICE_APPROVALS);
    let mut approvals = Vec::new();
    for seed in 1..=required {
        let seed = [u8::try_from(seed)?; 32];
        let pq = vera_crypto::mldsa65::SigningKey::from_seed(&seed);
        approvals.push(vera_embedded::HybridDeviceApproval::sign(
            &seed,
            &change,
            u64::MAX,
            &pq,
            &mut rand::rngs::SysRng,
        )?);
    }
    approvals.sort_unstable_by_key(|approval| approval.device);
    let certificate = vera_embedded::HybridTermCertificate {
        change,
        devices: approvals,
    };
    let request = letter(
        &asking,
        &asked.own_key(),
        Ask::TakeOverHybrid {
            certificate: Box::new(certificate.clone()),
        },
        now(),
    );
    assert!(sealed(&request, &asking).len() <= super::MAX_LETTER);
    let (asked_dir, asking_dir) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let asked_node = serving(asked_dir.path(), asked.clone()).await;
    let asking_node = serving(asking_dir.path(), asking.clone()).await;
    let remote = RemoteDevice::new(
        &asking_node,
        asking,
        asked.own_key(),
        wait_for_listen_addr(&asked_node).await,
    );
    remote.take_over_hybrid(&certificate).await?;
    assert_eq!(asked.takeovers.load(Ordering::SeqCst), 1);
    asked_node.shutdown().await?;
    asking_node.shutdown().await?;
    Ok(())
}

#[nuclei::test(threads = 4)]
async fn letters_travel_between_two_nodes_and_a_replay_is_refused() -> anyhow::Result<()> {
    use crate::{DevicePeer as _, TermApprover as _};
    let (asked, asking, _) = devices();
    asked.hold_address(relayed_book_entry());
    let (asked_dir, asking_dir) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let asked_node = serving(asked_dir.path(), asked.clone()).await;
    let asking_node = serving(asking_dir.path(), asking.clone()).await;
    let peer = wait_for_listen_addr(&asked_node).await;

    let remote = RemoteDevice::new(&asking_node, asking.clone(), asked.own_key(), peer.clone());
    assert_eq!(remote.standing().await?.height, 7);
    let address = wait_for_listen_addr(&asking_node).await;
    let (sender, _) = defra_node::defra_pinc::parse_public_peer_addr(&address)?;
    assert_eq!(
        remote
            .ask(Ask::RefreshAddress {
                address: address.clone(),
                vera_address: None,
            })
            .await?,
        Answer::RefreshedAddress {
            book: vec![relayed_book_entry()],
        },
        "the answer relays the addresses the device asked holds of the others"
    );
    {
        let updates = asked.refreshed_addresses.lock().unwrap();
        let (key, peer, ticket, _) = updates
            .last()
            .expect("the address refresh reached the desk");
        assert_eq!(
            (key.as_str(), peer.as_str(), ticket),
            (asking.own_key().as_str(), sender.as_str(), &address)
        );
    }

    let approval = remote.approve_term(&change(&asked.own_key())).await?;
    assert_eq!(hex::encode(approval.device.as_slice()), asked.own_key());

    let replayed = letter(
        &asking,
        &asked.own_key(),
        Ask::ApproveTerm {
            change: change(&asked.own_key()),
        },
        now(),
    );
    let bytes = sealed(&replayed, &asking);
    let mut answers = Vec::new();
    for _ in 0..2 {
        let (mut send, mut recv) = asking_node
            .open_p2p_stream(&peer, &PROTOCOL, bytes.clone())
            .await?;
        send.finish().await?;
        answers.push(answered(
            Some(recv.read_to_end(super::MAX_LETTER).await?),
            &asked,
            &replayed,
        ));
    }
    assert!(matches!(answers[0], Answer::Approved { .. }), "{answers:?}");
    assert_eq!(
        answers[1],
        Answer::Refused {
            verdict: Verdict::Replayed
        },
        "the same letter sent again over the transport is refused"
    );
    assert_eq!(asked.approvals.load(Ordering::SeqCst), 2);
    asking_node.shutdown().await?;
    asked_node.shutdown().await?;
    Ok(())
}

#[nuclei::test(threads = 4)]
async fn an_unconfirmed_takeover_travels_as_unconfirmed_not_refused() -> anyhow::Result<()> {
    use crate::{DevicePeer as _, TakeOverError};
    let (asked, asking, _) = devices();
    asked.set_unconfirmed_takeover(true);
    let (asked_dir, asking_dir) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let asked_node = serving(asked_dir.path(), asked.clone()).await;
    let asking_node = serving(asking_dir.path(), asking.clone()).await;
    let peer = wait_for_listen_addr(&asked_node).await;

    let remote = RemoteDevice::new(&asking_node, asking.clone(), asked.own_key(), peer);
    let cert = vera_embedded::TermCertificate::by_devices(change(&asked.own_key()), Vec::new());
    let outcome = remote.take_over(&cert).await;
    assert!(
        matches!(outcome, Err(TakeOverError::Unconfirmed(_))),
        "unconfirmed takeover must never degrade into Refused on the wire, got {outcome:?}"
    );
    asking_node.shutdown().await?;
    asked_node.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn accepted_nonces_survive_handler_restart() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let asked = Arc::new(MemoryDesk::new(1, HOME).with_nonces_path(dir.path().join("nonces.json")));
    let asking = Arc::new(MemoryDesk::new(2, HOME));
    asked.list(&asking.own_key());

    let approve = letter(
        &asking,
        &asked.own_key(),
        Ask::ApproveTerm {
            change: change(&asked.own_key()),
        },
        now(),
    );
    let bytes = sealed(&approve, &asking);

    let first = DeviceChannelHandler::new(asked.clone());
    assert!(matches!(
        answered(first.answer(&bytes, now(), "peer").await, &asked, &approve),
        Answer::Approved { .. }
    ));
    drop(first);

    // Simulate a process restart: a fresh handler loads the persisted window.
    let restarted = DeviceChannelHandler::new(asked.clone());
    assert_eq!(
        answered(
            restarted.answer(&bytes, now(), "peer").await,
            &asked,
            &approve
        ),
        Answer::Refused {
            verdict: Verdict::Replayed
        },
        "a still-fresh letter replayed after restart must be refused"
    );
    assert_eq!(asked.approvals.load(Ordering::SeqCst), 1);
    Ok(())
}

#[nuclei::test]
async fn corrupt_nonce_file_fails_closed() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("nonces.json");
    std::fs::write(&path, b"{corrupt json")?;

    let asked = Arc::new(MemoryDesk::new(1, HOME).with_nonces_path(path));
    let asking = Arc::new(MemoryDesk::new(2, HOME));
    let unlisted = Arc::new(MemoryDesk::new(3, HOME));
    asked.list(&asking.own_key());

    let handler = DeviceChannelHandler::new(asked.clone());

    // Unauthenticated letters are still silently dropped.
    let stranger = letter(&unlisted, &asked.own_key(), Ask::Standing, now());
    assert!(
        handler
            .answer(&sealed(&stranger, &unlisted), now(), "peer")
            .await
            .is_none(),
        "unauthenticated letters must still be dropped when nonce storage is corrupt"
    );

    // Authenticated letters must be declined and MUST NOT execute `approve_term`.
    let approve = letter(
        &asking,
        &asked.own_key(),
        Ask::ApproveTerm {
            change: change(&asked.own_key()),
        },
        now(),
    );
    let reply = answered(
        handler
            .answer(&sealed(&approve, &asking), now(), "peer")
            .await,
        &asked,
        &approve,
    );
    assert!(
        matches!(reply, Answer::Declined { .. }),
        "corrupt nonce store must decline authenticated letters instead of opening a replay window, got {reply:?}"
    );
    assert_eq!(asked.approvals.load(Ordering::SeqCst), 0);
    Ok(())
}

mod catch_up;
