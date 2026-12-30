use std::io::Write;

use gents_session::test_support::AgentHome;
use gents_store::config_client::{count_statements, ConfigApplyTxn, StatementCounts};
use gents_store::identity::NodeIdentity as _;
use serde_json::{json, Value};

use super::types::ImportApplyReport;
use super::{apply_import, ImportOptions, ImportRoots, ImportTarget};

const TURNS: usize = 600;
const ASSISTANT_TURNS: usize = TURNS / 2;
const UNIT_TURNS_BOUND: usize = 3;

struct Session {
    dir: tempfile::TempDir,
}

impl Session {
    fn new(turns: usize) -> anyhow::Result<Self> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir_all(dir.path().join("projects/-bulk"))?;
        let session = Self { dir };
        session.append(0..turns, |_| None)?;
        Ok(session)
    }

    fn append(
        &self,
        turns: std::ops::Range<usize>,
        text: impl Fn(usize) -> Option<String>,
    ) -> anyhow::Result<()> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.path().join("projects/-bulk/bulk.jsonl"))?;
        let mut file = std::io::BufWriter::new(file);
        for turn in turns {
            let message = if turn % 2 == 0 {
                let content =
                    text(turn).unwrap_or_else(|| format!("Question {turn} about the import."));
                json!({"role": "user", "content": content})
            } else {
                let content =
                    text(turn).unwrap_or_else(|| format!("Answer {turn} about the import."));
                json!({
                    "role": "assistant",
                    "id": format!("msg-{turn}"),
                    "model": "fixture",
                    "content": content,
                    "usage": {"input_tokens": 120, "output_tokens": 30}
                })
            };
            let line = json!({
                "type": message["role"],
                "message": message,
                "sessionId": "bulk-session",
                "uuid": format!("bulk-{turn}"),
                "cwd": self.dir.path(),
                "timestamp": format!("2026-12-01T12:{:02}:{:02}Z", turn / 60, turn % 60)
            });
            writeln!(file, "{line}")?;
        }
        file.flush()?;
        Ok(())
    }

    async fn import(&self, home: &AgentHome) -> anyhow::Result<ImportApplyReport> {
        self.run(home, false).await
    }

    async fn import_forced(&self, home: &AgentHome) -> anyhow::Result<ImportApplyReport> {
        self.run(home, true).await
    }

    async fn run(&self, home: &AgentHome, force: bool) -> anyhow::Result<ImportApplyReport> {
        let roots = ImportRoots {
            claude_dir: Some(self.dir.path().to_owned()),
            ..Default::default()
        };
        let options = ImportOptions {
            include_env: false,
            include_tmp: true,
            force,
            ..Default::default()
        };
        let target = ImportTarget {
            node_did: home.home.node_did(),
            agent_did: home.agent_did(),
            requester_did: Some(home.home.user.did()),
        };
        Ok(apply_import(&home.home.user_access, &target, &roots, &options, None).await?)
    }
}

async fn rows(home: &AgentHome, collection: &str, field: &str) -> anyhow::Result<Vec<Value>> {
    let query = format!("query {{ {collection} {{ {field} }} }}");
    let response = home
        .home
        .user_access
        .execute_with_variables(&query, &json!({}))
        .await?;
    Ok(response["data"][collection]
        .as_array()
        .cloned()
        .unwrap_or_default())
}

#[derive(Debug, PartialEq, Eq)]
struct Stored {
    sequences: Vec<u64>,
    calls: usize,
    chunk_hashes: Vec<String>,
    cursors: Vec<(String, i64)>,
}

async fn stored(home: &AgentHome) -> anyhow::Result<Stored> {
    let mut sequences: Vec<u64> = rows(home, "AgentMessage", "sequence")
        .await?
        .iter()
        .map(|row| row["sequence"].as_u64().expect("sequence"))
        .collect();
    sequences.sort_unstable();
    let mut chunk_hashes: Vec<String> = rows(home, "SessionSearchChunk", "content_hash")
        .await?
        .iter()
        .map(|row| row["content_hash"].as_str().expect("hash").to_owned())
        .collect();
    chunk_hashes.sort_unstable();
    let cursors = rows(home, "ExternalImportCursor", "status last_step_index")
        .await?
        .iter()
        .map(|row| {
            (
                row["status"].as_str().expect("status").to_owned(),
                row["last_step_index"].as_i64().expect("last step"),
            )
        })
        .collect();
    Ok(Stored {
        sequences,
        calls: rows(home, "InferenceCall", "_docID").await?.len(),
        chunk_hashes,
        cursors,
    })
}

