use std::cmp::Reverse;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use gents_loop::tool::{Tool, ToolCallEnvelope};
use gents_protocol::mcp::{ListToolsResult, Tool as McpTool};

use super::super::tests::{remote_context, seed_service, test_node};
use super::{DiscoverToolsArgs, DiscoverToolsTool};
use crate::mcp::health::{HealthStatus, ServiceHealth};
use crate::mcp::pool::McpPool;

const PAGE: usize = 5;
const CASES: &[(&str, &[&str])] = &[
    ("archive invoice", &["billing/archive_invoice"]),
    ("archive_invoice", &["billing/archive_invoice"]),
    ("file bill", &["billing/archive_invoice"]),
    (
        "invoice",
        &["accounts/create_invoice", "billing/archive_invoice"],
    ),
    ("archive project", &["accounts/archive_project"]),
    ("create_invoice", &["accounts/create_invoice"]),
    ("resolve ticket", &["support/close_ticket"]),
    ("close_ticket", &["support/close_ticket"]),
    ("disabled_only", &[]),
    ("private_only", &[]),
    ("hidden_only", &[]),
    ("offline_only", &[]),
    ("offline", &[]),
    ("no such tool", &[]),
];

fn tool(name: impl Into<String>, description: &str) -> McpTool {
    McpTool::new(name, description, serde_json::Map::new())
}

async fn fixture(extra: usize) -> (gents_store::test_support::TestStore, DiscoverToolsTool) {
    let (db, _runtime) = test_node().await;
    let mut accounts = vec![
        tool("archive_project", "Archive project"),
        tool("create_invoice", "Create invoice"),
        tool("file_record", "File an approved bill"),
    ];
    accounts.extend((0..extra).map(|i| tool(format!("project_{i:04}"), "Search project data")));
    let catalogs = [
        ("accounts", accounts),
        (
            "billing",
            vec![tool("archive_invoice", "Archive invoice or file bill")],
        ),
        ("support", vec![tool("close_ticket", "Resolve ticket")]),
        ("disabled", vec![tool("disabled_only", "Disabled")]),
        ("private", vec![tool("private_only", "Private")]),
        ("offline", vec![tool("offline_only", "Offline")]),
    ];
    let mut services = Vec::new();
    for (id, tools) in &catalogs {
        seed_service(&db.node, id, "remote", 8080, *id != "disabled").await;
        services.push(gents_documents::RemoteServiceTools {
            mcp_service_id: id.to_string(),
            tool_names: tools.iter().map(|tool| tool.name.clone()).collect(),
            ..Default::default()
        });
    }
    let catalogs = Arc::new(catalogs);
    let pool = McpPool::new_with_list_tools_handler(move |id, _| {
        let catalogs = Arc::clone(&catalogs);
        async move {
            assert!(
                matches!(id.as_str(), "accounts" | "billing" | "support"),
                "unexpected contact with {id}"
            );
            let mut tools = catalogs
                .iter()
                .find(|(service, _)| *service == id)
                .unwrap()
                .1
                .clone();
            tools.push(tool("hidden_only", "Unselected tool"));
            Ok(ListToolsResult::with_all_items(tools))
        }
    });
    let mut ctx = remote_context(db.node.clone(), pool);
    ctx.allowed_mcp_service_ids = services
        .iter()
        .filter(|s| s.mcp_service_id != "private")
        .map(|s| s.mcp_service_id.clone())
        .collect();
    ctx.remote_tools.services = services;
    ctx.health
        .set_for_test(
            "offline",
            ServiceHealth {
                status: HealthStatus::Unreachable,
                last_seen: Utc::now(),
                last_error: None,
            },
        )
        .await;
    (db, DiscoverToolsTool::new(ctx))
}

async fn discover(tool: &DiscoverToolsTool, query: Option<&str>) -> String {
    tool.call(
        DiscoverToolsArgs {
            query: query.map(str::to_owned),
        },
        &ToolCallEnvelope::default(),
    )
    .await
    .unwrap()
}

