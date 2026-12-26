use std::io::Write;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gents_documents::test_support::SignedHome;
use gents_session::test_support::{no_lifecycle_plugins, AgentHome};
use gents_store::identity::NodeIdentity as _;
use gents_store::test_support::TestStore;
use serde_json::json;

use super::{
    apply_bounded, apply_import, ImportOptions, ImportRoots, ImportTarget, SESSION_CONCURRENCY,
};

struct History {
    dir: tempfile::TempDir,
    sessions: usize,
    messages: usize,
}

impl History {
    fn new(sessions: usize) -> anyhow::Result<Self> {
        let dir = tempfile::tempdir()?;
        let project = dir.path().join("projects/-history");
        std::fs::create_dir_all(&project)?;
        let mut messages = 0;
        for session in 0..sessions {
            let mut file = std::io::BufWriter::new(std::fs::File::create(
                project.join(format!("{session}.jsonl")),
            )?);
            let turns = if session % 8 == 0 { 48 } else { 16 };
            for turn in 0..turns {
                let message = if turn % 2 == 0 {
                    json!({
                        "role": "user",
                        "content": format!("Review session {session}, turn {turn}.")
                    })
                } else {
                    json!({
                        "role": "assistant",
                        "id": format!("msg-{session}-{turn}"),
                        "model": "fixture",
                        "content": format!("Result for {session} at {turn}."),
                        "usage": {"input_tokens": 120, "output_tokens": 30}
                    })
                };
                let line = json!({
                    "type": message["role"],
                    "message": message,
                    "sessionId": format!("history-{session}"),
                    "uuid": format!("{session}-{turn}"),
                    "cwd": dir.path(),
                    "timestamp": format!("2026-12-01T12:00:{turn:02}Z")
                });
                writeln!(file, "{line}")?;
                messages += 1;
            }
            file.flush()?;
        }
        Ok(Self {
            dir,
            sessions,
            messages,
        })
    }

    async fn measure(
        &self,
        home: &SignedHome,
        agent: &str,
        window: usize,
    ) -> anyhow::Result<(Duration, usize)> {
        let roots = ImportRoots {
            claude_dir: Some(self.dir.path().to_owned()),
            ..Default::default()
        };
        let options = ImportOptions {
            include_env: false,
            include_tmp: true,
            ..Default::default()
        };
        let target = ImportTarget {
            node_did: home.node_did(),
            agent_did: agent,
            requester_did: Some(home.user.did()),
        };
        let access = &home.user_access;
        let start = Instant::now();
        let first = apply_bounded(access, &target, &roots, &options, None, None, window).await?;
        let elapsed = start.elapsed();
        anyhow::ensure!(
            first.errors.is_empty(),
            "{} session errors, first {:?}",
            first.errors.len(),
            first.errors.first()
        );
        anyhow::ensure!(
            first.warnings.is_empty()
                && first.sessions_imported == self.sessions
                && first.messages_written == self.messages
                && first.inference_calls_written == self.messages / 2
                && first.chunks_indexed >= self.sessions,
            "incomplete import: {first:?}"
        );
        let replay = apply_import(access, &target, &roots, &options, None).await?;
        anyhow::ensure!(
            replay.errors.is_empty()
                && replay.warnings.is_empty()
                && replay.sessions_unchanged == self.sessions
                && replay.messages_written == 0
                && replay.inference_calls_written == 0
                && replay.chunks_indexed == 0,
            "unexpected replay: {replay:?}"
        );
        Ok((elapsed, first.chunks_indexed))
    }
}

#[nuclei::test]
async fn concurrent_history_import_replays_without_writes() -> anyhow::Result<()> {
    let db = AgentHome::start("concurrent-history-import").await;
    History::new(SESSION_CONCURRENCY + 2)?
        .measure(&db.home, db.agent_did(), SESSION_CONCURRENCY)
        .await?;
    Ok(())
}

async fn trial(history: &History, window: usize) -> anyhow::Result<(Duration, usize)> {
    let store = TestStore::start_configured(
        "import-load",
        no_lifecycle_plugins(),
        Arc::new(|_, builder| builder.with_workers(Default::default())),
    )
    .await;
    let home = SignedHome::enroll(store, "import-load").await;
    let agent = gents_inference::test_support::default_agent(&home).await;
    history.measure(&home, &agent.agent_did, window).await
}

#[nuclei::test]
#[ignore = "uses the production worker pool and fresh stores for each import"]
async fn history_import_throughput() -> anyhow::Result<()> {
    let windows = match std::env::var("GENTS_IMPORT_WINDOWS") {
        Ok(raw) => raw
            .split(',')
            .map(|v| v.trim().parse::<NonZeroUsize>().map(NonZeroUsize::get))
            .collect::<Result<Vec<_>, _>>()?,
        Err(std::env::VarError::NotPresent) => vec![8, 10, SESSION_CONCURRENCY, 24, 28],
        Err(err) => return Err(err.into()),
    };
    let history = History::new(64)?;
    let mut output = std::io::stdout();
    writeln!(
        output,
        "{} sessions, {} messages, median of 3 fresh imports per window",
        history.sessions, history.messages
    )?;
    writeln!(output, "window  seconds  messages/s  chunks/s")?;
    let mut verified = Vec::new();
    let mut failures = 0;
    let mut expected_chunks = None;
    'window: for window in windows {
        let mut times = [Duration::ZERO; 3];
        for time in &mut times {
            match trial(&history, window).await {
                Ok((elapsed, chunks)) => {
                    anyhow::ensure!(
                        *expected_chunks.get_or_insert(chunks) == chunks,
                        "different chunk count at {window}"
                    );
                    *time = elapsed;
                }
                Err(err) => {
                    writeln!(output, "{window:>6}  FAILED  {err:#}")?;
                    failures += 1;
                    continue 'window;
                }
            }
        }
        times.sort_unstable();
        let median = times[1];
        let seconds = median.as_secs_f64();
        writeln!(
            output,
            "{window:>6}  {seconds:>7.3}  {:>10.1}  {:>8.1}",
            history.messages as f64 / seconds,
            expected_chunks.expect("three completed samples") as f64 / seconds
        )?;
        verified.push((median, window));
    }
    if let Some(&(fastest, window)) = verified.iter().min() {
        writeln!(
            output,
            "Fastest verified window: {window} (default {SESSION_CONCURRENCY})"
        )?;
        if let Some((baseline, _)) = verified.iter().find(|(_, n)| *n == SESSION_CONCURRENCY) {
            writeln!(
                output,
                "Throughput relative to default: {:.2}x",
                baseline.as_secs_f64() / fastest.as_secs_f64()
            )?;
        }
    }
    anyhow::ensure!(failures == 0, "{failures} failed windows");
    Ok(())
}
