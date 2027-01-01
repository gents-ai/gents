use super::*;
use gents_protocol::operations::session::{
    HistorySelectionError, SessionHistoryInput, SessionHistoryPage, SessionOperationError,
    SessionRef,
};
use gents_session::operations::session::history;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{GrantSet, KeyIdentity};
use gents_tools::external_import::types::ExternalSource;

const SESSION: &str = "11111111-2222-3333-4444-555555555555";
const MESSAGES: usize = 50;
const LONG: usize = 31;

fn said(index: usize) -> String {
    if index == LONG {
        return "é1".repeat(12_000);
    }
    format!("Message number {index}.")
}

fn at(index: usize) -> String {
    format!("2026-11-01T10:{index:02}:00Z")
}

fn select(session: &SessionRef) -> SessionHistoryInput {
    SessionHistoryInput {
        session: session.clone(),
        limit: Some(7),
        tail: false,
        from_sequence: None,
        to_sequence: None,
        since: None,
        until: None,
        cursor: None,
        tool_output: false,
        details: false,
    }
}

async fn read_page(access: &ConfigAccess, input: &SessionHistoryInput) -> SessionHistoryPage {
    let page = history(access, input).await.unwrap();
    assert!(page.messages.len() <= 7);
    for message in &page.messages {
        assert!(message.text.chars().count() <= 8_000);
    }
    page
}

async fn read_on(access: &ConfigAccess, mut input: SessionHistoryInput) -> Vec<(u32, String)> {
    let mut read: Vec<(u32, String)> = Vec::new();
    loop {
        let page = read_page(access, &input).await;
        for message in &page.messages {
            match read.last_mut() {
                Some((sequence, text)) if *sequence == message.sequence => {
                    assert_eq!(message.text_offset, Some(text.chars().count()));
                    text.push_str(&message.text);
                }
                last => {
                    assert!(last.is_none_or(|(sequence, _)| *sequence < message.sequence));
                    assert!(message.text_offset.is_none_or(|offset| offset == 0));
                    read.push((message.sequence, message.text.clone()));
                }
            }
        }
        match page.next_cursor {
            Some(cursor) => input.cursor = Some(cursor),
            None => return read,
        }
    }
}

fn texts(page: &SessionHistoryPage) -> Vec<String> {
    page.messages.iter().map(|m| m.text.clone()).collect()
}