#[derive(Debug, PartialEq, Eq)]
struct Row<'a> {
    position: usize,
    key: String,
    name: &'a str,
    description: &'a str,
    header: &'a str,
    line: &'a str,
    footer: &'a str,
}

#[derive(Default)]
struct Listing<'a> {
    rows: Vec<Row<'a>>,
    notices: Vec<&'a str>,
}

impl<'a> Listing<'a> {
    fn parse(text: &'a str) -> Self {
        let mut listing = Self::default();
        let mut remaining = text;
        while let Some(rest) = remaining.strip_prefix("## ") {
            let len = rest.find("## ").map_or(remaining.len(), |index| index + 3);
            let (block, tail) = remaining.split_at(len);
            remaining = tail;
            let Some((header, _)) = block.split_once("  - ") else {
                listing.notices.push(block);
                continue;
            };
            let service = header
                .lines()
                .next()
                .unwrap()
                .split_once(" (")
                .unwrap()
                .1
                .trim_end_matches(')');
            let tools = &block[header.len()..];
            let (tools, footer) = tools.split_at(tools.find("Next: ").unwrap());
            for line in tools.split_inclusive('\n') {
                let (name, description) = line
                    .strip_prefix("  - ")
                    .unwrap()
                    .trim_end()
                    .split_once(": ")
                    .unwrap();
                listing.rows.push(Row {
                    position: listing.rows.len(),
                    key: format!("{service}/{name}"),
                    name,
                    description,
                    header,
                    line,
                    footer,
                });
            }
        }
        if !remaining.is_empty() {
            listing.notices.push(remaining);
        }
        listing
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Strategy {
    Current,
    Exact,
    Lexical,
    Phrase,
}

const STRATEGIES: [Strategy; 4] = [
    Strategy::Current,
    Strategy::Exact,
    Strategy::Lexical,
    Strategy::Phrase,
];

fn rank<'a>(rows: &[&'a Row<'a>], query: &str, strategy: Strategy) -> Vec<&'a Row<'a>> {
    let mut ordered = rows.to_vec();
    if query.is_empty() {
        return ordered;
    }
    if strategy == Strategy::Current {
        ordered.sort_by_key(|row| row.position);
        return ordered;
    }
    ordered.sort_by_cached_key(|row| {
        let words = if strategy == Strategy::Exact {
            0
        } else {
            let description = row.description.to_lowercase();
            query
                .split_whitespace()
                .filter(|word| row.name.contains(word) || description.contains(word))
                .count()
        };
        (row.name != query, Reverse(words), &row.key)
    });
    if strategy == Strategy::Phrase {
        let limit = ordered.len().min(crate::hybrid_rank::candidate_pool(PAGE));
        ordered[..limit].sort_by_cached_key(|row| {
            (
                row.name != query,
                !row.name.replace('_', " ").contains(query),
                !row.description.to_lowercase().contains(query),
            )
        });
    }
    ordered
}

fn page(rows: &[&Row<'_>], notices: &[&str], offset: usize) -> (String, Option<usize>) {
    let end = (offset + PAGE).min(rows.len());
    let mut text = String::new();
    for group in rows[offset..end].chunk_by(|a, b| a.header == b.header) {
        text.push_str(group[0].header);
        for row in group {
            text.push_str(row.line);
        }
        text.push_str(group[0].footer);
    }
    for notice in notices {
        text.push_str(notice);
    }
    let next = (end < rows.len()).then_some(end);
    if let Some(next) = next {
        text.push_str(&format!("Next offset: {next}\n"));
    }
    (text, next)
}

#[nuclei::test]
async fn discovery_ranking_preserves_permissions_and_pages() {
    let (_db, owner) = fixture(1000).await;
    let text = discover(&owner, None).await;
    assert!(text.contains("not contacted — service is unreachable"));
    for forbidden in ["disabled", "private", "hidden_only", "offline_only"] {
        assert!(!text.contains(forbidden));
    }
    let listing = Listing::parse(&text);
    assert_eq!(listing.rows.len(), 1005);
    let rows = listing.rows.iter().collect::<Vec<_>>();
    let reversed = rows.iter().rev().copied().collect::<Vec<_>>();
    for strategy in STRATEGIES {
        assert_eq!(rank(&rows, "", strategy), rows);
        let ordered = rank(&rows, "project", strategy);
        assert_eq!(ordered, rank(&reversed, "project", strategy));
        let mut recovered = Vec::new();
        let mut offset = Some(0);
        while let Some(start) = offset {
            let (text, next) = page(&ordered, &[], start);
            let visible = Listing::parse(&text);
            recovered.extend(visible.rows.into_iter().map(|row| row.key));
            offset = next;
        }
        assert_eq!(
            recovered,
            ordered
                .iter()
                .map(|row| row.key.as_str())
                .collect::<Vec<_>>()
        );
    }
    let exact = discover(&owner, Some("create_invoice")).await;
    let exact = Listing::parse(&exact);
    let rows = exact.rows.iter().collect::<Vec<_>>();
    for strategy in [Strategy::Exact, Strategy::Lexical, Strategy::Phrase] {
        assert_eq!(
            rank(&rows, "create_invoice", strategy)[0].key,
            "accounts/create_invoice"
        );
    }
    owner.ctx.node.shutdown().await.unwrap();
}

#[derive(Default)]
struct Metrics {
    hits: usize,
    misses: Vec<&'static str>,
    recall: f64,
    bytes: usize,
    timing: Vec<Duration>,
}

fn percentiles(samples: &mut [Duration]) -> (f64, f64) {
    samples.sort_unstable();
    let micros = |i: usize| samples[i].as_secs_f64() * 1e6;
    let n = samples.len();
    (
        (micros((n - 1) / 2) + micros(n / 2)) / 2.0,
        micros((95 * n).div_ceil(100) - 1),
    )
}

async fn measure(extra: usize, repeats: usize) {
    let (_db, owner) = fixture(extra).await;
    let mut discovery = Vec::new();
    let mut unpaged = 0;
    let mut results = STRATEGIES.map(|_| Metrics::default());
    for &(query, expected) in CASES {
        for trial in 0..repeats {
            let start = Instant::now();
            let text = discover(&owner, Some(query)).await;
            discovery.push(start.elapsed());
            let listing = Listing::parse(&text);
            let rows = listing.rows.iter().collect::<Vec<_>>();
            if trial == 0 {
                unpaged += text.len();
                if expected.is_empty() {
                    assert!(rows.is_empty(), "unexpected tool for {query}");
                }
            }
            for (strategy, metrics) in STRATEGIES.into_iter().zip(&mut results) {
                let start = Instant::now();
                let ordered = rank(&rows, query, strategy);
                metrics.timing.push(start.elapsed());
                if trial != 0 {
                    continue;
                }
                if ordered.first().map_or(expected.is_empty(), |row| {
                    expected.contains(&row.key.as_str())
                }) {
                    metrics.hits += 1;
                } else {
                    metrics.misses.push(query);
                }
                if !expected.is_empty() {
                    let found = ordered
                        .iter()
                        .take(PAGE)
                        .filter(|row| expected.contains(&row.key.as_str()))
                        .count();
                    metrics.recall += found as f64 / expected.len() as f64;
                }
                metrics.bytes += page(&ordered, &listing.notices, 0).0.len();
            }
        }
    }
    let positives = CASES
        .iter()
        .filter(|(_, expected)| !expected.is_empty())
        .count();
    tracing::info!(tools = extra + 5, repeats, discovery_us = ?percentiles(&mut discovery), mean_unpaged_bytes = unpaged / CASES.len());
    for (strategy, mut metrics) in STRATEGIES.into_iter().zip(results) {
        tracing::info!(?strategy, first_correct = metrics.hits, cases = CASES.len(), recall_at_five = metrics.recall / positives as f64, mean_page_bytes = metrics.bytes / CASES.len(), ranking_us = ?percentiles(&mut metrics.timing), misses = ?metrics.misses);
    }
    owner.ctx.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn discovery_ranking_benchmark() {
    let _subscriber =
        tracing::subscriber::set_default(tracing_subscriber::fmt().with_test_writer().finish());
    for extra in [0, 1000] {
        measure(extra, 31).await;
    }
}
