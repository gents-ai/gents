use anyhow::{ensure, Context as _, Result};
use gents_store::config_client::ConfigApplyTxn;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_SESSION_CHUNK_CHARS: usize = 4_000;
pub const DEFAULT_SESSION_OVERLAP_CHARS: usize = 300;
pub const DEFAULT_INGEST_CHUNK_CHARS: usize = 2_000;
pub const DEFAULT_INGEST_OVERLAP_CHARS: usize = 0;
/// Below this a chunk holds too little text to rank.
pub const MIN_CHUNK_CHARS: usize = 200;
/// One stored fact's limit, which an ingested chunk must fit.
pub const MAX_CHUNK_CHARS: usize = 16_000;

/// How this Node cuts text into searchable chunks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct MemoryChunking {
    /// Characters in one chunk of the session index, 200 to 16000. A change
    /// cuts indexed sessions again. Unset is 4000.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub session_chars: Option<u32>,
    /// Characters the pieces of one message longer than a chunk share, at most
    /// half of `session_chars`. A change cuts indexed sessions again. Unset is
    /// 300.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub session_overlap_chars: Option<u32>,
    /// Characters in one fact `memory ingest` stores, 200 to 16000. Facts
    /// already stored keep their text. Unset is 2000.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub ingest_chars: Option<u32>,
    /// Characters consecutive facts from one message share, at most half of
    /// `ingest_chars`. Unset is 0.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub ingest_overlap_chars: Option<u32>,
}

/// One size and overlap text is cut with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkCut {
    chars: usize,
    overlap: usize,
}

impl ChunkCut {
    /// An overlap of at most half the size keeps every cut moving forward.
    fn new(field: &str, chars: usize, overlap: usize) -> Result<Self> {
        ensure!(
            (MIN_CHUNK_CHARS..=MAX_CHUNK_CHARS).contains(&chars),
            "memory_chunking.{field}_chars must be from {MIN_CHUNK_CHARS} to {MAX_CHUNK_CHARS}"
        );
        ensure!(
            overlap <= chars / 2,
            "memory_chunking.{field}_overlap_chars must be at most {}, half of {field}_chars",
            chars / 2
        );
        Ok(Self { chars, overlap })
    }

    pub fn chars(self) -> usize {
        self.chars
    }

    pub fn overlap(self) -> usize {
        self.overlap
    }

    /// The cut as a chunk row records it.
    pub fn recorded(self) -> String {
        format!("{}/{}", self.chars, self.overlap)
    }

    /// The chunk size a row's [`recorded`](Self::recorded) cut names.
    pub fn recorded_chars(recorded: &str) -> Option<usize> {
        recorded.split_once('/')?.0.parse().ok()
    }
}

/// A Node's `memory_chunking`, resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryCuts {
    pub session: ChunkCut,
    pub ingest: ChunkCut,
}

impl MemoryCuts {
    /// An unset overlap follows a smaller configured size down.
    pub fn resolve(configured: Option<&MemoryChunking>) -> Result<Self> {
        fn cut(
            field: &str,
            chars: Option<u32>,
            overlap: Option<u32>,
            defaults: (usize, usize),
        ) -> Result<ChunkCut> {
            let chars = chars.map_or(Ok(defaults.0), usize::try_from)?;
            let overlap = overlap.map_or(Ok(defaults.1.min(chars / 2)), usize::try_from)?;
            ChunkCut::new(field, chars, overlap)
        }
        let configured = configured.cloned().unwrap_or_default();
        Ok(Self {
            session: cut(
                "session",
                configured.session_chars,
                configured.session_overlap_chars,
                (DEFAULT_SESSION_CHUNK_CHARS, DEFAULT_SESSION_OVERLAP_CHARS),
            )?,
            ingest: cut(
                "ingest",
                configured.ingest_chars,
                configured.ingest_overlap_chars,
                (DEFAULT_INGEST_CHUNK_CHARS, DEFAULT_INGEST_OVERLAP_CHARS),
            )?,
        })
    }
}

/// The cuts `node_did` configures now. An Agent usually cannot see its Node, so
/// its transaction reads the setting as the runtime it is bound to, which must
/// be allowed to use that Node (`Identity.Household.runtimeMayUse`); any other
/// actor reads as itself. An unavailable Node is an error: defaults in its
/// place would cut the index again.
pub async fn load_memory_cuts_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
) -> Result<MemoryCuts> {
    let authored = match runtime_chunking(txn, node_did).await? {
        Some(authored) => authored,
        None => actor_chunking(txn, node_did).await?,
    }
    .with_context(|| format!("Node {node_did} is not readable, so its chunking is unknown"))?;
    let configured: Option<MemoryChunking> =
        serde_json::from_value(authored).context("decoding Node.memory_chunking")?;
    MemoryCuts::resolve(configured.as_ref())
}

/// The setting as the bound runtime reads it; the outer `None` is a transaction
/// no managed Agent runs.
#[cfg(feature = "embedded-node")]
async fn runtime_chunking(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
) -> Result<Option<Option<Value>>> {
    use gents_store::config_client::RuntimeHopCapError;
    match txn.runtime_memory_chunking(node_did).await {
        Ok(authored) => Ok(Some(authored)),
        Err(RuntimeHopCapError::RuntimeScope) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(feature = "embedded-node"))]
async fn runtime_chunking(
    _txn: &ConfigApplyTxn<'_>,
    _node_did: &str,
) -> Result<Option<Option<Value>>> {
    Ok(None)
}

async fn actor_chunking(txn: &ConfigApplyTxn<'_>, node_did: &str) -> Result<Option<Value>> {
    use gents_protocol::document_query::{fields::node as fields, Filter, Query, Selection};
    let rendered = Query::select(Selection::doc_id().field(fields::MEMORY_CHUNKING))
        .filter(Filter::eq(fields::NODE_DID, node_did))
        .limit(1)
        .render();
    let response = txn.run(&rendered).await?;
    Ok(response
        .pointer("/data/Node/0")
        .map(|row| row["memory_chunking"].clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(value: serde_json::Value) -> Result<MemoryCuts> {
        MemoryCuts::resolve(Some(&serde_json::from_value(value)?))
    }

    #[test]
    fn a_cut_is_refused_when_it_is_out_of_range_or_mostly_overlap() {
        for (value, named) in [
            (serde_json::json!({"session_chars": 199}), "session_chars"),
            (serde_json::json!({"ingest_chars": 16_001}), "ingest_chars"),
            (
                serde_json::json!({"session_chars": 1000, "session_overlap_chars": 501}),
                "session_overlap_chars must be at most 500",
            ),
            (
                serde_json::json!({"ingest_overlap_chars": 1001}),
                "ingest_overlap_chars",
            ),
        ] {
            let error = resolve(value).unwrap_err().to_string();
            assert!(error.contains(named), "{error}");
        }
        let smaller = resolve(serde_json::json!({"session_chars": 400})).unwrap();
        assert_eq!(smaller.session.recorded(), "400/200");
    }
}