#[nuclei::test]
async fn every_message_of_an_imported_session_is_read_once_and_whole() {
    let db = AgentHome::start("import-history").await;
    let fixtures = build_fixture_homes();
    let owner = &db.home.user_access;
    let rows: Vec<String> = (0..MESSAGES)
        .map(|index| {
            let role = if index % 2 == 0 { "user" } else { "assistant" };
            json!({
                "type": role, "sessionId": SESSION, "uuid": format!("m-{index}"),
                "cwd": fixtures.real_repo_dir.to_string_lossy(), "timestamp": at(index),
                "message": {"role": role, "model": "claude-opus-4-6", "content": said(index)},
            })
            .to_string()
        })
        .collect();
    fs::write(&fixtures.claude_session_path, rows.join("\n") + "\n").unwrap();
    let target = ImportTarget {
        node_did: db.node_identity.did(),
        agent_did: db.agent_did(),
        requester_did: Some(db.home.user.did()),
    };
    let options = ImportOptions {
        sources: vec![ExternalSource::Claude],
        include_env: false,
        ..Default::default()
    };
    let report = apply_import(owner, &target, &fixtures.roots, &options, None)
        .await
        .unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    let session = SessionRef {
        node_did: db.node_identity.did().to_owned(),
        session_id: format!("ext:claude:{SESSION}"),
        requester_did: None,
    };
    let read = read_on(owner, select(&session)).await;
    let expected: Vec<String> = (0..MESSAGES).map(said).collect();
    assert_eq!(
        read.iter().map(|(_, text)| text).collect::<Vec<_>>(),
        expected.iter().collect::<Vec<_>>()
    );

    let mut backwards = Vec::new();
    let mut input = SessionHistoryInput {
        tail: true,
        ..select(&session)
    };
    loop {
        let page = read_page(owner, &input).await;
        assert_eq!(page.has_older, page.older_to_sequence.is_some());
        for message in &page.messages {
            let whole = &read[message.sequence as usize - read[0].0 as usize].1;
            assert!(whole.starts_with(&message.text));
            assert_eq!(
                message.text_complete,
                (message.text != *whole).then_some(false)
            );
        }
        backwards.splice(0..0, page.messages.iter().map(|m| m.sequence));
        match page.older_to_sequence {
            Some(older) => input.to_sequence = Some(older),
            None => break,
        }
    }
    assert_eq!(
        backwards,
        read.iter()
            .map(|(sequence, _)| *sequence)
            .collect::<Vec<_>>()
    );
    let long = read[LONG].0;
    let alone = SessionHistoryInput {
        from_sequence: Some(long),
        to_sequence: Some(long),
        ..select(&session)
    };
    assert_eq!(read_on(owner, alone.clone()).await, [(long, said(LONG))]);
    let newest = SessionHistoryInput {
        tail: true,
        limit: Some(2),
        from_sequence: None,
        ..alone.clone()
    };
    let page = history(owner, &newest).await.unwrap();
    let [before, cut] = &page.messages[..] else {
        panic!("{page:?}");
    };
    assert_eq!(before.text, said(LONG - 1));
    assert_eq!((cut.sequence, cut.text_complete), (long, Some(false)));
    let mut rest = SessionHistoryInput {
        cursor: page.next_cursor.clone(),
        ..alone
    };
    let mut whole = cut.text.clone();
    while rest.cursor.is_some() {
        let page = history(owner, &rest).await.unwrap();
        whole.push_str(&page.messages[0].text);
        rest.cursor = page.next_cursor;
    }
    assert_eq!(whole, said(LONG));

    let between = |since: &str, until: &str| SessionHistoryInput {
        since: Some(since.to_owned()),
        until: Some(until.to_owned()),
        ..select(&session)
    };
    for (since, until) in [
        (at(20), at(23)),
        (
            "2026-11-01T12:20:00+02:00".to_owned(),
            "2026-11-01T10:23:00.500Z".to_owned(),
        ),
    ] {
        let page = history(owner, &between(&since, &until)).await.unwrap();
        assert_eq!(texts(&page), [said(20), said(21), said(22)]);
        assert_eq!(page.messages[0].created_at, at(20));
        assert_eq!(page.next_cursor, None);
    }
    let paged = SessionHistoryInput {
        limit: Some(1),
        ..between(&at(LONG - 1), &at(LONG + 2))
    };
    assert_eq!(
        read_on(owner, paged)
            .await
            .into_iter()
            .map(|(_, text)| text)
            .collect::<Vec<_>>(),
        [said(LONG - 1), said(LONG), said(LONG + 1)]
    );
    let newest = SessionHistoryInput {
        tail: true,
        limit: Some(2),
        ..between(&at(20), &at(23))
    };
    let page = history(owner, &newest).await.unwrap();
    assert_eq!(texts(&page), [said(21), said(22)]);
    assert_eq!(page.older_to_sequence, Some(read[20].0));
    let older = SessionHistoryInput {
        to_sequence: page.older_to_sequence,
        ..newest
    };
    let page = history(owner, &older).await.unwrap();
    assert_eq!(texts(&page), [said(20)]);
    assert!(!page.has_older);

    let tool = build_session_history_tool(
        db.node.clone(),
        db.node_identity.did(),
        identity::Did::new(db.agent_did()).unwrap(),
    );
    let told = call_tool(
        tool.as_ref(),
        json!({
            "argv": ["transcript", session.session_id],
            "options": {"since": at(20), "until": at(23)},
        }),
    )
    .await;
    let told: Vec<&str> = told["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["text"].as_str().unwrap())
        .collect();
    assert_eq!(told, [said(20), said(21), said(22)]);

    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("stranger");
    let stranger = nuclei::task::spawn_blocking(move || KeyIdentity::load_or_create(path, None))
        .await
        .unwrap();
    let admin = ConfigAccess::local_as(
        db.node.clone(),
        identity::Did::new(db.node_identity.did()).unwrap(),
    );
    GrantSet::AgentBaseline
        .grant(&admin, &identity::Did::new(stranger.did()).unwrap())
        .await
        .unwrap();
    let refused = history(&db.client_access(&stranger), &select(&session)).await;
    assert!(
        matches!(refused, Err(SessionOperationError::NotFound { .. })),
        "{refused:?}"
    );
    let missing = SessionRef {
        session_id: format!("ext:claude:{}", SESSION.replace('1', "9")),
        ..session.clone()
    };
    let absent = history(&db.client_access(&stranger), &select(&missing)).await;
    assert_eq!(
        refused.unwrap_err().to_string(),
        absent
            .unwrap_err()
            .to_string()
            .replace(&missing.session_id, &session.session_id)
    );
    let refusal = async |input: SessionHistoryInput| match history(owner, &input).await {
        Err(SessionOperationError::HistorySelection(refusal)) => refusal,
        other => panic!("the selection was not refused: {other:?}"),
    };
    use HistorySelectionError as Refusal;
    assert!(matches!(
        refusal(between("yesterday", &at(1))).await,
        Refusal::Time { field: "since", .. }
    ));
    assert!(matches!(
        refusal(between(&at(1), "tomorrow")).await,
        Refusal::Time { field: "until", .. }
    ));
    for until in [at(5), at(4)] {
        assert!(matches!(
            refusal(between(&at(5), &until)).await,
            Refusal::Times
        ));
    }
    for limit in [0, 51] {
        let refused = refusal(SessionHistoryInput {
            limit: Some(limit),
            ..select(&session)
        });
        assert!(matches!(refused.await, Refusal::Limit { .. }));
    }
    let refused = refusal(SessionHistoryInput {
        from_sequence: Some(3),
        to_sequence: Some(2),
        ..select(&session)
    });
    assert!(matches!(refused.await, Refusal::Range { from: 3, to: 2 }));
    for (tail, cursor) in [
        (false, "not a cursor"),
        (true, r#"{"sequence":1,"offset":0}"#),
    ] {
        let refused = refusal(SessionHistoryInput {
            tail,
            cursor: Some(cursor.to_owned()),
            ..select(&session)
        })
        .await;
        match refused {
            Refusal::Cursor => assert!(!tail),
            Refusal::TailWithCursor => assert!(tail),
            other => panic!("{other:?}"),
        }
    }
}
