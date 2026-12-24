//! Pure-Rust Model2Vec static embedding inference for `blink-multilingual-64M-int8`.
//!
//! Implements the exact pipeline used by `model2vec-rs` for this model:
//! - Safetensors `I8` embedding matrix (`[vocab, 256]`) with zero-copy borrowing
//!   for release-embedded weights.
//! - HuggingFace `tokenizer.json` with `added_tokens` (leftmost-longest match),
//!   `BertNormalizer`, `BertPreTokenizer` + `FixedLength`, and greedy longest-match
//!   `WordPiece`.
//! - Integer row-sum mean pooling (skipping `[UNK]`) with L2 normalization.

use rapidhash::RapidHashMap;
use serde::Deserialize;

use crate::unicode_tables::{
    is_bert_control, is_bert_punctuation, is_bert_whitespace, is_chinese_char,
};
use crate::DIMENSIONS;

const DEFAULT_MAX_LENGTH: usize = 512;

#[derive(Deserialize)]
struct RawConfig {
    #[serde(default = "default_max_length")]
    max_length: Option<usize>,
    #[serde(default = "default_normalize")]
    normalize: bool,
}

fn default_max_length() -> Option<usize> {
    Some(DEFAULT_MAX_LENGTH)
}

fn default_normalize() -> bool {
    true
}

#[derive(Deserialize)]
struct TensorMeta {
    dtype: String,
    shape: Vec<usize>,
    data_offsets: [usize; 2],
}

#[derive(Deserialize)]
struct RawTokenizer {
    #[serde(default)]
    added_tokens: Vec<RawAddedToken>,
    normalizer: Option<RawNormalizer>,
    pre_tokenizer: Option<RawPreTokenizer>,
    model: RawWordPieceModel,
}

#[derive(Deserialize)]
struct RawAddedToken {
    id: u32,
    content: String,
    #[serde(default)]
    single_word: bool,
    #[serde(default)]
    lstrip: bool,
    #[serde(default)]
    rstrip: bool,
    #[serde(default)]
    normalized: bool,
}

#[derive(Deserialize)]
struct RawNormalizer {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default = "default_true")]
    clean_text: bool,
    #[serde(default = "default_true")]
    handle_chinese_chars: bool,
    #[serde(default)]
    strip_accents: Option<bool>,
    #[serde(default = "default_true")]
    lowercase: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
struct RawPreTokenizer {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    pretokenizers: Vec<RawPreTokenizer>,
    length: Option<usize>,
}

#[derive(Deserialize)]
struct RawWordPieceModel {
    #[serde(rename = "type")]
    kind: String,
    unk_token: String,
    continuing_subword_prefix: String,
    max_input_chars_per_word: usize,
    vocab: RapidHashMap<String, u32>,
}

struct TrieNode {
    children: Vec<(u8, u32)>,
    value: Option<u32>,
}

impl TrieNode {
    fn new() -> Self {
        Self {
            children: Vec::new(),
            value: None,
        }
    }
}

struct ByteTrie {
    nodes: Vec<TrieNode>,
    first_bytes: [bool; 256],
}

impl ByteTrie {
    fn build(entries: impl IntoIterator<Item = (String, u32)>) -> Self {
        let mut nodes = vec![TrieNode::new()];
        let mut first_bytes = [false; 256];
        for (key, id) in entries {
            let bytes = key.as_bytes();
            if bytes.is_empty() {
                continue;
            }
            first_bytes[bytes[0] as usize] = true;
            let mut cur = 0usize;
            for &b in bytes {
                let next = match nodes[cur]
                    .children
                    .binary_search_by_key(&b, |&(edge, _)| edge)
                {
                    Ok(pos) => nodes[cur].children[pos].1 as usize,
                    Err(pos) => {
                        let idx = nodes.len();
                        nodes.push(TrieNode::new());
                        nodes[cur].children.insert(pos, (b, idx as u32));
                        idx
                    }
                };
                cur = next;
            }
            nodes[cur].value = Some(id);
        }
        Self { nodes, first_bytes }
    }

    #[inline]
    fn longest_prefix(&self, bytes: &[u8]) -> Option<(u32, usize)> {
        let &first = bytes.first()?;
        if !self.first_bytes[first as usize] {
            return None;
        }
        let mut cur = 0usize;
        let mut best = None;
        for (i, &b) in bytes.iter().enumerate() {
            let children = &self.nodes[cur].children;
            let Ok(pos) = children.binary_search_by_key(&b, |&(edge, _)| edge) else {
                break;
            };
            cur = children[pos].1 as usize;
            if let Some(id) = self.nodes[cur].value {
                best = Some((id, i + 1));
            }
        }
        best
    }
}