fn assert_complete(stored: &Stored) {
    assert_eq!(stored.sequences.len(), TURNS, "no turn is missing");
    let expected: Vec<u64> = stored
        .sequences
        .first()
        .map_or_else(Vec::new, |first| (*first..*first + TURNS as u64).collect());
    assert_eq!(
        stored.sequences, expected,
        "every turn is written exactly once, in a contiguous run"
    );
    assert_eq!(stored.calls, ASSISTANT_TURNS);
    assert!(!stored.chunk_hashes.is_empty());
    let mut unique = stored.chunk_hashes.clone();
    unique.dedup();
    assert_eq!(unique, stored.chunk_hashes, "no chunk is written twice");
    assert_eq!(stored.cursors.len(), 1);
    assert_eq!(stored.cursors[0].0, "imported");
}

fn creating(counts: &StatementCounts, collection: &str) -> usize {
    let needle = format!("create_{collection}(");
    counts
        .statements()
        .filter(|(_, document)| document.contains(&needle))
        .count()
}

#[nuclei::test]
async fn bulk_import_writes_each_record_once_and_replays_empty() -> anyhow::Result<()> {
    let home = AgentHome::start("bulk-import-records").await;
    let session = Session::new(TURNS)?;

    let first = session.import(&home).await?;
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.sessions_imported, 1);
    assert_eq!(first.messages_written, TURNS);
    assert_eq!(first.inference_calls_written, ASSISTANT_TURNS);
    assert!(first.chunks_indexed > 0);
    let written = stored(&home).await?;
    assert_complete(&written);

    let (replay, counts) = count_statements(session.import(&home)).await;
    let replay = replay?;
    assert!(replay.errors.is_empty(), "{:?}", replay.errors);
    assert_eq!(replay.sessions_unchanged, 1);
    assert_eq!(
        (
            replay.messages_written,
            replay.inference_calls_written,
            replay.chunks_indexed
        ),
        (0, 0, 0)
    );
    assert_eq!(counts.mutations(), 0, "a replay writes nothing");
    assert_eq!(stored(&home).await?, written);

    let forced = session.import_forced(&home).await?;
    assert!(forced.errors.is_empty(), "{:?}", forced.errors);
    assert_eq!(
        (
            forced.messages_written,
            forced.inference_calls_written,
            forced.chunks_indexed
        ),
        (0, 0, 0)
    );
    assert_eq!(stored(&home).await?, written);
    Ok(())
}

#[nuclei::test]
async fn bulk_import_statements_per_session_do_not_grow_per_record() -> anyhow::Result<()> {
    let home = AgentHome::start("bulk-import-statements").await;
    let session = Session::new(TURNS)?;

    let ((report, counts), signed_mutations) =
        ConfigApplyTxn::with_successful_mutation_failure_and_trace(
            None,
            count_statements(session.import(&home)),
        )
        .await;
    let report = report?;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.messages_written, TURNS);
    assert!(
        signed_mutations.len() <= 12 * UNIT_TURNS_BOUND,
        "{} signed mutations for {TURNS} turns",
        signed_mutations.len()
    );

    let messages = creating(&counts, "AgentMessage");
    let calls = creating(&counts, "InferenceCall");
    let chunks = creating(&counts, "SessionSearchChunk");
    assert!(
        (2..=UNIT_TURNS_BOUND).contains(&messages),
        "{TURNS} turns are a few bounded batches, not one statement each: {messages}"
    );
    assert!(
        (1..=UNIT_TURNS_BOUND).contains(&calls),
        "{calls} call batches"
    );
    assert!(
        (1..=UNIT_TURNS_BOUND).contains(&chunks),
        "{chunks} chunk batches"
    );
    assert!(
        counts.mutations() <= 12 * UNIT_TURNS_BOUND,
        "{} mutations",
        counts.mutations()
    );
    assert!(
        counts.total() < TURNS / 4,
        "{} statements for {TURNS} turns",
        counts.total()
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum Loss {
    SigningReset,
    AuthorizationExpired,
}

async fn loss_is_resumed(name: &str, loss: Loss, after: usize) -> anyhow::Result<()> {
    let home = AgentHome::start(name).await;
    let session = Session::new(TURNS)?;

    let import = session.import(&home);
    let (report, reached) = match loss {
        Loss::SigningReset => {
            ConfigApplyTxn::with_signing_connection_reset_after(after, import).await
        }
        Loss::AuthorizationExpired => {
            ConfigApplyTxn::with_authorization_expiry_after(after, import).await
        }
    };
    let report = report?;
    assert!(reached, "the import never made {after} signed mutations");
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.messages_written, TURNS, "every attempt is counted");
    assert_eq!(report.inference_calls_written, ASSISTANT_TURNS);
    assert_complete(&stored(&home).await?);

    let replay = session.import_forced(&home).await?;
    assert!(replay.errors.is_empty(), "{:?}", replay.errors);
    assert_eq!(replay.messages_written, 0);
    assert_complete(&stored(&home).await?);
    Ok(())
}

