use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::Value;
use sha2::{Digest, Sha256};

const LOSSLESS_JSON_VERSION: u32 = 1;
const CAPTURE_CONTAINER_VERSION: u32 = 1;
const TREE_RECORD_KIND: &str = "tree";
/// Shared JSON shorter than this is stored inline: below it a block tree
/// costs more in block rows than it saves.
pub(crate) const MIN_SHARED_TREE_BYTES: usize = 4096;

const CHUNK_MIN_SIZE: usize = 2 * 1024;
const CHUNK_MAX_SIZE: usize = 16 * 1024;
const CHUNK_WINDOW_SIZE: usize = 48;
const CHUNK_BOUNDARY_MASK: u64 = (1 << 11) - 1;
const CHUNK_HASH_MULTIPLIER: u64 = 0x9E37_79B9_7F4A_7C15;

const CHUNK_HASH_ROLLOUT: u64 = chunk_hash_power(CHUNK_HASH_MULTIPLIER, CHUNK_WINDOW_SIZE - 1);

const fn chunk_hash_power(mut base: u64, mut exponent: usize) -> u64 {
    let mut result = 1u64;
    while exponent > 0 {
        if exponent & 1 == 1 {
            result = result.wrapping_mul(base);
        }
        base = base.wrapping_mul(base);
        exponent >>= 1;
    }
    result
}

/// Integrity comes from the field commit witness, never the writer-computed key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub doc_id: String,
    pub content_key: String,
    pub field_commit_cid: String,
    pub byte_len: u64,
}

/// A payload's stored record: the manifest tree whose blocks hold its bytes.
/// `tree` is optional only so a record of another kind is refused by its kind.
#[derive(Serialize, Deserialize)]
struct TreeEnvelope {
    gents_lossless_json: u32,
    kind: String,
    #[serde(default)]
    tree: Option<ManifestTree>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapturePayloadKind {
    RequestBody,
    ProvenancePayload,
}

#[derive(Serialize)]
struct RawCaptureContainer<'a> {
    gents_capture_json: u32,
    request_body: &'a RawValue,
    provenance_payload: &'a RawValue,
}

#[derive(Deserialize)]
struct BorrowedCaptureContainer<'a> {
    gents_capture_json: u32,
    #[serde(borrow)]
    request_body: &'a RawValue,
    #[serde(borrow)]
    provenance_payload: &'a RawValue,
}

pub struct EncodedJson {
    pub(crate) stored: String,
}

pub struct ChunkedBlock {
    pub content_key: String,
    pub bytes: Vec<u8>,
}

const APPEND_GROWING_FIELDS: [&str; 5] = [
    "assistant_message_ids",
    "effective_messages",
    "input",
    "messages",
    "threaded_tool_results",
];

/// Small fields that can change on every provider call: the trace's context
/// accounting, and the output budget a tight context window recomputes from
/// the remaining tokens. Laid out after the growing lists they ride in the
/// tail block every append rewrites anyway; ahead of them they re-cut the
/// first block and its whole manifest group per call.
const PER_CALL_TRAILING_FIELDS: [&str; 5] = [
    "context_accounting",
    "effective_message_count",
    "max_completion_tokens",
    "max_output_tokens",
    "max_tokens",
];

/// A capture payload in block layout, with the extent of the fields that stay
/// the same across the calls of a session.
pub struct CaptureLayout {
    pub(crate) json: String,
    /// Length of the leading run of stable fields in `json`, through the
    /// separator before the first `APPEND_GROWING_FIELDS` key. Zero when
    /// that run is shorter than `CHUNK_MIN_SIZE`, where a block of its own
    /// would cost more in manifest entries than it saves, or when no growing
    /// field follows it.
    stable_len: usize,
}

impl CaptureLayout {
    /// A payload that has no stable fields to keep apart.
    pub(crate) fn unsplit(json: String) -> Self {
        Self {
            json,
            stable_len: 0,
        }
    }
}

pub fn capture_block_layout(value: &Value) -> Result<CaptureLayout> {
    let Value::Object(map) = super::canonical_json(value) else {
        return Ok(CaptureLayout::unsplit(super::canonical_json_string(value)?));
    };
    let (trailing, rest): (Vec<_>, Vec<_>) = map
        .iter()
        .partition(|(key, _)| PER_CALL_TRAILING_FIELDS.contains(&key.as_str()));
    let (growing, stable): (Vec<_>, Vec<_>) = rest
        .into_iter()
        .partition(|(key, _)| APPEND_GROWING_FIELDS.contains(&key.as_str()));
    let first_growing = (!growing.is_empty()).then_some(stable.len());
    let mut json = String::from("{");
    let mut stable_len = 0;
    for (index, (key, field)) in stable
        .into_iter()
        .chain(growing)
        .chain(trailing)
        .enumerate()
    {
        if index > 0 {
            json.push(',');
        }
        if first_growing == Some(index) && json.len() >= CHUNK_MIN_SIZE {
            stable_len = json.len();
        }
        json.push_str(&serde_json::to_string(key)?);
        json.push(':');
        json.push_str(&serde_json::to_string(field)?);
    }
    json.push('}');
    Ok(CaptureLayout { json, stable_len })
}

pub fn chunk_capture_body(encoded: &str) -> Vec<ChunkedBlock> {
    let bytes = encoded.as_bytes();
    let mut blocks = Vec::new();
    let mut start = 0;
    while start < bytes.len() {
        let end = start + next_chunk_end(&bytes[start..]);
        let chunk = &bytes[start..end];
        blocks.push(ChunkedBlock {
            content_key: block_content_key(chunk),
            bytes: chunk.to_vec(),
        });
        start = end;
    }
    blocks
}