struct WordPieceTokenizer {
    clean_text: bool,
    handle_chinese_chars: bool,
    lowercase: bool,
    fixed_length: Option<usize>,
    unk_id: Option<u32>,
    continuing_subword_prefix: String,
    max_input_chars_per_word: usize,
    vocab: RapidHashMap<String, u32>,
    added_tokens: ByteTrie,
}

impl WordPieceTokenizer {
    fn from_json(bytes: &[u8]) -> Result<Self, String> {
        let raw: RawTokenizer =
            serde_json::from_slice(bytes).map_err(|e| format!("parsing tokenizer.json: {e}"))?;

        let norm = raw
            .normalizer
            .ok_or_else(|| "tokenizer.json is missing a normalizer".to_owned())?;
        if norm.kind != "BertNormalizer" {
            return Err(format!("unsupported normalizer type: {}", norm.kind));
        }
        if norm.strip_accents == Some(true) {
            return Err("BertNormalizer strip_accents=true is not supported".to_owned());
        }

        let fixed_length = parse_pre_tokenizer(raw.pre_tokenizer.as_ref())?;

        if raw.model.kind != "WordPiece" {
            return Err(format!(
                "unsupported tokenizer model type: {}",
                raw.model.kind
            ));
        }

        let mut added = Vec::with_capacity(raw.added_tokens.len());
        for token in raw.added_tokens {
            if token.single_word || token.lstrip || token.rstrip || token.normalized {
                return Err(format!(
                    "unsupported added_token flags on token {:?}",
                    token.content
                ));
            }
            added.push((token.content, token.id));
        }
        let added_tokens = ByteTrie::build(added);

        let unk_id = raw.model.vocab.get(&raw.model.unk_token).copied();

        Ok(Self {
            clean_text: norm.clean_text,
            handle_chinese_chars: norm.handle_chinese_chars,
            lowercase: norm.lowercase,
            fixed_length,
            unk_id,
            continuing_subword_prefix: raw.model.continuing_subword_prefix,
            max_input_chars_per_word: raw.model.max_input_chars_per_word,
            vocab: raw.model.vocab,
            added_tokens,
        })
    }

    fn encode_ids_into(&self, text: &str, out: &mut Vec<u32>) {
        let mut normalized = String::new();
        let mut subword_buf = self.continuing_subword_prefix.clone();
        let bytes = text.as_bytes();
        let mut start = 0usize;
        let mut i = 0usize;

        while i < bytes.len() {
            if let Some((id, len)) = self.added_tokens.longest_prefix(&bytes[i..]) {
                self.encode_span(&text[start..i], out, &mut normalized, &mut subword_buf);
                out.push(id);
                i += len;
                start = i;
            } else {
                i += text[i..].chars().next().map_or(1, char::len_utf8);
            }
        }
        self.encode_span(&text[start..], out, &mut normalized, &mut subword_buf);
    }

    fn encode_span(
        &self,
        span: &str,
        out: &mut Vec<u32>,
        normalized: &mut String,
        subword_buf: &mut String,
    ) {
        if span.is_empty() {
            return;
        }
        normalized.clear();
        self.normalize_into(span, normalized);

        let mut token_start: Option<usize> = None;
        for (idx, c) in normalized.char_indices() {
            if c.is_whitespace() {
                if let Some(start) = token_start.take() {
                    self.emit_pretoken(&normalized[start..idx], out, subword_buf);
                }
            } else if is_bert_punctuation(c) {
                if let Some(start) = token_start.take() {
                    self.emit_pretoken(&normalized[start..idx], out, subword_buf);
                }
                let end = idx + c.len_utf8();
                self.emit_pretoken(&normalized[idx..end], out, subword_buf);
            } else if token_start.is_none() {
                token_start = Some(idx);
            }
        }
        if let Some(start) = token_start {
            self.emit_pretoken(&normalized[start..], out, subword_buf);
        }
    }

    fn normalize_into(&self, input: &str, out: &mut String) {
        out.reserve(input.len());
        for c in input.chars() {
            if self.clean_text {
                if c == '\0' || c == '\u{FFFD}' || is_bert_control(c) {
                    continue;
                }
                if is_bert_whitespace(c) {
                    out.push(' ');
                    continue;
                }
            }
            if self.handle_chinese_chars && is_chinese_char(c) {
                out.push(' ');
                out.push(c);
                out.push(' ');
                continue;
            }
            if self.lowercase {
                if c.is_ascii() {
                    out.push(c.to_ascii_lowercase());
                } else {
                    out.extend(c.to_lowercase());
                }
            } else {
                out.push(c);
            }
        }
    }

    fn emit_pretoken(&self, word: &str, out: &mut Vec<u32>, subword_buf: &mut String) {
        match self.fixed_length {
            None => self.word_to_ids(word, out, subword_buf),
            Some(limit) => {
                let mut rest = word;
                while rest.len() > limit {
                    let Some((split, _)) = rest.char_indices().nth(limit) else {
                        break;
                    };
                    self.word_to_ids(&rest[..split], out, subword_buf);
                    rest = &rest[split..];
                }
                self.word_to_ids(rest, out, subword_buf);
            }
        }
    }

