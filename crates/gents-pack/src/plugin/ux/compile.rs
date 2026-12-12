//! The in-process compiler for a page written in TypeScript, JSX or several
//! files: the sources become the one ES module a `Page` document holds, with
//! no toolchain outside this process.
//!
//! Each file is transpiled on its own (types stripped, JSX lowered to
//! `react/jsx-runtime` calls), then the files the entry reaches through
//! relative imports are linked into one flat module whose only imports are
//! the specifiers the desktop loader supplies (`lint::SDK_SPECIFIERS`). The
//! result is held to what a hand-written page is: the `Page` size limit and
//! the static lint. Nothing from a file's path reaches the module's text, and
//! the module is parsed again as it will be loaded before it is returned.
//!
//! Only the files the entry reaches are read, under one byte budget and one
//! bound on how deep an import chain goes.

use std::collections::BTreeMap;

use gents_documents::MAX_PAGE_SOURCE_BYTES;

use super::lint::{self, Finding};

mod analyze;
mod graph;
mod link;
mod paths;
mod transpile;
mod verify;

/// The most source text one page is compiled from, over every file its entry
/// reaches.
pub const MAX_SOURCE_BYTES: usize = super::MAX_MODULE_BYTES;

/// The longest chain of imports from a page's entry to a file it reaches.
pub const MAX_IMPORT_DEPTH: usize = 64;

/// The most export-name and resolution entries accumulated while linking a
/// page's module graph, preventing quadratic `export *` barrel fan-out.
pub const MAX_EXPORT_ENTRIES: usize = 65_536;

/// Why a page's sources do not compile into a page module.
#[derive(Debug, thiserror::Error)]
pub enum PageCompileError {
    #[error("page source path {path:?} is refused: {reason}")]
    InvalidPath { path: String, reason: &'static str },
    #[error("page sources name {path:?} twice")]
    DuplicatePath { path: String },
    #[error("the page entry {entry:?} is not among its sources")]
    MissingEntry { entry: String },
    #[error(
        "{path:?} is not a page source; a page is built from .ts, .tsx, .js, .jsx, .mjs and .mts files"
    )]
    UnsupportedSource { path: String },
    #[error("{path}: syntax error\n{message}")]
    Syntax { path: String, message: String },
    #[error("{path}: cannot be transpiled\n{message}")]
    Transform { path: String, message: String },
    #[error("{path}: a page may not use a dynamic import(); import statically")]
    DynamicImport { path: String },
    #[error(
        "{path}: a page's files may not use `await` outside a function; they are linked into one module, which cannot keep the order a loader evaluates them in"
    )]
    TopLevelAwait { path: String },
    #[error("{path}: assigns to {name:?}, which is an import; an imported binding is read-only")]
    ImportAssignment { path: String, name: String },
    #[error("{path}: `import x = require(…)` is refused; a page imports with `import … from`")]
    RequireImport { path: String },
    #[error("{path}: a page may not render a <script> element")]
    ScriptElement { path: String },
    #[error("{path}: cannot be read")]
    Unreadable {
        path: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("the page's sources are over the {} MiB a page is compiled from", .limit / 1024 / 1024)]
    SourcesTooLarge { limit: usize },
    #[error(
        "{path}: is reached through more than {limit} imports, one inside the other; flatten the page's imports"
    )]
    ImportDepth { path: String, limit: usize },
    #[error(
        "{importer}: import of {specifier:?} is refused; a page imports its own files by relative path and only {allowed} from outside"
    )]
    DisallowedImport {
        importer: String,
        specifier: String,
        allowed: String,
    },
    #[error("{importer}: import of {specifier:?} leaves the page's source directory")]
    PathTraversal { importer: String, specifier: String },
    #[error("{importer}: import of {specifier:?} names no source file; tried {tried}")]
    UnresolvedImport {
        importer: String,
        specifier: String,
        tried: String,
    },
    #[error("the page's files import each other in a cycle: {cycle}")]
    ImportCycle { cycle: String },
    #[error("{importer}: {specifier:?} has no export named {name:?}")]
    MissingExport {
        importer: String,
        specifier: String,
        name: String,
    },
    #[error(
        "{importer}: {specifier:?} exports {name:?} from more than one `export *`; re-export it by name from the file that declares it"
    )]
    AmbiguousExport {
        importer: String,
        specifier: String,
        name: String,
    },
    #[error(
        "{path}: `export * from {specifier:?}` cannot be linked; re-export the names it needs"
    )]
    ExternalStarExport { path: String, specifier: String },
    #[error(
        "the page's export graph exceeds {limit} export-resolution entries; flatten or narrow `export *` barrels"
    )]
    ExportLimit { limit: usize },
    #[error(
        "the page entry {entry:?} has no default export; a page default-exports its plugin object"
    )]
    MissingDefaultExport { entry: String },
    #[error("the compiled page module is {bytes} bytes; the limit is {} KiB", .limit / 1024)]
    TooLarge { bytes: usize, limit: usize },
    #[error("the compiled page module is refused by the static lint:\n{}", lint::describe(.findings))]
    Lint { findings: Vec<Finding> },
    #[error("the compiled page module is not one the loader admits\n{message}")]
    InvalidOutput { message: String },
}

/// Where a page's source files are read from, by normalized bundle path.
pub trait PageSources {
    /// The text of the file at `path`, or `None` when the bundle holds no
    /// such file. A file of more than `limit` bytes is refused unread, as
    /// [`PageCompileError::SourcesTooLarge`].
    fn read(&self, path: &str, limit: usize) -> Result<Option<String>, PageCompileError>;
}

