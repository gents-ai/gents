//! Page modules a pack builds. A declared page module `X.js` with a source
//! entry beside it (`X.tsx`, `X.ts`, `X.jsx` or `X.mts`) is compiled from
//! that entry and the script files it reaches in the page's directory; one
//! with no such file beside it is hand-written and packed as it is. The
//! page's directory is the source boundary: the entry is a regular file in
//! it, never a link, and nothing the entry imports is read from outside it.

use gents_fs_runner::beneath::{BeneathError, Kind, RootDir};

use crate::plugin::ux::compile::PageCompileError;
use crate::plugin::ux::COMPILED_ENTRY_EXTENSIONS;

/// A page module compiled from its sources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltPage {
    /// The declared page module, relative to the pack.
    pub output: String,
    /// The source entry it is built from, relative to the pack.
    pub entry: String,
    pub module: String,
}

/// Why a declared page module is not built from its sources.
#[derive(Debug, thiserror::Error)]
pub enum PageBuildError {
    #[error(
        "the page module {output} has more than one source entry beside it: {}",
        .entries.join(", ")
    )]
    AmbiguousEntry {
        output: String,
        entries: Vec<String>,
    },
    #[error(
        "the page module {output} cannot be built from {entry}; a page's source entry is a regular file in the page's own directory"
    )]
    Entry {
        output: String,
        entry: String,
        #[source]
        source: BeneathError,
    },
    #[error("compiling the page module {output} from {entry}")]
    Compile {
        output: String,
        entry: String,
        #[source]
        source: Box<PageCompileError>,
    },
}

/// The source entry of a declared page module: the directory it lies in,
/// held, and its file name there.
struct SourceEntry {
    dir: RootDir,
    name: String,
    /// The entry relative to the pack.
    path: String,
}

fn find_entry(dir: &RootDir, output: &str) -> Result<Option<SourceEntry>, PageBuildError> {
    let Some(stem) = output.strip_suffix(".js") else {
        return Ok(None);
    };
    let (parent, file_stem) = stem.rsplit_once('/').unwrap_or(("", stem));
    let refused = |entry: String, source| PageBuildError::Entry {
        output: output.to_owned(),
        entry,
        source,
    };
    let page_dir = if parent.is_empty() {
        dir.clone()
    } else {
        match dir.subdir(parent) {
            Ok(page_dir) => page_dir,
            Err(error) if error.is_not_found() => return Ok(None),
            Err(error) => return Err(refused(stem.to_owned(), error)),
        }
    };
    let unlinked = page_dir.clone().without_links();
    let mut present = Vec::new();
    for extension in COMPILED_ENTRY_EXTENSIONS {
        let name = format!("{file_stem}.{extension}");
        let path = format!("{stem}.{extension}");
        match unlinked.kind(&name) {
            Ok(None) => {}
            Ok(Some(Kind::File)) => present.push((name, path)),
            Ok(Some(Kind::Directory | Kind::Other)) => {
                let source = BeneathError::NotAFile {
                    path: page_dir.path().join(&name),
                };
                return Err(refused(path, source));
            }
            Err(error) => return Err(refused(path, error)),
        }
    }
    if present.len() > 1 {
        return Err(PageBuildError::AmbiguousEntry {
            output: output.to_owned(),
            entries: present.into_iter().map(|(_, path)| path).collect(),
        });
    }
    Ok(present.pop().map(|(name, path)| SourceEntry {
        dir: page_dir,
        name,
        path,
    }))
}

/// The source entry the declared page module `output` is built from, when it
/// has one. A candidate that is there but cannot be the entry (a link, a
/// directory, a file the pack may not read) is an error, never an absence:
/// the module would otherwise pass for hand-written and ship a stale build.
pub fn source_entry(dir: &RootDir, output: &str) -> Result<Option<String>, PageBuildError> {
    Ok(find_entry(dir, output)?.map(|entry| entry.path))
}

/// Compiles the declared page module `output` from its source entry; `None`
/// for a hand-written module.
pub fn build_page(dir: &RootDir, output: &str) -> Result<Option<BuiltPage>, PageBuildError> {
    let Some(entry) = find_entry(dir, output)? else {
        return Ok(None);
    };
    let compiled = crate::plugin::ux::bundle_in(&entry.dir, &entry.name).map_err(|source| {
        PageBuildError::Compile {
            output: output.to_owned(),
            entry: entry.path.clone(),
            source: Box::new(source),
        }
    })?;
    Ok(Some(BuiltPage {
        output: output.to_owned(),
        entry: entry.path,
        module: compiled.module,
    }))
}

/// Whether `path` is a source file of a compiled page whose directory is one
/// of `page_dirs`: read by the build, never packed.
pub fn is_page_source(page_dirs: &[String], path: &str) -> bool {
    crate::plugin::ux::compile::is_page_source(path)
        && page_dirs.iter().any(|dir| path.starts_with(dir.as_str()))
}

/// The directory, with its trailing `/`, of each declared path a page is
/// compiled into.
pub fn compiled_page_dirs(
    dir: &RootDir,
    declared: &[String],
) -> Result<Vec<String>, PageBuildError> {
    let mut dirs = Vec::new();
    for path in declared {
        if source_entry(dir, path)?.is_some() {
            dirs.push(match path.rsplit_once('/') {
                Some((parent, _)) => format!("{parent}/"),
                None => String::new(),
            });
        }
    }
    Ok(dirs)
}
