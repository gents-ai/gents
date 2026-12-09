//! Rewrites a sentence's text into words worth hearing: markdown links keep
//! their text, bare URLs and version numbers name themselves, issue references
//! become "pull request", git hashes are not spelt out, file paths keep their
//! name, and arrows read as "to".

use std::sync::LazyLock;

use regex::Regex;

/// What the profile says instead of the constants below.
#[derive(Clone, Debug)]
pub struct Phrases {
    /// Said for `#123`, as in `pull request 123`.
    pub pull_request: String,
    /// Said for a bare URL.
    pub link: String,
    /// Said for a git hash, as in `commit 4f2a`.
    pub commit: String,
    /// Said for `v1.2.3`.
    pub version: String,
}

impl Default for Phrases {
    fn default() -> Self {
        Self {
            pull_request: "pull request".into(),
            link: "a link".into(),
            commit: "commit".into(),
            version: "version".into(),
        }
    }
}

static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[([^\]]*)\]\((?:[^()\s]*)\)").unwrap());
static URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:https?://|www\.)[^\s<>()\[\]]+").unwrap());
static ISSUE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|[\s(])#(\d{1,7})\b").unwrap());
static HASH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[0-9a-f]{7,40}\b").unwrap());
static PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:[\w.\-]+/)+[\w\-]+(?:\.[\w\-]+)*").unwrap());
static VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bv(\d+(?:\.\d+)+)\b").unwrap());
static ARROW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*(?:->|→|=>)\s*").unwrap());
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]{2,}").unwrap());
static SPACE_BEFORE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+([,.;:!?])").unwrap());

/// `text` as it should be spoken. `text` is one sentence, already stripped of
/// markdown emphasis and code by the caller.
pub fn sentence(text: &str, phrases: &Phrases) -> String {
    let linked = LINK.replace_all(text, "$1");
    let urls = URL.replace_all(&linked, &phrases.link);
    let issues = ISSUE.replace_all(&urls, |captures: &regex::Captures<'_>| {
        format!("{}{} {}", &captures[1], phrases.pull_request, &captures[2])
    });
    let commits = HASH.replace_all(&issues, |captures: &regex::Captures<'_>| {
        let hash = captures.get(0).map_or("", |matched| matched.as_str());
        match reads_as_hash(hash) {
            true => format!("{} {}", phrases.commit, &hash[..4]),
            false => hash.to_owned(),
        }
    });
    let paths = PATH.replace_all(&commits, |captures: &regex::Captures<'_>| {
        let path = &captures[0];
        file_name(path).unwrap_or_else(|| path.to_owned())
    });
    let versions = VERSION.replace_all(&paths, format!("{} $1", phrases.version).as_str());
    let arrows = ARROW.replace_all(&versions, " to ");
    let cleaned = SPACES.replace_all(&arrows, " ");
    let cleaned = SPACE_BEFORE.replace_all(&cleaned, "$1");
    cleaned.trim().to_owned()
}

/// A path's last component without a file extension, when the whole thing
/// reads as a path rather than two words joined by a slash.
fn file_name(path: &str) -> Option<String> {
    let (folder, name) = path.rsplit_once('/')?;
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) => (stem, Some(extension)),
        None => (name, None),
    };
    let reads_as_path = folder.contains(['.', '-', '_']);
    let reads_as_file = extension.is_some_and(|extension| {
        (1..=5).contains(&extension.len()) && extension.bytes().all(|byte| byte.is_ascii_alphabetic())
    });
    if (!reads_as_path && !reads_as_file) || stem.is_empty() {
        return None;
    }
    Some(stem.to_owned())
}

/// A hash is 7 to 40 hex characters with at least one digit and one letter;
/// all digits is a number and all letters is a word.
fn reads_as_hash(text: &str) -> bool {
    text.bytes().any(|byte| byte.is_ascii_digit()) && text.bytes().any(|byte| byte.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spoken(text: &str) -> String {
        sentence(text, &Phrases::default())
    }

    #[test]
    fn links_keep_their_text_and_bare_urls_are_a_link() {
        assert_eq!(spoken("Read [the guide](https://example.com/x?y=1) first."), "Read the guide first.");
        assert_eq!(spoken("See https://example.com for more."), "See a link for more.");
        assert_eq!(spoken("Go to www.example.com now."), "Go to a link now.");
    }

    #[test]
    fn issues_are_pull_requests() {
        assert_eq!(spoken("Fixed in #123."), "Fixed in pull request 123.");
        assert_eq!(spoken("See (#42) and #7."), "See (pull request 42) and pull request 7.");
        assert_eq!(spoken("#10000000 stays as it is."), "#10000000 stays as it is.");
    }

    #[test]
    fn a_git_hash_is_a_commit_and_its_first_four() {
        assert_eq!(spoken("Merge 4f2a9c1 into main."), "Merge commit 4f2a into main.");
        assert_eq!(
            spoken("at b3e5d0c9f1a24e6b7c8d9e0f1a2b3c4d5e6f7a8b now"),
            "at commit b3e5 now"
        );
    }

    #[test]
    fn numbers_and_words_are_not_hashes() {
        assert_eq!(spoken("It took 1234567 seconds."), "It took 1234567 seconds.");
        assert_eq!(spoken("the deadbeef cafe facade"), "the deadbeef cafe facade");
    }

    #[test]
    fn paths_keep_their_last_component() {
        assert_eq!(spoken("Edit crates/gents-voice/src/sentences.rs now."), "Edit sentences now.");
        assert_eq!(spoken("See docs/design.md."), "See design.");
        assert_eq!(spoken("In src/engine.rs it is set."), "In engine it is set.");
    }

    #[test]
    fn versions_are_versions_and_arrows_read_to() {
        assert_eq!(spoken("Ship v1.2.3 today."), "Ship version 1.2.3 today.");
        assert_eq!(spoken("Input -> output."), "Input to output.");
        assert_eq!(spoken("A → B → C."), "A to B to C.");
    }

    #[test]
    fn numbers_and_units_survive_and_leftovers_collapse() {
        assert_eq!(spoken("It used 1,200 tokens and 3.5 GB of RAM."), "It used 1,200 tokens and 3.5 GB of RAM.");
        assert_eq!(spoken("Done  ->  now ."), "Done to now.");
    }

    #[test]
    fn the_profile_names_what_is_said() {
        let phrases = Phrases {
            pull_request: "issue".into(),
            link: "a web address".into(),
            commit: "hash".into(),
            version: "release".into(),
        };
        assert_eq!(
            sentence("See #9 at https://x.dev and v2.0.1.", &phrases),
            "See issue 9 at a web address and release 2.0.1."
        );
    }
}