impl PageSources for BTreeMap<String, String> {
    fn read(&self, path: &str, _limit: usize) -> Result<Option<String>, PageCompileError> {
        Ok(self.get(path).cloned())
    }
}

/// Whether the file at `path` is one a page is compiled from, by its extension.
pub fn is_page_source(path: &str) -> bool {
    paths::source_kind(path).is_some()
}

/// Pre-bundle check for `.js`/`.mjs` page entries: distinguishes standalone
/// modules from entries with relative imports that require bundling.
pub struct JsEntrySummary {
    pub has_relative_imports: bool,
    pub has_default_export: bool,
}

#[derive(Default)]
struct DynamicImports(bool);

impl<'a> oxc::ast_visit::Visit<'a> for DynamicImports {
    fn visit_import_expression(&mut self, it: &oxc::ast::ast::ImportExpression<'a>) {
        self.0 = true;
        oxc::ast_visit::walk::walk_import_expression(self, it);
    }
}

/// Parses `source` as an ES module without JSX, checks semantic bindings, and
/// reports whether it imports relative specifiers (or uses dynamic `import()`)
/// and whether it declares or re-exports a resolved `default` binding.
pub fn inspect_js_entry(path: &str, source: &str) -> Result<JsEntrySummary, PageCompileError> {
    let allocator = oxc::allocator::Allocator::default();
    let parsed = oxc::parser::Parser::new(&allocator, source, oxc::span::SourceType::mjs()).parse();
    if parsed.panicked || !parsed.errors.is_empty() {
        return Err(PageCompileError::Syntax {
            path: path.to_owned(),
            message: transpile::describe(source, &parsed.errors),
        });
    }
    let analyzed = oxc::semantic::SemanticBuilder::new()
        .with_check_syntax_error(true)
        .build(&parsed.program);
    if !analyzed.errors.is_empty() {
        return Err(PageCompileError::Syntax {
            path: path.to_owned(),
            message: transpile::describe(source, &analyzed.errors),
        });
    }
    let scoping = analyzed.semantic.scoping();
    let mut dynamic = DynamicImports::default();
    oxc::ast_visit::Visit::visit_program(&mut dynamic, &parsed.program);
    let has_relative_imports = dynamic.0
        || transpile::written_specifiers(&parsed.program)
            .iter()
            .any(|specifier| paths::is_relative(specifier));
    let has_default_export = parsed.program.body.iter().any(|statement| match statement {
        oxc::ast::ast::Statement::ExportDefaultDeclaration(_) => true,
        oxc::ast::ast::Statement::ExportNamedDeclaration(export)
            if export.export_kind == oxc::ast::ast::ImportOrExportKind::Value =>
        {
            export.specifiers.iter().any(|specifier| {
                specifier.exported.name().as_str() == "default"
                    && (export.source.is_some()
                        || matches!(
                            &specifier.local,
                            oxc::ast::ast::ModuleExportName::IdentifierReference(local)
                                if local
                                    .reference_id
                                    .get()
                                    .and_then(|id| scoping.get_reference(id).symbol_id())
                                    .is_some()
                        ))
            })
        }
        _ => false,
    });
    Ok(JsEntrySummary {
        has_relative_imports,
        has_default_export,
    })
}

/// A page compiled into the module a `Page` document holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledPage {
    /// The flat ES module, whose default export is the page's plugin object.
    pub module: String,
    /// The source files it was linked from, in evaluation order; the entry is
    /// last.
    pub sources: Vec<String>,
}

fn normalized(
    files: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, PageCompileError> {
    let mut normalized = BTreeMap::new();
    for (path, source) in files {
        let path = paths::normalize(path)?;
        if normalized.insert(path.clone(), source.clone()).is_some() {
            return Err(PageCompileError::DuplicatePath { path });
        }
    }
    Ok(normalized)
}

/// Transpiles and links the page whose entry is `entry` among `files`, a map
/// from each source file's path relative to the page's source directory
/// (`index.tsx`, `./components/Card.tsx`) to its text. The module is within
/// the `Page` size limit; [`compile_page_esm`] also lints it.
pub fn bundle_page_esm(
    files: &BTreeMap<String, String>,
    entry: &str,
) -> Result<CompiledPage, PageCompileError> {
    bundle_page_from(&normalized(files)?, entry)
}

/// [`bundle_page_esm`] over sources read as the entry reaches them.
pub fn bundle_page_from(
    sources: &dyn PageSources,
    entry: &str,
) -> Result<CompiledPage, PageCompileError> {
    let entry = paths::normalize(entry)?;
    let modules = graph::load(sources, &entry)?;
    let module = link::link(&modules)?;
    if module.len() > MAX_PAGE_SOURCE_BYTES {
        return Err(PageCompileError::TooLarge {
            bytes: module.len(),
            limit: MAX_PAGE_SOURCE_BYTES,
        });
    }
    verify::verify(&module)?;
    Ok(CompiledPage {
        module,
        sources: modules.into_iter().map(|module| module.path).collect(),
    })
}

/// [`bundle_page_esm`], then the static lint a hand-written page module
/// passes, read with the page's stylesheet `css` when it has one.
pub fn compile_page_esm(
    files: &BTreeMap<String, String>,
    entry: &str,
    css: Option<&str>,
) -> Result<CompiledPage, PageCompileError> {
    let compiled = bundle_page_esm(files, entry)?;
    let findings = lint::lint_plugin(&compiled.module, css);
    if findings.is_empty() {
        Ok(compiled)
    } else {
        Err(PageCompileError::Lint { findings })
    }
}

#[cfg(test)]
mod tests;
