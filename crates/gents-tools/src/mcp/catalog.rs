use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gents_protocol::mcp::ListToolsResult;
use nuclei::sync::Mutex;
use nuclei::time::Instant;

struct Snapshot {
    sequence: u64,
    revision: u64,
    listed: Instant,
    tools: Arc<ListToolsResult>,
}

#[derive(Default)]
pub(super) struct Catalog {
    revision: AtomicU64,
    sequence: AtomicU64,
    snapshot: Mutex<Option<Snapshot>>,
}

fn reusable(current: bool, fresh: bool) -> bool {
    current && fresh
}

fn publish(current: bool, newer_published: bool) -> bool {
    current && !newer_published
}

impl Catalog {
    pub(super) fn invalidate(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
    }

    pub(super) fn observe(&self, data: &str) {
        let Ok(serde_json::Value::Object(message)) = serde_json::from_str(data) else {
            return;
        };
        if !message.contains_key("id")
            && message.get("jsonrpc").and_then(serde_json::Value::as_str) == Some("2.0")
            && message.get("method").and_then(serde_json::Value::as_str)
                == Some("notifications/tools/list_changed")
        {
            self.invalidate();
        }
    }

    pub(super) async fn current(&self) -> Option<Arc<ListToolsResult>> {
        let guard = self.snapshot.lock().await;
        let snapshot = guard.as_ref()?;
        reusable(
            snapshot.revision == self.revision.load(Ordering::Acquire),
            snapshot.listed.elapsed() < Duration::from_secs(60),
        )
        .then(|| Arc::clone(&snapshot.tools))
    }

    pub(super) async fn list(
        &self,
        fetch: impl Future<Output = anyhow::Result<ListToolsResult>>,
    ) -> anyhow::Result<ListToolsResult> {
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        let revision = self.revision.load(Ordering::Acquire);
        let tools = fetch.await?;
        let mut guard = self.snapshot.lock().await;
        if publish(
            revision == self.revision.load(Ordering::Acquire),
            guard
                .as_ref()
                .is_some_and(|prior| prior.sequence > sequence),
        ) {
            *guard = Some(Snapshot {
                sequence,
                revision,
                listed: Instant::now(),
                tools: Arc::new(tools.clone()),
            });
        }
        Ok(tools)
    }
}

#[test]
fn catalog_reuse_matches_lean() {
    gents_lean_vocab::families::proofs_mcp_health_mcp_catalog_publish::replay(|i| {
        publish(i.current, i.newer_published)
    });
    gents_lean_vocab::families::proofs_mcp_health_mcp_catalog_reusable::replay(|i| {
        reusable(i.current, i.fresh)
    });
}

#[nuclei::test]
async fn change_during_listing_keeps_the_reply_invalidated() {
    let catalog = Catalog::default();
    catalog
        .list(async {
            catalog.observe(r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#);
            Ok(ListToolsResult::default())
        })
        .await
        .unwrap();
    assert!(catalog.current().await.is_none());
}

#[nuclei::test]
async fn a_late_listing_cannot_replace_a_newer_listing() {
    let catalog = Catalog::default();
    let newer = ListToolsResult::with_all_items(vec![gents_protocol::mcp::Tool::new(
        "new",
        "new",
        Default::default(),
    )]);
    catalog
        .list(async {
            catalog.list(async { Ok(newer) }).await?;
            assert_eq!(catalog.current().await.unwrap().tools[0].name, "new");
            Ok(ListToolsResult::default())
        })
        .await
        .unwrap();
    assert_eq!(catalog.current().await.unwrap().tools[0].name, "new");
}
