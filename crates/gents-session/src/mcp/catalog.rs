use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gents_protocol::mcp::{ListToolsResult, Tool};
use nuclei::sync::Mutex;
use nuclei::time::Instant;
use rapidhash::RapidHashMap;

struct Snapshot {
    sequence: u64,
    revision: u64,
    listed: Instant,
    tools: Arc<ListToolsResult>,
}

impl Snapshot {
    fn is_fresh(&self) -> bool {
        let ttl = self
            .tools
            .ttl_ms
            .map(Duration::from_millis)
            .map(|hint| hint.min(CATALOG_TTL))
            .unwrap_or(CATALOG_TTL);
        !ttl.is_zero() && self.listed.elapsed() < ttl
    }
}

#[derive(Default)]
pub(super) struct Catalog {
    revision: AtomicU64,
    sequence: AtomicU64,
    snapshot: Mutex<Option<Snapshot>>,
    known_tools: Mutex<RapidHashMap<String, Tool>>,
}

fn reusable(current: bool, fresh: bool) -> bool {
    current && fresh
}

fn publish(current: bool, newer_published: bool) -> bool {
    current && !newer_published
}

const CATALOG_TTL: Duration = Duration::from_secs(60);
const MAX_REFRESH_ATTEMPTS: usize = 3;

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
            snapshot.is_fresh(),
        )
        .then(|| Arc::clone(&snapshot.tools))
    }

    pub(super) async fn record_tools(&self, tools: &[Tool]) {
        let mut known = self.known_tools.lock().await;
        known.clear();
        for tool in tools {
            known.insert(tool.name.clone(), tool.clone());
        }
    }

    pub(super) async fn latest_tool(&self, name: &str) -> Option<Tool> {
        if let Some(tool) = self
            .snapshot
            .lock()
            .await
            .as_ref()
            .and_then(|snapshot| snapshot.tools.tools.iter().find(|tool| tool.name == name))
            .cloned()
        {
            return Some(tool);
        }
        self.known_tools.lock().await.get(name).cloned()
    }

    pub(super) async fn list<F, Fut>(&self, mut fetch: F) -> anyhow::Result<ListToolsResult>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = anyhow::Result<ListToolsResult>>,
    {
        for _ in 0..MAX_REFRESH_ATTEMPTS {
            let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
            let revision = self.revision.load(Ordering::Acquire);
            let tools = fetch().await?;
            let mut guard = self.snapshot.lock().await;
            let current_revision = self.revision.load(Ordering::Acquire);
            let current = revision == current_revision;
            let newer_published = guard
                .as_ref()
                .is_some_and(|prior| prior.sequence > sequence);
            if publish(current, newer_published) {
                *guard = Some(Snapshot {
                    sequence,
                    revision,
                    listed: Instant::now(),
                    tools: Arc::new(tools.clone()),
                });
                return Ok(tools);
            }
            if let Some(snapshot) = guard.as_ref().filter(|snapshot| {
                reusable(snapshot.revision == current_revision, snapshot.is_fresh())
            }) {
                return Ok((*snapshot.tools).clone());
            }
        }
        anyhow::bail!("MCP tool catalog invalidated while listing tools")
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
async fn change_during_listing_refetches_instead_of_returning_stale_definition() {
    let catalog = Catalog::default();
    let calls = AtomicU64::new(0);
    let listed = catalog
        .list(|| {
            let attempt = calls.fetch_add(1, Ordering::SeqCst);
            let catalog = &catalog;
            async move {
                if attempt == 0 {
                    catalog.observe(
                        r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#,
                    );
                    Ok(ListToolsResult::with_all_items(vec![
                        gents_protocol::mcp::Tool::new("stale", "stale", Default::default()),
                    ]))
                } else {
                    Ok(ListToolsResult::with_all_items(vec![
                        gents_protocol::mcp::Tool::new("fresh", "fresh", Default::default()),
                    ]))
                }
            }
        })
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(listed.tools[0].name, "fresh");
    assert_eq!(catalog.current().await.unwrap().tools[0].name, "fresh");
}

#[nuclei::test]
async fn persistent_change_during_listing_rejects_stale_reply_and_keeps_cache_empty() {
    let catalog = Catalog::default();
    let result = catalog
        .list(|| {
            let catalog = &catalog;
            async move {
                catalog.observe(r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#);
                Ok(ListToolsResult::with_all_items(vec![
                    gents_protocol::mcp::Tool::new("stale", "stale", Default::default()),
                ]))
            }
        })
        .await;
    assert!(result.is_err());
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
    let listed = catalog
        .list(|| {
            let catalog = &catalog;
            let newer = newer.clone();
            async move {
                catalog.list(|| async { Ok(newer.clone()) }).await?;
                assert_eq!(catalog.current().await.unwrap().tools[0].name, "new");
                Ok(ListToolsResult::default())
            }
        })
        .await
        .unwrap();
    assert_eq!(listed.tools[0].name, "new");
    assert_eq!(catalog.current().await.unwrap().tools[0].name, "new");
}
