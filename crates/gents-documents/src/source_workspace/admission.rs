//! Which tags, paths, trees and sizes a source workspace admits (Lean
//! `SourceWorkspace`). Every grammar here is ASCII: a letter or digit of
//! another script is refused.

use serde::{Deserialize, Serialize};

pub const MAX_TAGS: usize = 16;
pub const MAX_TAG_BYTES: usize = 64;
pub const MAX_PATH_SEGMENTS: usize = 16;
pub const MAX_PATH_BYTES: usize = 255;
pub const MAX_FILES: usize = 256;
pub const MAX_TEXT_BYTES: u64 = 1024 * 1024;
pub const MAX_BLOB_BYTES: u64 = 256 * 1024;
pub const MAX_WORKSPACE_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_CASES: usize = 64;
pub const MAX_CASE_BYTES: u64 = 256 * 1024;

const RESERVED_ROOTS: [&str; 3] = ["target", "vendor", ".cargo"];
const OBEYED_NAMES: [&str; 14] = [
    "build.rs",
    "cargo.toml",
    "cargo.lock",
    "rust-toolchain",
    "rust-toolchain.toml",
    "go.mod",
    "go.sum",
    "go.work",
    "go.work.sum",
    "afb.toml",
    "manifold.json",
    "package.json",
    "tsconfig.json",
    "pyproject.toml",
];
const CASE_ROOT: &str = "tests";
const ASSET_ROOT: &str = "assets";

fn tag_part(part: &str) -> bool {
    let named = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    part.bytes().next().is_some_and(named)
        && part
            .bytes()
            .all(|byte| named(byte) || matches!(byte, b'.' | b'_' | b'-'))
}

pub fn tag_admitted(tag: &str) -> bool {
    let mut parts = tag.split(':');
    tag.len() <= MAX_TAG_BYTES
        && match (parts.next(), parts.next(), parts.next()) {
            (Some(value), None, _) => tag_part(value),
            (Some(scope), Some(value), None) => tag_part(scope) && tag_part(value),
            _ => false,
        }
}

/// The stored form of a tag set: each tag once, in order.
pub fn canonical_tags<T>(tags: &[T]) -> Vec<String>
where
    T: AsRef<str>,
{
    let mut stored: Vec<String> = tags.iter().map(|tag| tag.as_ref().to_owned()).collect();
    stored.sort_unstable();
    stored.dedup();
    stored
}

/// The stored form of `tags`, or nothing when a tag is outside the grammar
/// or the set holds more than [`MAX_TAGS`].
pub fn admitted_tags<T>(tags: &[T]) -> Option<Vec<String>>
where
    T: AsRef<str>,
{
    let stored = canonical_tags(tags);
    (tags.iter().all(|tag| tag_admitted(tag.as_ref())) && stored.len() <= MAX_TAGS)
        .then_some(stored)
}

fn segment_admitted(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        && segment != "."
        && segment != ".."
}

fn segments_admitted(segments: &[&str]) -> bool {
    let Some(root) = segments.first() else {
        return false;
    };
    let folded = root.to_ascii_lowercase();
    let role_root = |name: &str| name == CASE_ROOT || name == ASSET_ROOT;
    segments.len() <= MAX_PATH_SEGMENTS
        && segments.iter().all(|segment| segment_admitted(segment))
        && !RESERVED_ROOTS.contains(&folded.as_str())
        && segments
            .iter()
            .all(|segment| !OBEYED_NAMES.contains(&segment.to_ascii_lowercase().as_str()))
        && (!role_root(&folded) || (role_root(root) && segments.len() > 1))
}

pub fn path_admitted(path: &str) -> bool {
    path.len() <= MAX_PATH_BYTES && segments_admitted(&path.split('/').collect::<Vec<_>>())
}

/// Whether two paths cannot both be materialized the same way on every
/// volume: one is the other or a directory of it, or they part at a segment
/// that is one name spelled two ways.
pub fn collide(left: &str, right: &str) -> bool {
    for (left, right) in left.split('/').zip(right.split('/')) {
        if !left.eq_ignore_ascii_case(right) {
            return false;
        }
        if left != right {
            return true;
        }
    }
    true
}