/// Cuts every JSON string of at least `CHUNK_MIN_SIZE` bytes on its own, so a
/// long string has the same blocks in the wire body and the native trace,
/// wherever it sits. The cut must not depend on whether the other payload
/// repeats the string: a trace that starts retaining `effective_messages`
/// would otherwise re-cut the whole history of the wire body once.
///
/// The stable fields of the layout (model, tool schemas and other request
/// settings) end on a cut of their own for the same reason. Left to the
/// rolling hash, whether they share a block with the opening messages depends
/// on bytes the request does not control, such as the Agent DID in the system
/// prompt: a session whose first cut falls past the tool schemas stores them
/// again on every call that changes how its message list opens.
pub fn chunk_capture_layout(layout: &CaptureLayout) -> Vec<ChunkedBlock> {
    let (stable, rest) = layout.json.split_at(layout.stable_len);
    let mut blocks = chunk_long_strings_apart(stable);
    blocks.extend(chunk_long_strings_apart(rest));
    if blocks.len() > MAX_MANIFEST_BLOCKS {
        chunk_capture_body(&layout.json)
    } else {
        blocks
    }
}

fn chunk_long_strings_apart(payload: &str) -> Vec<ChunkedBlock> {
    let mut blocks = Vec::new();
    let mut start = 0;
    for (value_start, value_end) in long_json_strings(payload) {
        blocks.extend(chunk_capture_body(&payload[start..value_start]));
        blocks.extend(chunk_capture_body(&payload[value_start..value_end]));
        start = value_end;
    }
    blocks.extend(chunk_capture_body(&payload[start..]));
    blocks
}

fn long_json_strings(encoded: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = None;
    let mut escaped = false;
    for (index, byte) in encoded.bytes().enumerate() {
        match start {
            None if byte == b'"' => start = Some(index),
            Some(_) if escaped => escaped = false,
            Some(_) if byte == b'\\' => escaped = true,
            Some(value_start) if byte == b'"' => {
                let end = index + 1;
                if end - value_start >= CHUNK_MIN_SIZE {
                    ranges.push((value_start, end));
                }
                start = None;
            }
            _ => {}
        }
    }
    ranges
}

fn next_chunk_end(chunk: &[u8]) -> usize {
    let limit = CHUNK_MAX_SIZE.min(chunk.len());
    if limit <= CHUNK_MIN_SIZE {
        return chunk.len();
    }
    let mut hash = chunk_window_hash(&chunk[CHUNK_MIN_SIZE - CHUNK_WINDOW_SIZE..CHUNK_MIN_SIZE]);
    let mut position = CHUNK_MIN_SIZE;
    while position < limit {
        if hash & CHUNK_BOUNDARY_MASK == 0 {
            return utf8_chunk_boundary(chunk, position);
        }
        hash = roll_chunk_hash(hash, chunk[position - CHUNK_WINDOW_SIZE], chunk[position]);
        position += 1;
    }
    utf8_chunk_boundary(chunk, limit)
}

fn utf8_chunk_boundary(bytes: &[u8], index: usize) -> usize {
    let mut boundary = index;
    while boundary < bytes.len() && (bytes[boundary] & 0xC0) == 0x80 {
        boundary += 1;
    }
    boundary
}

fn chunk_window_hash(window: &[u8]) -> u64 {
    debug_assert_eq!(window.len(), CHUNK_WINDOW_SIZE);
    window.iter().fold(0u64, |hash, byte| {
        hash.wrapping_mul(CHUNK_HASH_MULTIPLIER)
            .wrapping_add(u64::from(*byte) + 1)
    })
}

fn roll_chunk_hash(hash: u64, outgoing: u8, incoming: u8) -> u64 {
    hash.wrapping_sub((u64::from(outgoing) + 1).wrapping_mul(CHUNK_HASH_ROLLOUT))
        .wrapping_mul(CHUNK_HASH_MULTIPLIER)
        .wrapping_add(u64::from(incoming) + 1)
}

pub fn block_content_key(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) const MAX_MANIFEST_BLOCKS: usize = 10_000;
pub(crate) const MAX_MANIFEST_HEIGHT: u8 = 8;
/// The most entries a manifest node may hold; readers reject a larger node.
pub(crate) const MANIFEST_FANOUT: usize = 32;
/// The fewest entries a group holds before a content boundary may close it.
/// Appending a block rewrites the open tail group and one node per level
/// above it, so the group size is what a call pays in manifest bytes on top
/// of its new content. With a boundary at every second key a group averages
/// five entries, and `MAX_MANIFEST_BLOCKS` leaves stay within
/// `MAX_MANIFEST_HEIGHT` levels at four entries per group. Eight entries
/// closing at every sixteenth key let a tail group reach ~24 entries, so a
/// call's manifest bytes grew with the calls since that group last closed;
/// short groups keep them flat for one more node per level.
const MANIFEST_MIN_GROUP: usize = 4;
pub(crate) const TREE_RESOLUTION_FUEL: usize =
    MAX_MANIFEST_BLOCKS * 2 + MAX_MANIFEST_HEIGHT as usize;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestTree {
    pub root: ManifestEntry,
    pub height: u8,
    pub(crate) leaves: usize,
}

impl ManifestTree {
    pub(crate) fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.height <= MAX_MANIFEST_HEIGHT,
            "capture manifest exceeds maximum height"
        );
        anyhow::ensure!(
            (1..=MAX_MANIFEST_BLOCKS).contains(&self.leaves),
            "capture manifest exceeds leaf bound"
        );
        Ok(())
    }
}