    fn word_to_ids(&self, word: &str, out: &mut Vec<u32>, subword_buf: &mut String) {
        if word.len() > self.max_input_chars_per_word
            && word.chars().count() > self.max_input_chars_per_word
        {
            if let Some(unk) = self.unk_id {
                out.push(unk);
            }
            return;
        }

        let mark = out.len();
        let prefix_len = self.continuing_subword_prefix.len();
        let mut start = 0usize;

        while start < word.len() {
            let mut end = word.len();
            let mut matched = None;
            while end > start {
                let candidate = if start == 0 {
                    &word[start..end]
                } else {
                    subword_buf.truncate(prefix_len);
                    subword_buf.push_str(&word[start..end]);
                    subword_buf.as_str()
                };
                if let Some(&id) = self.vocab.get(candidate) {
                    matched = Some((id, end));
                    break;
                }
                end -= 1;
                while end > start && !word.is_char_boundary(end) {
                    end -= 1;
                }
            }

            match matched {
                Some((id, next_start)) => {
                    out.push(id);
                    start = next_start;
                }
                None => {
                    out.truncate(mark);
                    if let Some(unk) = self.unk_id {
                        out.push(unk);
                    }
                    return;
                }
            }
        }
    }
}

fn parse_pre_tokenizer(pre: Option<&RawPreTokenizer>) -> Result<Option<usize>, String> {
    let pre = pre.ok_or_else(|| "tokenizer.json is missing a pre_tokenizer".to_owned())?;
    match pre.kind.as_str() {
        "BertPreTokenizer" => Ok(None),
        "Sequence" => match pre.pretokenizers.as_slice() {
            [first] if first.kind == "BertPreTokenizer" => Ok(None),
            [first, second] if first.kind == "BertPreTokenizer" && second.kind == "FixedLength" => {
                let length = second.length.unwrap_or(5);
                if length == 0 {
                    return Err("FixedLength pre_tokenizer length must be non-zero".to_owned());
                }
                Ok(Some(length))
            }
            _ => Err("unsupported pre_tokenizer Sequence".to_owned()),
        },
        other => Err(format!("unsupported pre_tokenizer type: {other}")),
    }
}

fn parse_safetensors_i8(bytes: &[u8]) -> Result<(usize, usize), String> {
    let len_bytes: [u8; 8] = bytes
        .get(..8)
        .ok_or_else(|| "safetensors file is shorter than 8 bytes".to_owned())?
        .try_into()
        .map_err(|_| "safetensors header length slice error".to_owned())?;
    let header_len = usize::try_from(u64::from_le_bytes(len_bytes))
        .map_err(|_| "safetensors header length exceeds usize".to_owned())?;
    let data_base = 8usize
        .checked_add(header_len)
        .ok_or_else(|| "safetensors header length overflow".to_owned())?;
    let header_slice = bytes
        .get(8..data_base)
        .ok_or_else(|| "safetensors header extends past end of file".to_owned())?;

    let header: RapidHashMap<String, serde_json::Value> = serde_json::from_slice(header_slice)
        .map_err(|e| format!("parsing safetensors header: {e}"))?;
    let meta_val = header
        .get("embeddings")
        .ok_or_else(|| "safetensors header is missing 'embeddings' tensor".to_owned())?;
    let meta: TensorMeta = serde_json::from_value(meta_val.clone())
        .map_err(|e| format!("parsing 'embeddings' tensor metadata: {e}"))?;

    if meta.dtype != "I8" {
        return Err(format!(
            "expected I8 embeddings tensor, found {}",
            meta.dtype
        ));
    }
    if meta.shape.len() != 2 {
        return Err(format!(
            "expected 2D embeddings tensor, found shape {:?}",
            meta.shape
        ));
    }
    let rows = meta.shape[0];
    let dim = meta.shape[1];
    if dim != DIMENSIONS {
        return Err(format!(
            "expected {DIMENSIONS}-dimensional embeddings, found {dim}"
        ));
    }
    let expected_bytes = rows
        .checked_mul(dim)
        .ok_or_else(|| "embeddings tensor size overflow".to_owned())?;
    let [start_off, end_off] = meta.data_offsets;
    if end_off < start_off || end_off - start_off != expected_bytes {
        return Err(format!(
            "embeddings data_offsets [{start_off}, {end_off}] do not match shape [{rows}, {dim}]"
        ));
    }
    let data_start = data_base
        .checked_add(start_off)
        .ok_or_else(|| "embeddings data start overflow".to_owned())?;
    let data_end = data_base
        .checked_add(end_off)
        .ok_or_else(|| "embeddings data end overflow".to_owned())?;
    if data_end > bytes.len() {
        return Err("embeddings tensor extends past end of safetensors buffer".to_owned());
    }

    Ok((data_start, rows))
}

