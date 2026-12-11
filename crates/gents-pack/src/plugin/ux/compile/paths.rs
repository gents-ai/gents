//! Paths inside a page's source bundle: `/`-separated, relative to the
//! bundle root, with no `.` or `..` segment once normalized.

use super::PageCompileError;

/// How a source file is parsed, decided by its extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SourceKind {
    TypeScript,
    Tsx,
    /// JavaScript, with JSX admitted.
    JavaScript,
}

/// The extensions an extensionless import tries, in order.
const RESOLVED_EXTENSIONS: &[&str] = &["ts", "tsx", "js", "jsx", "mjs", "mts"];

/// The source a TypeScript project may hold behind an import that names the
/// emitted file.
const EMITTED_FROM: &[(&str, &[&str])] =
    &[("js", &["ts", "tsx"]), ("jsx", &["tsx"]), ("mjs", &["mts"])];

pub(super) fn source_kind(path: &str) -> Option<SourceKind> {
    match extension(path)? {
        "ts" | "mts" => Some(SourceKind::TypeScript),
        "tsx" => Some(SourceKind::Tsx),
        "js" | "jsx" | "mjs" => Some(SourceKind::JavaScript),
        _ => None,
    }
}

fn extension(path: &str) -> Option<&str> {
    let name = path.rsplit('/').next()?;
    name.rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map(|(_, extension)| extension)
}

fn invalid(path: &str, reason: &'static str) -> PageCompileError {
    PageCompileError::InvalidPath {
        path: path.to_owned(),
        reason,
    }
}

/// The normalized form of a bundle key or entry path: `./a/b.ts` and
/// `a/b.ts` are the same file.
pub(super) fn normalize(path: &str) -> Result<String, PageCompileError> {
    if path
        .chars()
        .any(|c| c.is_control() || matches!(c, '\\' | '\u{2028}' | '\u{2029}'))
    {
        return Err(invalid(
            path,
            "it holds a backslash, a control character or a line separator",
        ));
    }
    if path.starts_with('/') {
        return Err(invalid(path, "it is absolute"));
    }
    let mut segments = Vec::new();
    for segment in path.split('/') {
        match segment {
            "." => {}
            "" => return Err(invalid(path, "it has an empty segment")),
            ".." => return Err(invalid(path, "it leaves the bundle root")),
            segment => segments.push(segment),
        }
    }
    if segments.is_empty() {
        return Err(invalid(path, "it names no file"));
    }
    Ok(segments.join("/"))
}

/// Whether `specifier` is a relative import (`./x`, `../x`, `.` or `..`).
pub(super) fn is_relative(specifier: &str) -> bool {
    specifier == "."
        || specifier == ".."
        || specifier.starts_with("./")
        || specifier.starts_with("../")
}

/// The bundle path a relative `specifier` names from `importer`, before any
/// extension is tried; `None` when it climbs out of the bundle root.
pub(super) fn join(importer: &str, specifier: &str) -> Option<String> {
    let mut segments: Vec<&str> = importer.split('/').collect();
    segments.pop();
    for segment in specifier.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            segment => segments.push(segment),
        }
    }
    Some(segments.join("/"))
}

/// Every bundle path `target` may resolve to, most specific first.
pub(super) fn candidates(target: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    if !target.is_empty() {
        candidates.push(target.to_owned());
        if let Some((stem, extension)) = target.rsplit_once('.') {
            for (emitted, sources) in EMITTED_FROM {
                if extension == *emitted {
                    candidates.extend(sources.iter().map(|source| format!("{stem}.{source}")));
                }
            }
        }
        candidates.extend(
            RESOLVED_EXTENSIONS
                .iter()
                .map(|extension| format!("{target}.{extension}")),
        );
    }
    let index = if target.is_empty() {
        "index".to_owned()
    } else {
        format!("{target}/index")
    };
    candidates.extend(
        RESOLVED_EXTENSIONS
            .iter()
            .map(|extension| format!("{index}.{extension}")),
    );
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_normalize_to_one_spelling_and_never_leave_the_root() {
        assert_eq!(
            normalize("./components/Card.tsx").unwrap(),
            "components/Card.tsx"
        );
        assert_eq!(normalize("index.tsx").unwrap(), "index.tsx");
        assert_eq!(normalize("./a/./b.ts").unwrap(), "a/b.ts");
        for refused in [
            "../x.ts",
            "a/../../x.ts",
            "/abs.ts",
            "a//b.ts",
            "",
            "./",
            "a\\b.ts",
            "a\nb.ts",
            "a\u{2028}b.ts",
            "a\u{2029}b.ts",
        ] {
            assert!(
                matches!(
                    normalize(refused),
                    Err(PageCompileError::InvalidPath { .. })
                ),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn a_relative_specifier_joins_against_its_importer() {
        assert_eq!(
            join("index.tsx", "./lib/format").as_deref(),
            Some("lib/format")
        );
        assert_eq!(
            join("components/Card.tsx", "../lib/format.ts").as_deref(),
            Some("lib/format.ts")
        );
        assert_eq!(join("components/Card.tsx", "..").as_deref(), Some(""));
        assert_eq!(join("components/Card.tsx", "../../escape"), None);
        assert_eq!(join("index.tsx", "../escape"), None);
    }

    #[test]
    fn candidates_try_the_exact_file_then_extensions_then_an_index() {
        let tried = candidates("lib/format");
        assert_eq!(tried[0], "lib/format");
        assert_eq!(tried[1], "lib/format.ts");
        assert!(tried.contains(&"lib/format/index.tsx".to_owned()));
        let emitted = candidates("lib/format.js");
        assert_eq!(
            &emitted[..3],
            ["lib/format.js", "lib/format.ts", "lib/format.tsx"]
        );
        assert_eq!(candidates("")[0], "index.ts");
    }

    #[test]
    fn only_script_extensions_are_sources() {
        assert_eq!(source_kind("a.tsx"), Some(SourceKind::Tsx));
        assert_eq!(source_kind("a.mts"), Some(SourceKind::TypeScript));
        assert_eq!(source_kind("a/b.jsx"), Some(SourceKind::JavaScript));
        assert_eq!(source_kind("style.css"), None);
        assert_eq!(source_kind("data.json"), None);
        assert_eq!(source_kind(".ts"), None);
    }
}
