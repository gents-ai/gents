//! One source file to plain JavaScript: TypeScript types stripped and JSX
//! lowered to `react/jsx-runtime` calls, with the file's `import` and `export`
//! statements left for the linker. An import TypeScript erases because only
//! types use it is gone from the code, so the specifiers the file was written
//! with are reported beside it.

use std::path::Path;

use oxc::allocator::Allocator;
use oxc::ast::ast::{
    ImportOrExportKind, JSXElementName, JSXOpeningElement, Program, Statement,
    TSImportEqualsDeclaration, TSModuleReference,
};
use oxc::ast_visit::{walk, Visit};
use oxc::codegen::Codegen;
use oxc::diagnostics::OxcDiagnostic;
use oxc::parser::Parser;
use oxc::semantic::SemanticBuilder;
use oxc::span::SourceType;
use oxc::transformer::{JsxOptions, JsxRuntime, TransformOptions, Transformer};

use super::paths::SourceKind;
use super::PageCompileError;

fn source_type(kind: SourceKind) -> SourceType {
    match kind {
        SourceKind::TypeScript => SourceType::ts().with_module(true),
        SourceKind::Tsx => SourceType::tsx().with_module(true),
        SourceKind::JavaScript => SourceType::jsx(),
    }
}

/// The 1-based line and column of byte `offset` in `source`.
pub(super) fn line_column(source: &str, offset: usize) -> (usize, usize) {
    let before = &source[..offset.min(source.len())];
    let line = before.matches('\n').count() + 1;
    let column = before
        .rsplit('\n')
        .next()
        .map_or(0, |tail| tail.chars().count())
        + 1;
    (line, column)
}

/// Every diagnostic on its own line, each with where its first label points.
pub(super) fn describe(source: &str, diagnostics: &[OxcDiagnostic]) -> String {
    diagnostics
        .iter()
        .map(|diagnostic| {
            let at = diagnostic
                .labels
                .as_ref()
                .and_then(|labels| labels.first())
                .map(|label| line_column(source, label.offset()));
            match at {
                Some((line, column)) => format!("{line}:{column}: {}", diagnostic.message),
                None => diagnostic.message.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A source file as an ES module of plain JavaScript.
pub(super) struct Transpiled {
    pub code: String,
    /// Every specifier the file's source imports or re-exports a value from,
    /// whether or not the import survives into `code`.
    pub written: Vec<String>,
}

pub(super) fn written_specifiers(program: &Program<'_>) -> Vec<String> {
    let value = |kind: ImportOrExportKind| kind == ImportOrExportKind::Value;
    program
        .body
        .iter()
        .filter_map(|statement| match statement {
            Statement::ImportDeclaration(import) if value(import.import_kind) => {
                Some(import.source.value.as_str())
            }
            Statement::ExportNamedDeclaration(export) if value(export.export_kind) => {
                export.source.as_ref().map(|source| source.value.as_str())
            }
            Statement::ExportAllDeclaration(export) if value(export.export_kind) => {
                Some(export.source.value.as_str())
            }
            _ => None,
        })
        .map(str::to_owned)
        .collect()
}

/// What a file is written with that transpiling would hide from the checks
/// made on its JavaScript: a `<script>` element becomes a runtime call, and
/// `import x = require(…)` a `require` no loader resolves.
#[derive(Default)]
struct Authored {
    script_element: bool,
    require_import: bool,
}

impl<'a> Visit<'a> for Authored {
    fn visit_jsx_opening_element(&mut self, it: &JSXOpeningElement<'a>) {
        if let JSXElementName::Identifier(name) = &it.name {
            self.script_element |= name.name.as_str() == "script";
        }
        walk::walk_jsx_opening_element(self, it);
    }

    fn visit_ts_import_equals_declaration(&mut self, it: &TSImportEqualsDeclaration<'a>) {
        self.require_import |= it.import_kind == ImportOrExportKind::Value
            && matches!(
                it.module_reference,
                TSModuleReference::ExternalModuleReference(_)
            );
    }
}

fn check_authored(path: &str, program: &Program<'_>) -> Result<(), PageCompileError> {
    let mut authored = Authored::default();
    authored.visit_program(program);
    if authored.script_element {
        return Err(PageCompileError::ScriptElement {
            path: path.to_owned(),
        });
    }
    if authored.require_import {
        return Err(PageCompileError::RequireImport {
            path: path.to_owned(),
        });
    }
    Ok(())
}

/// Transpiles `source`, the file at bundle path `path`.
pub(super) fn transpile(
    path: &str,
    kind: SourceKind,
    source: &str,
) -> Result<Transpiled, PageCompileError> {
    let syntax = |message: String| PageCompileError::Syntax {
        path: path.to_owned(),
        message,
    };
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type(kind)).parse();
    if parsed.panicked || !parsed.errors.is_empty() {
        return Err(syntax(describe(source, &parsed.errors)));
    }
    let mut program = parsed.program;
    check_authored(path, &program)?;
    let written = written_specifiers(&program);
    let analyzed = SemanticBuilder::new()
        .with_check_syntax_error(true)
        .build(&program);
    if !analyzed.errors.is_empty() {
        return Err(syntax(describe(source, &analyzed.errors)));
    }
    let scoping = analyzed.semantic.into_scoping();
    let options = TransformOptions {
        jsx: JsxOptions {
            runtime: JsxRuntime::Automatic,
            ..JsxOptions::enable()
        },
        ..TransformOptions::default()
    };
    let transformed = Transformer::new(&allocator, Path::new(path), &options)
        .build_with_scoping(scoping, &mut program);
    if !transformed.errors.is_empty() {
        return Err(PageCompileError::Transform {
            path: path.to_owned(),
            message: describe(source, &transformed.errors),
        });
    }
    Ok(Transpiled {
        code: Codegen::new().build(&program).code,
        written,
    })
}