enum WeightsStorage {
    #[cfg_attr(debug_assertions, allow(dead_code))]
    Borrowed(&'static [u8]),
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    Owned(Vec<u8>),
}

impl WeightsStorage {
    #[inline]
    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Borrowed(slice) => slice,
            Self::Owned(vec) => vec.as_slice(),
        }
    }
}

pub(crate) struct StaticModel {
    tokenizer: WordPieceTokenizer,
    weights: WeightsStorage,
    data_offset: usize,
    vocab_rows: usize,
    max_length: Option<usize>,
    normalize: bool,
}

impl StaticModel {
    #[cfg_attr(debug_assertions, allow(dead_code))]
    pub(crate) fn from_static_bytes(
        tokenizer_bytes: &[u8],
        weights_bytes: &'static [u8],
        config_bytes: &[u8],
    ) -> Result<Self, String> {
        let (data_offset, vocab_rows) = parse_safetensors_i8(weights_bytes)?;
        Self::build(
            tokenizer_bytes,
            WeightsStorage::Borrowed(weights_bytes),
            data_offset,
            vocab_rows,
            config_bytes,
        )
    }

    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    pub(crate) fn from_owned_bytes(
        tokenizer_bytes: &[u8],
        weights_bytes: Vec<u8>,
        config_bytes: &[u8],
    ) -> Result<Self, String> {
        let (data_offset, vocab_rows) = parse_safetensors_i8(&weights_bytes)?;
        Self::build(
            tokenizer_bytes,
            WeightsStorage::Owned(weights_bytes),
            data_offset,
            vocab_rows,
            config_bytes,
        )
    }

    fn build(
        tokenizer_bytes: &[u8],
        weights: WeightsStorage,
        data_offset: usize,
        vocab_rows: usize,
        config_bytes: &[u8],
    ) -> Result<Self, String> {
        let cfg: RawConfig = serde_json::from_slice(config_bytes)
            .map_err(|e| format!("parsing config.json: {e}"))?;
        let tokenizer = WordPieceTokenizer::from_json(tokenizer_bytes)?;
        Ok(Self {
            tokenizer,
            weights,
            data_offset,
            vocab_rows,
            max_length: cfg.max_length,
            normalize: cfg.normalize,
        })
    }

    pub(crate) fn encode(&self, sentences: &[String]) -> Vec<Vec<f32>> {
        let mut ids = Vec::new();
        sentences
            .iter()
            .map(|sentence| {
                ids.clear();
                self.tokenizer.encode_ids_into(sentence, &mut ids);
                self.pool_ids(&ids)
            })
            .collect()
    }

    pub(crate) fn encode_single(&self, sentence: &str) -> Vec<f32> {
        let mut ids = Vec::new();
        self.tokenizer.encode_ids_into(sentence, &mut ids);
        self.pool_ids(&ids)
    }

    #[cfg(test)]
    pub(crate) fn tokenize_for_test(&self, text: &str) -> Vec<u32> {
        let mut ids = Vec::new();
        self.tokenizer.encode_ids_into(text, &mut ids);
        ids
    }

    fn pool_ids(&self, ids: &[u32]) -> Vec<f32> {
        let ids = match self.max_length {
            Some(limit) => &ids[..limit.min(ids.len())],
            None => ids,
        };

        let table = &self.weights.as_bytes()[self.data_offset..];
        let unk_id = self.tokenizer.unk_id;
        let max_per_chunk = (i32::MAX as usize) / 128;

        let mut sum = [0.0_f32; DIMENSIONS];
        let mut count = 0usize;

        for chunk in ids.chunks(max_per_chunk) {
            let mut acc = [0_i32; DIMENSIONS];
            for &id in chunk {
                if Some(id) == unk_id {
                    continue;
                }
                let row_idx = id as usize;
                if row_idx >= self.vocab_rows {
                    continue;
                }
                let row_start = row_idx * DIMENSIONS;
                let row = &table[row_start..row_start + DIMENSIONS];
                for (a, &b) in acc.iter_mut().zip(row) {
                    *a += i32::from(b as i8);
                }
                count += 1;
            }
            for (s, a) in sum.iter_mut().zip(acc) {
                *s += a as f32;
            }
        }

        let denom = count.max(1) as f32;
        if self.normalize {
            let mut sq = 0.0_f32;
            for x in &mut sum {
                *x /= denom;
                sq += *x * *x;
            }
            let norm = sq.sqrt().max(1e-12);
            for x in &mut sum {
                *x /= norm;
            }
        } else {
            for x in &mut sum {
                *x /= denom;
            }
        }

        sum.to_vec()
    }
}