/// The pair a refused tree names: the first path, in the order given, that
/// collides with a later one, and that later one.
pub fn first_collision<T>(paths: &[T]) -> Option<(&str, &str)>
where
    T: AsRef<str>,
{
    paths.iter().enumerate().find_map(|(index, path)| {
        paths[index + 1..]
            .iter()
            .find(|other| collide(path.as_ref(), other.as_ref()))
            .map(|other| (path.as_ref(), other.as_ref()))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TreeCheck {
    Admitted,
    TooManyFiles,
    PathRefused,
    Collision,
}

/// The whole tree, checked before any file is materialized: the number of
/// files found, then each path, then every pair.
pub fn tree_checked<T>(paths: &[T]) -> TreeCheck
where
    T: AsRef<str>,
{
    if paths.len() > MAX_FILES {
        TreeCheck::TooManyFiles
    } else if !paths.iter().all(|path| path_admitted(path.as_ref())) {
        TreeCheck::PathRefused
    } else if first_collision(paths).is_some() {
        TreeCheck::Collision
    } else {
        TreeCheck::Admitted
    }
}

/// A file's role, read from its path and never stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Source,
    Case,
    Asset,
}

pub fn role_of(path: &str) -> Role {
    match path.split('/').next() {
        Some(CASE_ROOT) => Role::Case,
        Some(ASSET_ROOT) => Role::Asset,
        _ => Role::Source,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    Text,
    Blob,
    Invalid,
}

/// The SDL cannot require exactly one of `text` and `blob`; a file holding
/// both or neither is invalid.
pub fn content_of(has_text: bool, has_blob: bool) -> Content {
    match (has_text, has_blob) {
        (true, false) => Content::Text,
        (false, true) => Content::Blob,
        _ => Content::Invalid,
    }
}

pub fn content_for_role(role: Role) -> Content {
    match role {
        Role::Asset => Content::Blob,
        Role::Source | Role::Case => Content::Text,
    }
}

/// What a snapshot read of one file; `bytes` is the size of its content as
/// read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileFacts {
    pub path: String,
    pub content: Content,
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Budget {
    Admitted,
    TooManyFiles,
    InvalidContent,
    RoleContent,
    TextTooLarge,
    BlobTooLarge,
    WorkspaceTooLarge,
    TooManyCases,
    CasesTooLarge,
}

fn total<'a>(files: impl Iterator<Item = &'a FileFacts>) -> u64 {
    files.fold(0, |sum, file| sum.saturating_add(file.bytes))
}

/// Whether the files a snapshot read are within the workspace's budgets, and
/// the first it exceeds.
pub fn workspace_budgets_admitted(files: &[FileFacts]) -> Budget {
    let cases = || {
        files
            .iter()
            .filter(|file| role_of(&file.path) == Role::Case)
    };
    let oversized = |content: Content, limit: u64| {
        files
            .iter()
            .any(|file| file.content == content && file.bytes > limit)
    };
    if files.len() > MAX_FILES {
        Budget::TooManyFiles
    } else if files.iter().any(|file| file.content == Content::Invalid) {
        Budget::InvalidContent
    } else if files
        .iter()
        .any(|file| file.content != content_for_role(role_of(&file.path)))
    {
        Budget::RoleContent
    } else if oversized(Content::Text, MAX_TEXT_BYTES) {
        Budget::TextTooLarge
    } else if oversized(Content::Blob, MAX_BLOB_BYTES) {
        Budget::BlobTooLarge
    } else if total(files.iter()) > MAX_WORKSPACE_BYTES {
        Budget::WorkspaceTooLarge
    } else if cases().count() > MAX_CASES {
        Budget::TooManyCases
    } else if total(cases()) > MAX_CASE_BYTES {
        Budget::CasesTooLarge
    } else {
        Budget::Admitted
    }
}