#[nuclei::test]
async fn signing_connection_reset_in_the_first_unit_is_retried_without_duplicates(
) -> anyhow::Result<()> {
    loss_is_resumed("bulk-import-reset-first", Loss::SigningReset, 4).await
}

#[nuclei::test]
async fn signing_connection_reset_after_a_unit_committed_resumes_without_duplicates(
) -> anyhow::Result<()> {
    loss_is_resumed("bulk-import-reset-later", Loss::SigningReset, 10).await
}

#[nuclei::test]
async fn authorization_expiry_after_a_unit_committed_resumes_without_duplicates(
) -> anyhow::Result<()> {
    loss_is_resumed("bulk-import-expired-later", Loss::AuthorizationExpired, 10).await
}

#[nuclei::test]
async fn a_loss_that_repeats_ends_the_session_in_an_error_and_a_later_import_completes(
) -> anyhow::Result<()> {
    let home = AgentHome::start("bulk-import-exhausted").await;
    let session = Session::new(TURNS)?;

    // The tenth mutation is past the first unit's commit.
    let (report, lost) =
        ConfigApplyTxn::with_signing_connection_reset_from(10, session.import(&home)).await;
    let report = report?;
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    assert!(
        report.errors[0].contains("Connection reset without closing handshake"),
        "{:?}",
        report.errors
    );
    let attempts = lost
        .iter()
        .filter(|operation| **operation != Some("external_import.session_cursor_error"))
        .count();
    assert_eq!(attempts, 3, "each attempt loses one mutation: {lost:?}");
    let written = stored(&home).await?.sequences.len();
    assert!(written > 0 && written < TURNS, "{written} turns committed");

    let report = session.import(&home).await?;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.messages_written, TURNS - written);
    assert_complete(&stored(&home).await?);
    Ok(())
}

#[nuclei::test]
async fn a_loss_between_two_chunk_units_of_an_appended_turn_keeps_every_piece() -> anyhow::Result<()>
{
    const BASE: usize = 10;
    const OVERSIZED: usize = BASE + 2;
    let oversized = |turn| {
        (turn == OVERSIZED).then(|| {
            (0..60_000)
                .map(|word| format!("w{word}"))
                .collect::<Vec<_>>()
                .join(" ")
        })
    };
    let reference = AgentHome::start("bulk-import-append-reference").await;
    let interrupted = AgentHome::start("bulk-import-append-interrupted").await;
    let session = Session::new(BASE)?;
    for home in [&reference, &interrupted] {
        assert!(session.import(home).await?.errors.is_empty());
    }
    session.append(BASE..OVERSIZED + 3, oversized)?;

    let (report, mutations) = ConfigApplyTxn::with_successful_mutation_failure_and_trace(
        None,
        session.import(&reference),
    )
    .await;
    assert!(report?.errors.is_empty());
    let last_unit_write = 1 + mutations
        .iter()
        .rposition(|operation| *operation == Some("external_import.session_unit"))
        .expect("the append writes units");
    let expected = stored(&reference).await?.chunk_hashes;
    assert!(expected.len() > 64, "the append crosses a chunk unit");

    let (report, reached) = ConfigApplyTxn::with_signing_connection_reset_after(
        last_unit_write,
        session.import(&interrupted),
    )
    .await;
    let report = report?;
    assert!(reached);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.sessions_appended, 1);
    assert_eq!(stored(&interrupted).await?.chunk_hashes, expected);
    Ok(())
}

async fn set_chunk_chars(home: &AgentHome, chars: u32) {
    gents_documents::test_support::set_test_node_field_as(
        &home.home.user_access,
        home.home.node_did(),
        "memory_chunking",
        json!({ "session_chars": chars }),
    )
    .await;
}

