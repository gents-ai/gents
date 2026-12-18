use super::*;
use crate::identity::NodeIdentity as _;
use crate::local::store_key::StoreKey;
use gents_protocol::{
    authored_submission::AuthoredGoal, goal_control::GoalOperation,
    operations::request::MessageSendInput,
};

#[nuclei::test]
async fn offline_authored_intents_retain_order_binding_and_preparation_after_reopen(
) -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let client =
        crate::identity::KeyIdentity::load_or_create(home.path().join("client.key"), None)?;
    let data = home.path().join("journal");
    let key = StoreKey::generate_for_test();
    let open = || ClientJournalStore::open(&data, client.did(), key.clone_for_test(), None);
    let store = open().await?;
    let chat = AuthoredSubmission::Chat(Box::new(MessageSendInput {
        node_did: "did:test:offline-runtime".into(),
        session_id: Some("offline-session".into()),
        request_id: Some("offline-chat".into()),
        content: "Continue this work after reconnect".into(),
        ..Default::default()
    }));
    let goal = AuthoredSubmission::Goal(Box::new(AuthoredGoal {
        node_did: chat.node_did().into(),
        command_id: "offline-goal".into(),
        session_id: "offline-session".into(),
        session_doc_id: None,
        expected: None,
        operation: GoalOperation::Create {
            objective: "Finish the retained work".into(),
            token_budget: None,
        },
        agent_did: None,
        input: Default::default(),
    }));
    let first = reserve(&store, client.did(), &chat).await?;
    let second = reserve(&store, client.did(), &goal).await?;
    assert!(first.ordinal < second.ordinal);
    assert_eq!(
        reserve(&store, client.did(), &chat).await?.ordinal,
        first.ordinal
    );
    let mut changed = chat.clone();
    if let AuthoredSubmission::Chat(input) = &mut changed {
        input.content = "Different authored content".into();
    }
    assert!(matches!(
        reserve(&store, client.did(), &changed).await,
        Err(OutboxError::Binding)
    ));
    assert!(!acknowledge(&store, &first, false).await?);
    let staged = prepare(&store, &second, "exact retained signed preparation").await?;
    assert!(matches!(
        prepare(&store, &staged, "replacement preparation").await,
        Err(OutboxError::Binding)
    ));
    let before = pending(&store, client.did(), chat.node_did()).await?;
    assert_eq!(
        before
            .iter()
            .map(|record| record.submission_id.as_str())
            .collect::<Vec<_>>(),
        vec!["offline-chat", "offline-goal"]
    );
    assert_eq!(
        next(&before, Some(true), Some("offline-goal"))
            .unwrap()
            .submission_id,
        second.submission_id
    );
    assert_eq!(
        pending(&store, client.did(), chat.node_did()).await?.len(),
        2
    );
    store.close().await;
    drop(store);

    let store = open().await?;
    let restored = pending(&store, client.did(), chat.node_did()).await?;
    assert_eq!(
        restored
            .iter()
            .map(|record| record.ordinal)
            .collect::<Vec<_>>(),
        before
            .iter()
            .map(|record| record.ordinal)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        restored[1].prepared.as_deref(),
        Some("exact retained signed preparation")
    );
    assert_eq!(
        serde_json::to_value(restored[0].authored()?)?,
        serde_json::to_value(&chat)?
    );
    let mut unrelated = restored[0].clone();
    unrelated.digest = restored[1].digest.clone();
    assert!(!acknowledge(&store, &unrelated, true).await?);
    assert!(acknowledge(&store, &restored[0], true).await?);
    assert_eq!(
        next(
            &pending(&store, client.did(), chat.node_did()).await?,
            Some(true),
            None
        )
        .unwrap()
        .submission_id,
        second.submission_id
    );
    let confirmed = reserve(&store, client.did(), &chat).await?;
    assert!(!confirmed.pending);
    assert!(confirmed.payload.is_none());
    assert!(confirmed.prepared.is_none());
    assert!(matches!(
        reserve(&store, client.did(), &changed).await,
        Err(OutboxError::Binding)
    ));

    let take_back =
        async |client: &str, id: &str| withdraw(&store, client, chat.node_did(), id).await;
    let other = crate::identity::KeyIdentity::load_or_create(home.path().join("other.key"), None)?;
    assert!(take_back(other.did(), "offline-goal").await.is_err());
    assert_eq!(
        take_back(client.did(), "offline-chat").await?,
        Withdrawal::Delivered
    );
    let kept = async |id: &str| lookup(&store, client.did(), chat.node_did(), id).await;
    assert!(kept("offline-chat").await?.is_some());
    assert!(kept("offline-goal").await?.is_some());
    for _ in 0..2 {
        assert_eq!(
            take_back(client.did(), "offline-goal").await?,
            Withdrawal::InDoubt
        );
        let tombstone = kept("offline-goal")
            .await?
            .expect("the identity stays taken back");
        assert!(!tombstone.pending && tombstone.payload.is_none());
    }
    assert!(matches!(
        reserve(&store, client.did(), &goal).await,
        Err(OutboxError::Withdrawn)
    ));
    let mut early = chat.clone();
    if let AuthoredSubmission::Chat(input) = &mut early {
        input.request_id = Some("never-saved".into());
    }
    for _ in 0..2 {
        assert_eq!(
            take_back(client.did(), "never-saved").await?,
            Withdrawal::Withdrawn
        );
    }
    assert!(matches!(
        reserve(&store, client.did(), &early).await,
        Err(OutboxError::Withdrawn)
    ));
    store.close().await;
    Ok(())
}