/// Splits one level of a manifest tree into the index ranges of its nodes,
/// given each entry's boundary key: a leaf's content key, or for a node the
/// `manifest_node_boundary_key` of its children. Boundary keys follow block
/// content only, never a node's bytes, which carry the document IDs and
/// commit CIDs of the session's scope; the shape of a payload's tree, and so
/// the rows each call adds, then depends on its content alone.
pub(crate) fn manifest_groups(boundary_keys: &[String]) -> Vec<std::ops::Range<usize>> {
    let mut groups = Vec::new();
    let mut start = 0;
    for (index, key) in boundary_keys.iter().enumerate() {
        let size = index + 1 - start;
        if size == MANIFEST_FANOUT || (size >= MANIFEST_MIN_GROUP && manifest_group_boundary(key)) {
            groups.push(start..index + 1);
            start = index + 1;
        }
    }
    if start < boundary_keys.len() {
        groups.push(start..boundary_keys.len());
    }
    groups
}

/// The boundary key of a manifest node: a digest of its children's boundary
/// keys, which are fixed-width hex digests.
pub(crate) fn manifest_node_boundary_key(children: &[String]) -> String {
    block_content_key(children.concat().as_bytes())
}

/// Whether a group may close after the entry with this boundary key: its
/// last hex digit is even. The key is a digest of content, so the boundary
/// follows content and a group survives an edit elsewhere in the payload.
fn manifest_group_boundary(boundary_key: &str) -> bool {
    boundary_key
        .as_bytes()
        .last()
        .and_then(|digit| char::from(*digit).to_digit(16))
        .is_some_and(|digit| digit % 2 == 0)
}

pub(crate) fn manifest_children(bytes: &[u8]) -> Result<Vec<ManifestEntry>> {
    let entries: Vec<ManifestEntry> =
        serde_json::from_slice(bytes).context("decoding shared manifest node")?;
    anyhow::ensure!(
        (1..=MANIFEST_FANOUT).contains(&entries.len()),
        "invalid shared manifest fanout"
    );
    Ok(entries)
}

pub(crate) fn verify_manifest_block(
    entry: &ManifestEntry,
    bytes: &[u8],
    actual_commit: &str,
) -> Result<()> {
    anyhow::ensure!(
        actual_commit == entry.field_commit_cid,
        "capture manifest block field commit changed"
    );
    anyhow::ensure!(
        u64::try_from(bytes.len())? == entry.byte_len,
        "capture manifest block length mismatch"
    );
    anyhow::ensure!(
        block_content_key(bytes) == entry.content_key,
        "capture manifest block content key mismatch"
    );
    Ok(())
}

pub(crate) fn encode_tree(tree: ManifestTree) -> Result<EncodedJson> {
    tree.validate()?;
    let envelope = TreeEnvelope {
        gents_lossless_json: LOSSLESS_JSON_VERSION,
        kind: TREE_RECORD_KIND.into(),
        tree: Some(tree),
    };
    Ok(EncodedJson {
        stored: super::canonical_json_string(&serde_json::to_value(envelope)?)?,
    })
}

pub(crate) fn resolve_tree<F>(tree: ManifestTree, mut fetch: F) -> Result<Value>
where
    F: FnMut(&ManifestEntry) -> Result<(Vec<u8>, String)>,
{
    tree.validate()?;
    let mut pending = vec![(tree.root, tree.height)];
    let mut fuel = TREE_RESOLUTION_FUEL;
    let mut leaves = 0;
    let mut bytes = Vec::new();
    while let Some((entry, height)) = pending.pop() {
        anyhow::ensure!(fuel > 0, "capture manifest exhausted resolution fuel");
        fuel -= 1;
        let (body, commit) = fetch(&entry)?;
        verify_manifest_block(&entry, &body, &commit)?;
        if height == 0 {
            leaves += 1;
            anyhow::ensure!(
                leaves <= tree.leaves,
                "capture manifest leaf count mismatch"
            );
            bytes.extend_from_slice(&body);
        } else {
            pending.extend(
                manifest_children(&body)?
                    .into_iter()
                    .rev()
                    .map(|child| (child, height - 1)),
            );
        }
    }
    anyhow::ensure!(
        leaves == tree.leaves,
        "capture manifest leaf count mismatch"
    );
    serde_json::from_slice(&bytes).context("decoding manifest-reassembled capture JSON")
}

pub fn encode_container(request: &EncodedJson, provenance: &EncodedJson) -> Result<String> {
    let request_body =
        RawValue::from_string(request.stored.clone()).context("decoding request envelope")?;
    let provenance_payload =
        RawValue::from_string(provenance.stored.clone()).context("decoding provenance envelope")?;
    serde_json::to_string(&RawCaptureContainer {
        gents_capture_json: CAPTURE_CONTAINER_VERSION,
        request_body: &request_body,
        provenance_payload: &provenance_payload,
    })
    .context("encoding capture container")
}

/// A capture record holding `payload` as one block document `doc_id` whose
/// payload field commit is `field_commit_cid`, for both payloads.
#[cfg(any(test, feature = "test-fixtures"))]
pub fn single_block_container(
    doc_id: &str,
    field_commit_cid: &str,
    payload: &str,
) -> Result<String> {
    let tree = ManifestTree {
        root: ManifestEntry {
            doc_id: doc_id.to_owned(),
            content_key: block_content_key(payload.as_bytes()),
            field_commit_cid: field_commit_cid.to_owned(),
            byte_len: u64::try_from(payload.len())?,
        },
        height: 0,
        leaves: 1,
    };
    encode_container(&encode_tree(tree.clone())?, &encode_tree(tree)?)
}

