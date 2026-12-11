//! The modules a page's entry reaches, each transpiled and analyzed once and
//! ordered as an ES module loader evaluates them: a module's requests first,
//! in source order, then the module, so the entry is last.

use rapidhash::{HashMapExt, RapidHashMap};

use super::analyze::{analyze, ModuleInfo};
use super::paths;
use super::transpile::transpile;
use super::{PageCompileError, PageSources, MAX_IMPORT_DEPTH, MAX_SOURCE_BYTES};
use crate::plugin::ux::lint::SDK_SPECIFIERS;

/// What an `import` or `export … from` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    /// Another module of the bundle, by its place in the evaluation order.
    Module(usize),
    /// A specifier the desktop loader supplies.
    External(&'static str),
}

/// What a specifier asks for, before any file is looked up.
enum Request {
    External(&'static str),
    /// A path below the bundle root, with no extension tried yet.
    Relative(String),
}

/// A page imports its own files by relative path, inside its source
/// directory, and from outside only what the loader supplies.
fn request(importer: &str, specifier: &str) -> Result<Request, PageCompileError> {
    if !paths::is_relative(specifier) {
        return SDK_SPECIFIERS
            .iter()
            .find(|allowed| **allowed == specifier)
            .map(|allowed| Request::External(allowed))
            .ok_or_else(|| PageCompileError::DisallowedImport {
                importer: importer.to_owned(),
                specifier: specifier.to_owned(),
                allowed: SDK_SPECIFIERS.join(", "),
            });
    }
    paths::join(importer, specifier)
        .map(Request::Relative)
        .ok_or_else(|| PageCompileError::PathTraversal {
            importer: importer.to_owned(),
            specifier: specifier.to_owned(),
        })
}

#[derive(Debug)]
pub(super) struct Module {
    pub path: String,
    pub code: String,
    pub info: ModuleInfo,
    /// What each of `info.records` resolved to.
    pub sources: Vec<Source>,
}

struct Loader<'s> {
    sources: &'s dyn PageSources,
    /// The source bytes the page may still read.
    budget: usize,
    loaded: RapidHashMap<String, usize>,
    /// The chain of importers from the entry to the module being loaded.
    loading: Vec<String>,
    modules: Vec<Module>,
}

impl Loader<'_> {
    fn read(&mut self, path: &str) -> Result<Option<String>, PageCompileError> {
        let Some(text) = self.sources.read(path, self.budget)? else {
            return Ok(None);
        };
        self.budget =
            self.budget
                .checked_sub(text.len())
                .ok_or(PageCompileError::SourcesTooLarge {
                    limit: MAX_SOURCE_BYTES,
                })?;
        Ok(Some(text))
    }

    /// Loads the module at `path`, whose text is `source` and which nothing
    /// has loaded yet, after the modules it requests.
    fn load(&mut self, path: &str, source: &str) -> Result<usize, PageCompileError> {
        if self.loading.len() >= MAX_IMPORT_DEPTH {
            return Err(PageCompileError::ImportDepth {
                path: path.to_owned(),
                limit: MAX_IMPORT_DEPTH,
            });
        }
        let kind = paths::source_kind(path).ok_or_else(|| PageCompileError::UnsupportedSource {
            path: path.to_owned(),
        })?;
        let transpiled = transpile(path, kind, source)?;
        for specifier in &transpiled.written {
            request(path, specifier)?;
        }
        let code = transpiled.code;
        let info = analyze(path, &code)?;
        self.loading.push(path.to_owned());
        let mut resolved = Vec::with_capacity(info.records.len());
        for record in &info.requests {
            resolved.push((*record, self.resolve(path, &info.records[*record])?));
        }
        self.loading.pop();
        resolved.sort_by_key(|(record, _)| *record);
        let sources: Vec<Source> = resolved.into_iter().map(|(_, source)| source).collect();
        if let Some(star) = info
            .stars
            .iter()
            .find(|star| matches!(sources[**star], Source::External(_)))
        {
            return Err(PageCompileError::ExternalStarExport {
                path: path.to_owned(),
                specifier: info.records[*star].clone(),
            });
        }
        self.modules.push(Module {
            path: path.to_owned(),
            code,
            info,
            sources,
        });
        let module = self.modules.len() - 1;
        self.loaded.insert(path.to_owned(), module);
        Ok(module)
    }

    fn resolve(&mut self, importer: &str, specifier: &str) -> Result<Source, PageCompileError> {
        let target = match request(importer, specifier)? {
            Request::External(specifier) => return Ok(Source::External(specifier)),
            Request::Relative(target) => target,
        };
        let tried = paths::candidates(&target);
        for candidate in &tried {
            if let Some(module) = self.loaded.get(candidate) {
                return Ok(Source::Module(*module));
            }
            if let Some(at) = self.loading.iter().position(|loading| loading == candidate) {
                let mut cycle = self.loading[at..].to_vec();
                cycle.push(candidate.clone());
                return Err(PageCompileError::ImportCycle {
                    cycle: cycle.join(" -> "),
                });
            }
            if let Some(source) = self.read(candidate)? {
                return self.load(candidate, &source).map(Source::Module);
            }
        }
        Err(PageCompileError::UnresolvedImport {
            importer: importer.to_owned(),
            specifier: specifier.to_owned(),
            tried: tried.join(", "),
        })
    }
}

/// Every module `entry` reaches in `sources`, in evaluation order.
pub(super) fn load(
    sources: &dyn PageSources,
    entry: &str,
) -> Result<Vec<Module>, PageCompileError> {
    let mut loader = Loader {
        sources,
        budget: MAX_SOURCE_BYTES,
        loaded: RapidHashMap::new(),
        loading: Vec::new(),
        modules: Vec::new(),
    };
    let source = loader
        .read(entry)?
        .ok_or_else(|| PageCompileError::MissingEntry {
            entry: entry.to_owned(),
        })?;
    loader.load(entry, &source)?;
    Ok(loader.modules)
}