#[nuclei::test]
async fn an_append_after_an_interrupted_recut_leaves_the_chunks_of_a_fresh_import(
) -> anyhow::Result<()> {
    let reference = AgentHome::start("bulk-import-killed-recut-reference").await;
    let interrupted = AgentHome::start("bulk-import-killed-recut").await;
    let fresh = AgentHome::start("bulk-import-killed-recut-fresh").await;
    let session = Session::new(6)?;
    session.append(6..7, |_| {
        let words: Vec<String> = (0..150).map(|word| format!("w{word}")).collect();
        Some(format!("longmarker {}", words.join(" ")))
    })?;
    for home in [&reference, &interrupted] {
        set_chunk_chars(home, 200).await;
        assert!(session.import(home).await?.errors.is_empty());
        set_chunk_chars(home, 4000).await;
    }

    // The recut dies once its chunks are written, before it retires any.
    let (report, mutations) = ConfigApplyTxn::with_successful_mutation_failure_and_trace(
        None,
        session.import_forced(&reference),
    )
    .await;
    assert!(report?.errors.is_empty());
    let retirement = 1 + mutations
        .iter()
        .position(|operation| *operation == Some("external_import.supersede_chunks"))
        .expect("the recut retires chunks");
    let (report, _) = ConfigApplyTxn::with_signing_connection_reset_from(
        retirement,
        session.import_forced(&interrupted),
    )
    .await;
    assert_eq!(report?.errors.len(), 1);

    session.append(7..8, |_| None)?;
    set_chunk_chars(&fresh, 4000).await;
    for report in [
        session.import(&interrupted).await?,
        session.import(&fresh).await?,
    ] {
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }
    assert_eq!(
        active_chunks(&interrupted).await?,
        active_chunks(&fresh).await?
    );
    Ok(())
}

/// The turns, cut and text of every active chunk, the overview included.
async fn active_chunks(home: &AgentHome) -> anyhow::Result<Vec<(i64, i64, String, String)>> {
    let response = home
        .home
        .user_access
        .execute(
            "query { SessionSearchChunk(filter: { superseded_at: { _eq: null } }) \
             { turn_start turn_end chunk_cut text } }",
        )
        .await?;
    let mut chunks: Vec<(i64, i64, String, String)> = response["data"]["SessionSearchChunk"]
        .as_array()
        .expect("chunk rows")
        .iter()
        .map(|row| {
            let turn = |name: &str| row[name].as_i64().expect("chunk turn");
            let text = |name: &str| row[name].as_str().unwrap_or_default().to_owned();
            (
                turn("turn_start"),
                turn("turn_end"),
                text("chunk_cut"),
                text("text"),
            )
        })
        .collect();
    chunks.sort_unstable();
    Ok(chunks)
}

#[nuclei::test]
async fn an_append_and_a_forced_reindex_leave_the_chunks_of_a_fresh_import() -> anyhow::Result<()> {
    let appended = AgentHome::start("bulk-import-tail-appended").await;
    let fresh = AgentHome::start("bulk-import-tail-fresh").await;
    let session = Session::new(3)?;
    assert!(session.import(&appended).await?.errors.is_empty());
    session.append(3..4, |_| None)?;
    for report in [
        session.import(&appended).await?,
        session.import_forced(&appended).await?,
        session.import(&fresh).await?,
    ] {
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }
    assert_eq!(
        active_chunks(&appended).await?,
        active_chunks(&fresh).await?
    );
    Ok(())
}

#[nuclei::test]
async fn a_lost_append_after_a_rewritten_overview_resumes_every_chunk() -> anyhow::Result<()> {
    let oversized = |turn| {
        (turn == 8).then(|| {
            let words: Vec<String> = (0..2500).map(|word| format!("w{word}")).collect();
            words.join(" ")
        })
    };
    let reference = AgentHome::start("bulk-import-overview-reference").await;
    let interrupted = AgentHome::start("bulk-import-overview-interrupted").await;
    let fresh = AgentHome::start("bulk-import-overview-fresh").await;
    let session = Session::new(6)?;
    for home in [&reference, &interrupted] {
        assert!(session.import(home).await?.errors.is_empty());
        set_chunk_chars(home, 200).await;
    }
    // The new assistant turn changes the overview, which the recut rewrites.
    session.append(6..8, |_| None)?;
    for home in [&reference, &interrupted] {
        assert!(session.import(home).await?.errors.is_empty());
    }

    session.append(8..10, oversized)?;
    let (report, mutations) = ConfigApplyTxn::with_successful_mutation_failure_and_trace(
        None,
        session.import(&reference),
    )
    .await;
    assert!(report?.errors.is_empty());
    let last_unit_write = 1 + mutations
        .iter()
        .rposition(|operation| *operation == Some("external_import.session_unit"))
        .expect("the append writes units");
    let (report, reached) = ConfigApplyTxn::with_signing_connection_reset_after(
        last_unit_write,
        session.import(&interrupted),
    )
    .await;
    assert!(reached);
    assert!(report?.errors.is_empty());

    set_chunk_chars(&fresh, 200).await;
    assert!(session.import(&fresh).await?.errors.is_empty());
    let expected = active_chunks(&fresh).await?;
    assert!(expected.len() > 64, "the append crosses a chunk unit");
    assert_eq!(active_chunks(&interrupted).await?, expected);
    Ok(())
}