fn select_container_record(stored: &str, kind: CapturePayloadKind) -> Result<&str> {
    let container: BorrowedCaptureContainer<'_> =
        serde_json::from_str(stored).context("decoding capture container")?;
    anyhow::ensure!(
        container.gents_capture_json == CAPTURE_CONTAINER_VERSION,
        "unsupported capture container version {}",
        container.gents_capture_json
    );
    Ok(match kind {
        CapturePayloadKind::RequestBody => container.request_body,
        CapturePayloadKind::ProvenancePayload => container.provenance_payload,
    }
    .get())
}

/// Refuses every capture version but the current one, and every record that
/// is not a manifest tree, without converting it.
pub fn decode_capture_record(
    capture_version: u32,
    stored: &str,
    kind: CapturePayloadKind,
) -> Result<ManifestTree> {
    anyhow::ensure!(
        capture_version == super::CAPTURE_VERSION,
        "unsupported rendered-request capture version {capture_version}; the reader admits \
         only version {}",
        super::CAPTURE_VERSION
    );
    decode_tree_record(select_container_record(stored, kind)?)
}

pub(crate) fn decode_tree_record(stored: &str) -> Result<ManifestTree> {
    let envelope: TreeEnvelope =
        serde_json::from_str(stored).context("decoding lossless envelope")?;
    anyhow::ensure!(
        envelope.gents_lossless_json == LOSSLESS_JSON_VERSION,
        "unsupported lossless JSON version {}",
        envelope.gents_lossless_json
    );
    anyhow::ensure!(
        envelope.kind == TREE_RECORD_KIND,
        "unsupported lossless JSON payload kind {}; only manifest trees are read",
        envelope.kind
    );
    envelope.tree.context("capture tree lacks root")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn only_current_tree_containers_are_admitted() {
        let tree = encode_tree(ManifestTree {
            root: ManifestEntry {
                doc_id: "block".into(),
                content_key: "hash".into(),
                field_commit_cid: "commit".into(),
                byte_len: 2,
            },
            height: 0,
            leaves: 1,
        })
        .unwrap();
        let tree_container = encode_container(&tree, &tree).unwrap();
        let full = json!({"gents_lossless_json": 1, "kind": "full", "value": {"provider": "body"}});
        let non_tree_container = json!({
            "gents_capture_json": 1,
            "request_body": full,
            "provenance_payload": full,
        })
        .to_string();
        let bare_json = json!({"provider": "body"}).to_string();
        gents_lean_vocab::families::contract_cases_rendered_capture_version::replay::<String>(
            |i| {
                let stored = match i.record.as_str() {
                    "tree_container" => &tree_container,
                    "non_tree_container" => &non_tree_container,
                    "bare_json" => &bare_json,
                    other => panic!("unknown stored record {other}"),
                };
                let kind = match i.kind.as_str() {
                    "request_body" => CapturePayloadKind::RequestBody,
                    "provenance_payload" => CapturePayloadKind::ProvenancePayload,
                    other => panic!("unknown payload kind {other}"),
                };
                decode_capture_record(u32::try_from(i.capture_version).unwrap(), stored, kind)
                    .is_ok()
            },
        );
    }

    #[test]
    fn generated_storage_cases_drive_the_tree_reader() {
        use gents_lean_vocab::families::contract_cases_rendered_capture_storage_resolution as family;
        type Entry = family::RenderedCaptureStoreEntry<String>;

        fn leaf_depths(store: &BTreeMap<u64, &Entry>, artifact: u64, depth: u8, out: &mut Vec<u8>) {
            match store.get(&artifact) {
                Some(entry) if entry.kind == "manifest" => {
                    for block in &entry.blocks {
                        leaf_depths(store, block.artifact, depth + 1, out);
                    }
                }
                _ => out.push(depth),
            }
        }

        /// The entry a parent pins for `artifact` at `witness`, storing the
        /// block document the case's store holds for it, if any.
        fn pinned_entry(
            store: &BTreeMap<u64, &Entry>,
            artifact: u64,
            witness: u64,
            parts: &mut std::vec::IntoIter<String>,
            docs: &mut BTreeMap<String, (Vec<u8>, String)>,
        ) -> ManifestEntry {
            let stored = store.get(&artifact);
            let bytes = match stored {
                Some(entry) if entry.kind == "manifest" => serde_json::to_vec(
                    &entry
                        .blocks
                        .iter()
                        .map(|block| {
                            pinned_entry(store, block.artifact, block.witness, parts, docs)
                        })
                        .collect::<Vec<_>>(),
                )
                .unwrap(),
                _ => parts.next().expect("one body part per leaf").into_bytes(),
            };
            let doc_id = format!("block-{artifact}");
            let entry = ManifestEntry {
                doc_id: doc_id.clone(),
                content_key: block_content_key(&bytes),
                field_commit_cid: format!("witness-{witness}"),
                byte_len: u64::try_from(bytes.len()).unwrap(),
            };
            if let Some(stored) = stored {
                docs.insert(doc_id, (bytes, format!("witness-{}", stored.commit)));
            }
            entry
        }

        family::replay::<String>(|case| {
            let store = case
                .store
                .iter()
                .map(|entry| (entry.artifact, entry))
                .collect::<BTreeMap<_, _>>();
            let mut depths = Vec::new();
            leaf_depths(&store, case.root.artifact, 0, &mut depths);
            let height = depths.first().copied().unwrap_or(1);
            assert!(
                depths.iter().all(|depth| *depth == height),
                "{}: the adapter builds trees whose leaves share one depth",
                case.name
            );
            let body = super::super::canonical_json_string(&json!({
                "request": case.request,
                "payload": deterministic_capture_text(6000),
            }))
            .unwrap();
            let parts = (0..depths.len())
                .map(|index| {
                    body[index * body.len() / depths.len()..(index + 1) * body.len() / depths.len()]
                        .to_owned()
                })
                .collect::<Vec<_>>();
            let mut docs = BTreeMap::new();
            let root = pinned_entry(
                &store,
                case.root.artifact,
                case.root.witness,
                &mut parts.into_iter(),
                &mut docs,
            );
            let resolved = resolve_tree(
                ManifestTree {
                    root,
                    height,
                    leaves: depths.len(),
                },
                |entry| {
                    docs.get(&entry.doc_id)
                        .cloned()
                        .context("block document is missing")
                },
            );
            family::RenderedCaptureStorageOutput {
                send_permitted: resolved.is_ok(),
                decoded_request: resolved.ok().and_then(|value| value["request"].as_u64()),
            }
        });
    }

    fn deterministic_capture_text(len: usize) -> String {
        let mut state = 0x243F_6A88_85A3_08D3_u64;
        let mut out = String::with_capacity(len);
        while out.len() < len {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            out.push(char::from(b'a' + (state % 26) as u8));
        }
        out
    }

    #[test]
    fn repeated_json_strings_share_blocks_without_changing_either_payload() {
        let text = format!("{}\\\"λ\n", deterministic_capture_text(8 * 1024));
        let values = [
            json!({"messages": [{"role": "tool", "content": text}]}),
            json!({
                "effective_messages": [{"content": [{"text": text}]}],
                "threaded_tool_results": [{"content": [{"text": text}]}]
            }),
        ];
        let layouts = values
            .each_ref()
            .map(|value| capture_block_layout(value).unwrap());
        let shared = layouts.each_ref().map(chunk_capture_layout);
        let baseline = layouts
            .each_ref()
            .map(|layout| chunk_capture_body(&layout.json));
        let unique_bytes = |payloads: &[Vec<ChunkedBlock>; 2]| {
            let mut unique = BTreeMap::new();
            for block in payloads.iter().flatten() {
                unique.insert(&block.content_key, block.bytes.len());
            }
            unique.values().sum::<usize>()
        };
        assert!(
            unique_bytes(&shared) < unique_bytes(&baseline),
            "aligned strings must reduce stored block bytes: aligned={}, baseline={}",
            unique_bytes(&shared),
            unique_bytes(&baseline)
        );

        let text_blocks = chunk_capture_body(&serde_json::to_string(&text).unwrap());
        for (index, blocks) in shared.iter().enumerate() {
            for block in &text_blocks {
                assert!(blocks
                    .iter()
                    .any(|candidate| candidate.content_key == block.content_key));
            }
            let (tree, store) = stored_tree(blocks);
            let restored = resolve_tree(tree, |entry| Ok(store[&entry.doc_id].clone())).unwrap();
            assert_eq!(restored, values[index]);
        }
    }

    #[test]
    fn a_long_string_chunks_the_same_wherever_it_appears() {
        let text = deterministic_capture_text(5000);
        let string_blocks = chunk_capture_body(&serde_json::to_string(&text).unwrap())
            .into_iter()
            .map(|block| block.content_key)
            .collect::<Vec<_>>();
        for (name, value) in [
            (
                "wire",
                json!({"model": "m", "messages": [{"role": "assistant", "content": text}]}),
            ),
            (
                "trace",
                json!({"effective_messages": [{"content": [{"text": text}]}], "trace_version": 4}),
            ),
            ("bare", json!({"text": text})),
        ] {
            let keys = chunk_capture_layout(&capture_block_layout(&value).unwrap())
                .into_iter()
                .map(|block| block.content_key)
                .collect::<Vec<_>>();
            assert!(
                keys.windows(string_blocks.len())
                    .any(|run| run == string_blocks),
                "{name}: the string must keep its own blocks"
            );
        }
    }

    #[test]
    fn repeated_string_framing_cannot_exceed_the_existing_manifest_limit() {
        let text = deterministic_capture_text(CHUNK_MIN_SIZE);
        let payload = serde_json::to_string(&vec![&text; MAX_MANIFEST_BLOCKS / 2 + 1]).unwrap();
        let layout = CaptureLayout::unsplit(payload);
        let chunks = chunk_capture_layout(&layout);
        let baseline = chunk_capture_body(&layout.json);
        assert!(chunks.len() <= MAX_MANIFEST_BLOCKS);
        assert_eq!(
            chunks
                .iter()
                .map(|block| &block.content_key)
                .collect::<Vec<_>>(),
            baseline
                .iter()
                .map(|block| &block.content_key)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn content_defined_chunking_is_deterministic_and_partition_exact() {
        let body = deterministic_capture_text(24 * 1024);
        let first = chunk_capture_body(&body);
        let second = chunk_capture_body(&body);
        assert_eq!(
            first.iter().map(|b| b.bytes.clone()).collect::<Vec<_>>(),
            second.iter().map(|b| b.bytes.clone()).collect::<Vec<_>>(),
            "identical bytes must chunk identically"
        );
        let reassembled = first.iter().fold(String::new(), |mut out, block| {
            out.push_str(std::str::from_utf8(&block.bytes).unwrap());
            out
        });
        assert_eq!(reassembled, body, "chunking must be an exact partition");
        assert!(first.len() > 1, "a 24 KiB body should split");
    }

    #[test]
    fn mid_body_insertion_resynchronizes_chunk_boundaries() {
        let original = deterministic_capture_text(48 * 1024);
        let middle = original.len() / 2;
        let mut edited = String::with_capacity(original.len() + 200);
        edited.push_str(&original[..middle]);
        edited.push_str(&deterministic_capture_text(200));
        edited.push_str(&original[middle..]);

        let before = chunk_capture_body(&original);
        let after = chunk_capture_body(&edited);
        let mut shared_tail = 0;
        while shared_tail < before.len()
            && shared_tail < after.len()
            && before[before.len() - 1 - shared_tail].bytes
                == after[after.len() - 1 - shared_tail].bytes
        {
            shared_tail += 1;
        }
        assert!(
            shared_tail >= 3,
            "boundaries did not re-synchronize after a mid-body edit: \
                {shared_tail} shared tail blocks of {}/{}",
            before.len(),
            after.len()
        );
    }

    #[test]
    fn appending_a_message_writes_only_trailing_blocks() {
        let tools =
            json!([{ "name": "query", "description": deterministic_capture_text(12 * 1024) }]);
        let message = |seed: usize| json!({ "role": "user", "content": deterministic_capture_text(3 * 1024 + seed) });
        let before = json!({ "model": "m", "tools": tools, "messages": [message(1), message(2)] });
        let mut after = before.clone();
        after["messages"].as_array_mut().unwrap().push(message(3));

        let layout = capture_block_layout(&after).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&layout.json).unwrap(), after);
        let fresh = |encode: fn(&Value) -> String| {
            let stored = chunk_capture_body(&encode(&before))
                .into_iter()
                .map(|block| block.content_key)
                .collect::<Vec<_>>();
            chunk_capture_body(&encode(&after))
                .into_iter()
                .map(|block| !stored.contains(&block.content_key))
                .collect::<Vec<_>>()
        };
        let is_tail = |fresh: &[bool]| {
            fresh
                .iter()
                .skip_while(|fresh| !**fresh)
                .all(|fresh| *fresh)
        };
        assert!(
            is_tail(&fresh(|value| capture_block_layout(value).unwrap().json)),
            "only trailing blocks may be fresh when the growing list is last"
        );
        assert!(
            !is_tail(&fresh(
                |value| super::super::canonical_json_string(value).unwrap()
            )),
            "canonical order re-cuts the stable fields that follow the growing list"
        );
    }

    /// The provider bodies of a six-turn tool-using session whose system
    /// prompt names its Agent by `did`: each turn posts once before its tool
    /// call and once after it with the result in full; later turns replay that
    /// result as a stub. Tool schemas and settings stay the same throughout.
    fn session_bodies(did: &str) -> Vec<[Value; 2]> {
        let tools = (0..10)
            .map(|index| {
                json!({
                    "type": "function",
                    "function": {
                        "name": format!("tool_{index}"),
                        "description": format!("{index}: {}", deterministic_capture_text(200)),
                    }
                })
            })
            .collect::<Vec<_>>();
        let mut history = vec![json!({
            "role": "system",
            "content": format!(
                "You are the {did} agent.\n\n{}",
                deterministic_capture_text(1200)
            ),
        })];
        let mut bodies = Vec::new();
        for turn in 0..6 {
            let body = |messages: &[Value]| json!({"model": "m", "stream": true, "tools": tools, "messages": messages});
            let call = json!({"role": "assistant", "tool_calls": [{"id": format!("call-{turn}"),
                "type": "function", "function": {"name": "tool_0", "arguments": "{}"}}]});
            let result = |content: String| json!({"role": "tool", "tool_call_id": format!("call-{turn}"), "content": content});
            history.push(
                json!({"role": "user", "content": format!("turn {turn}: audit the next module")}),
            );
            let before_tool = body(&history);
            let mut after_tool = history.clone();
            after_tool.push(call.clone());
            after_tool.push(result(format!(
                "turn {turn} {}",
                deterministic_capture_text(3000)
            )));
            bodies.push([before_tool, body(&after_tool)]);
            history.push(call);
            history.push(result(format!(
                "[tool: tool_0, call_id: call-{turn}, 3007 bytes]"
            )));
            history.push(json!({"role": "assistant",
                "content": format!("turn {turn} {}", deterministic_capture_text(2400))}));
        }
        bodies
    }

    /// Fresh block bytes each turn of `session_bodies(did)` stores under
    /// `chunk`, and the byte offsets of its first call's cuts.
    fn session_block_bytes(
        did: &str,
        chunk: fn(&CaptureLayout) -> Vec<ChunkedBlock>,
    ) -> (Vec<usize>, Vec<usize>) {
        let mut stored = std::collections::BTreeSet::new();
        let mut cuts = Vec::new();
        let fresh = session_bodies(did)
            .iter()
            .map(|calls| {
                let mut fresh = 0;
                for body in calls {
                    let blocks = chunk(&capture_block_layout(body).unwrap());
                    if cuts.is_empty() {
                        cuts = blocks
                            .iter()
                            .scan(0, |end, block| {
                                *end += block.bytes.len();
                                Some(*end)
                            })
                            .collect();
                    }
                    for block in blocks {
                        if stored.insert(block.content_key) {
                            fresh += block.bytes.len();
                        }
                    }
                }
                fresh
            })
            .collect();
        (fresh, cuts)
    }

    fn hash_cut_only(layout: &CaptureLayout) -> Vec<ChunkedBlock> {
        chunk_capture_body(&layout.json)
    }

    /// Two Agent DIDs of the same length. Under rolling-hash cuts alone, the
    /// first hosts a cut inside its own bytes in `session_bodies`, so the
    /// leading block holding the tool schemas closes before the messages that
    /// change; with the second that block runs on into them and the session
    /// stores the tool schemas again.
    const DID_HOSTING_A_CUT: &str = "did:key:z6Mkc6f3ac57944a531490cd39902d0f777715fd005efac9";
    const ORDINARY_DID: &str = "did:key:z6Mk5feceb66ffc86f38d952786c6d696c79c2dbc239dd4e";

    #[test]
    fn a_session_stores_the_same_blocks_whichever_did_its_prompt_names() {
        let hosts_a_cut = |did: &str| {
            let json = capture_block_layout(&session_bodies(did)[0][0])
                .unwrap()
                .json;
            let at = json.find(did).unwrap();
            let (_, cuts) = session_block_bytes(did, hash_cut_only);
            cuts.iter().any(|cut| (at..at + did.len()).contains(cut))
        };
        assert_eq!(DID_HOSTING_A_CUT.len(), ORDINARY_DID.len());
        assert!(hosts_a_cut(DID_HOSTING_A_CUT) && !hosts_a_cut(ORDINARY_DID));
        assert_ne!(
            session_block_bytes(DID_HOSTING_A_CUT, hash_cut_only).0,
            session_block_bytes(ORDINARY_DID, hash_cut_only).0,
            "rolling-hash cuts alone must make block storage depend on the DID for this fixture"
        );

        assert_eq!(
            session_block_bytes(DID_HOSTING_A_CUT, chunk_capture_layout).0,
            session_block_bytes(ORDINARY_DID, chunk_capture_layout).0,
            "every turn must store the same block bytes whichever DID the prompt names"
        );
        let mut stable_blocks = None;
        for did in [DID_HOSTING_A_CUT, ORDINARY_DID] {
            for body in session_bodies(did).iter().flatten() {
                let layout = capture_block_layout(body).unwrap();
                assert!(layout.stable_len >= CHUNK_MIN_SIZE);
                assert!(layout.json[layout.stable_len..].starts_with("\"messages\":"));
                let (mut covered, mut stable) = (0, Vec::new());
                for block in chunk_capture_layout(&layout) {
                    if covered >= layout.stable_len {
                        break;
                    }
                    covered += block.bytes.len();
                    stable.push(block.content_key);
                }
                assert_eq!(
                    covered, layout.stable_len,
                    "{did}: the stable fields must end on a cut"
                );
                assert_eq!(
                    stable_blocks.get_or_insert_with(|| stable.clone()),
                    &stable,
                    "{did}: the stable fields must keep their blocks on every call"
                );
            }
        }
    }

    #[test]
    fn appending_a_block_rewrites_one_short_group_per_manifest_level() {
        const LEAVES: usize = 600;
        fn levels(leaves: &[String]) -> Vec<Vec<Vec<String>>> {
            let mut levels = Vec::new();
            let mut keys = leaves.to_vec();
            while keys.len() > 1 {
                let groups = manifest_groups(&keys)
                    .into_iter()
                    .map(|range| keys[range].to_vec())
                    .collect::<Vec<_>>();
                keys = groups
                    .iter()
                    .map(|group| manifest_node_boundary_key(group))
                    .collect();
                levels.push(groups);
            }
            levels
        }
        let leaves = (0..LEAVES)
            .map(|index| block_content_key(index.to_string().as_bytes()))
            .collect::<Vec<_>>();
        let (mut fresh_groups, mut fresh_entries) = (0, 0);
        for len in 1..LEAVES {
            let before = levels(&leaves[..len]);
            let after = levels(&leaves[..=len]);
            assert!(after.len() <= usize::from(MAX_MANIFEST_HEIGHT));
            for (level, groups) in after.iter().enumerate() {
                let fresh = groups
                    .iter()
                    .filter(|group| before.get(level).is_none_or(|old| !old.contains(group)))
                    .collect::<Vec<_>>();
                assert_eq!(
                    fresh.len(),
                    1,
                    "{len} leaves: an append must rewrite only the tail group of level {level}"
                );
                fresh_groups += 1;
                fresh_entries += fresh[0].len();
            }
        }
        assert!(
            fresh_entries <= fresh_groups * MANIFEST_MIN_GROUP,
            "a rewritten group must average at most {MANIFEST_MIN_GROUP} entries: \
             {fresh_entries} entries in {fresh_groups} groups"
        );
    }

    #[test]
    fn bodies_larger_than_the_maximum_split_within_bounds() {
        let blocks = chunk_capture_body(&"x".repeat(40 * 1024));
        assert!(
            blocks.len() >= 3,
            "a 40 KiB body must split well below the per-block maximum"
        );
        for (index, block) in blocks.iter().enumerate() {
            assert!(block.bytes.len() <= CHUNK_MAX_SIZE);
            if index + 1 < blocks.len() {
                assert!(block.bytes.len() >= CHUNK_MIN_SIZE);
            }
        }
    }

    #[test]
    fn cuts_land_on_utf8_character_boundaries() {
        let multibyte = "λ".repeat(9 * 1024);
        let body = json!({"model": "m", "text": multibyte, "tail": "λ"});
        let canonical = super::super::canonical_json_string(&body).unwrap();
        let blocks = chunk_capture_body(&canonical);
        assert!(blocks.len() >= 2, "the body should span several blocks");
        for block in &blocks {
            assert!(
                std::str::from_utf8(&block.bytes).is_ok(),
                "a block split inside a multi-byte character is not storable as written"
            );
            assert!(block.bytes.len() <= CHUNK_MAX_SIZE + 3);
        }
        let reassembled = blocks.iter().fold(String::new(), |mut out, block| {
            out.push_str(std::str::from_utf8(&block.bytes).unwrap());
            out
        });
        assert_eq!(reassembled, canonical);
    }

    type BlockDocs = BTreeMap<String, (Vec<u8>, String)>;

    /// `blocks` as block documents `block-{n}` committed as `witness-{n}`
    /// under one root node `root`, and the tree that pins them.
    fn stored_tree(blocks: &[ChunkedBlock]) -> (ManifestTree, BlockDocs) {
        assert!((1..=MANIFEST_FANOUT).contains(&blocks.len()));
        let mut docs = BlockDocs::new();
        let mut entries = Vec::new();
        for (index, block) in blocks.iter().enumerate() {
            let entry = ManifestEntry {
                doc_id: format!("block-{index}"),
                content_key: block.content_key.clone(),
                field_commit_cid: format!("witness-{index}"),
                byte_len: u64::try_from(block.bytes.len()).unwrap(),
            };
            docs.insert(
                entry.doc_id.clone(),
                (block.bytes.clone(), entry.field_commit_cid.clone()),
            );
            entries.push(entry);
        }
        let bytes = serde_json::to_vec(&entries).unwrap();
        let root = ManifestEntry {
            doc_id: "root".into(),
            content_key: block_content_key(&bytes),
            field_commit_cid: "root-version".into(),
            byte_len: bytes.len() as u64,
        };
        docs.insert(root.doc_id.clone(), (bytes, root.field_commit_cid.clone()));
        let tree = ManifestTree {
            root,
            height: 1,
            leaves: entries.len(),
        };
        (tree, docs)
    }

    #[test]
    fn shared_manifest_validates_internal_pins_before_following_children() {
        let (tree, store) = stored_tree(&chunk_capture_body(
            r#"{"message":"snow ☃ and ordered bytes"}"#,
        ));
        let value = resolve_tree(tree.clone(), |entry| Ok(store[&entry.doc_id].clone())).unwrap();
        assert_eq!(value["message"], "snow ☃ and ordered bytes");
        let mut reads = 0;
        assert!(resolve_tree(tree.clone(), |entry| {
            reads += 1;
            let (bytes, _) = store[&entry.doc_id].clone();
            Ok((bytes, "wrong-version".into()))
        })
        .is_err());
        assert_eq!(reads, 1, "unverified internal nodes must not be followed");
        let mut wrong_count = tree.clone();
        wrong_count.leaves += 1;
        assert!(resolve_tree(wrong_count, |entry| Ok(store[&entry.doc_id].clone())).is_err());
        let mut wrong_height = tree;
        wrong_height.height = MAX_MANIFEST_HEIGHT + 1;
        assert!(resolve_tree(wrong_height, |_| panic!(
            "invalid height must fail before reading"
        ))
        .is_err());
    }

    #[test]
    fn tree_round_trip_reassembles_the_exact_canonical_bytes_and_numbers() {
        let body: Value = serde_json::from_str(&format!(
            r#"{{"integer":9007199254740991,"negative":-17,"decimal":1.25,"exponent":1e+20,"subnormal":5e-324,"extreme":1.7976931348623157e308,"awkward":1.2345678901234567,"payload":"{}"}}"#,
            deterministic_capture_text(12 * 1024)
        ))
        .unwrap();
        let canonical = super::super::canonical_json_string(&body).unwrap();
        let blocks = chunk_capture_body(&canonical);
        assert!(blocks.len() > 1, "the body should span several blocks");
        let (tree, store) = stored_tree(&blocks);
        let resolved = resolve_tree(tree, |entry| Ok(store[&entry.doc_id].clone())).unwrap();
        assert_eq!(
            super::super::canonical_json_string(&resolved).unwrap(),
            canonical
        );
        assert_eq!(resolved, body);
        assert_eq!(resolved["integer"].as_u64(), Some(9_007_199_254_740_991));
        assert_eq!(resolved["negative"].as_i64(), Some(-17));
        assert_eq!(resolved["decimal"].as_f64(), Some(1.25));
        assert_eq!(resolved["exponent"].as_f64(), Some(1e20));
        assert_eq!(resolved["subnormal"].as_f64(), Some(f64::from_bits(1)));
        assert_eq!(resolved["extreme"].as_f64(), Some(f64::MAX));
        assert_eq!(resolved["awkward"].as_f64(), Some(1.234_567_890_123_456_7));
    }

    #[test]
    fn capture_container_keeps_body_and_provenance_trees_apart() {
        let tree = |doc_id: &str| ManifestTree {
            root: ManifestEntry {
                doc_id: doc_id.into(),
                content_key: "hash".into(),
                field_commit_cid: "commit".into(),
                byte_len: 2,
            },
            height: 0,
            leaves: 1,
        };
        let stored = encode_container(
            &encode_tree(tree("request")).unwrap(),
            &encode_tree(tree("provenance")).unwrap(),
        )
        .unwrap();
        for (kind, expected) in [
            (CapturePayloadKind::RequestBody, "request"),
            (CapturePayloadKind::ProvenancePayload, "provenance"),
        ] {
            assert_eq!(
                decode_capture_record(super::super::CAPTURE_VERSION, &stored, kind).unwrap(),
                tree(expected)
            );
        }

        let mut malformed: Value = serde_json::from_str(&stored).unwrap();
        malformed["request_body"]["gents_lossless_json"] = json!(99);
        assert!(decode_capture_record(
            super::super::CAPTURE_VERSION,
            &malformed.to_string(),
            CapturePayloadKind::RequestBody,
        )
        .is_err());
    }
}
