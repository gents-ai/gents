use std::ops::Range;
use std::path::Path;

use oxc::allocator::Allocator;
use oxc::ast::ast::{
    ExportDefaultDeclaration, ExportDefaultDeclarationKind, ExportNamedDeclaration,
    ImportDeclarationSpecifier, Statement,
};
use oxc::parser::Parser;
use oxc::span::{GetSpan, SourceType, Span};

use super::JsCompileError;

pub(super) const MAX_MODULE_SPECIFIERS: usize = 1024;

struct NamedImport<'s> {
    local: &'s str,
    imported: &'s str,
    module: &'s str,
}

struct Rewrite<'s> {
    source: &'s str,
    imports: Vec<NamedImport<'s>>,
    binding: String,
    edits: Vec<(Range<usize>, String)>,
    projected_bytes: usize,
    max_bytes: usize,
}

impl<'s> Rewrite<'s> {
    fn text(&self, span: Span) -> &'s str {
        &self.source[span.start as usize..span.end as usize]
    }

    fn push_edit(
        &mut self,
        range: Range<usize>,
        replacement: String,
    ) -> Result<(), JsCompileError> {
        let removed = range.end.saturating_sub(range.start);
        let added = replacement.len();
        self.projected_bytes = self
            .projected_bytes
            .saturating_sub(removed)
            .checked_add(added)
            .ok_or(JsCompileError::BundleTooLarge { bytes: usize::MAX })?;
        if self.projected_bytes > self.max_bytes {
            return Err(JsCompileError::BundleTooLarge {
                bytes: self.projected_bytes,
            });
        }
        self.edits.push((range, replacement));
        Ok(())
    }

    fn default_export(
        &mut self,
        export: &ExportDefaultDeclaration<'_>,
    ) -> Result<(), JsCompileError> {
        let (start, end) = (export.span.start as usize, export.span.end as usize);
        let inner = export.declaration.span();
        let (inner_start, inner_end) = (inner.start as usize, inner.end as usize);
        let declared = match &export.declaration {
            ExportDefaultDeclarationKind::TSInterfaceDeclaration(_) => return Ok(()),
            ExportDefaultDeclarationKind::FunctionDeclaration(function) => {
                if function.body.is_none() {
                    return Ok(());
                }
                function.id.as_ref().map(|id| id.name.as_str())
            }
            ExportDefaultDeclarationKind::ClassDeclaration(class) => {
                class.id.as_ref().map(|id| id.name.as_str())
            }
            _ => None,
        };
        match declared {
            Some(name) => {
                self.push_edit(start..inner_start, String::new())?;
                self.push_edit(inner_end..end, format!(" export default {name};"))?;
            }
            None => {
                let binding = self.binding.clone();
                self.push_edit(start..inner_start, format!("const {binding} = ("))?;
                self.push_edit(inner_end..end, format!("); export default {binding};"))?;
            }
        }
        Ok(())
    }

    fn export_list(&mut self, export: &ExportNamedDeclaration<'_>) -> Result<(), JsCompileError> {
        let mut kept = Vec::new();
        let mut forwarded = String::new();
        let span_len = (export.span.end as usize).saturating_sub(export.span.start as usize);
        let base_without_export = self.projected_bytes.saturating_sub(span_len);
        let mut kept_bytes = 0usize;
        for specifier in &export.specifiers {
            let local = specifier.local.name();
            let import = (!specifier.export_kind.is_type())
                .then(|| self.imports.iter().find(|import| import.local == local))
                .flatten();
            match import {
                Some(import) => {
                    let piece = format!(
                        " export {{ {} as {} }} from {};",
                        import.imported,
                        self.text(specifier.exported.span()),
                        import.module
                    );
                    let next_total = base_without_export
                        .saturating_add(kept_bytes)
                        .saturating_add(forwarded.len())
                        .saturating_add(piece.len());
                    if next_total > self.max_bytes {
                        return Err(JsCompileError::BundleTooLarge { bytes: next_total });
                    }
                    forwarded.push_str(&piece);
                }
                None => {
                    let text = self.text(specifier.span);
                    kept_bytes = kept_bytes.saturating_add(text.len() + 2);
                    kept.push(text);
                }
            }
        }
        if forwarded.is_empty() {
            return Ok(());
        }
        let kept = if kept.is_empty() {
            String::new()
        } else {
            format!("export {{ {} }};", kept.join(", "))
        };
        let replacement = format!("{kept}{forwarded}");
        self.push_edit(
            export.span.start as usize..export.span.end as usize,
            replacement,
        )
    }
}

/// Rewrites the export statements of `source` that use a named import so that
/// none holds a reference to one: a default export moves into a binding of its
/// own, and an imported name in an export list becomes a re-export from the
/// module it was imported from. A source that does not parse is returned as it
/// is, for the lowering to report.
///
/// External premise: the pinned Afterburner lowering replaces a default export
/// and an export list with text copied from the source, after it has rewritten
/// each named-import reference inside that statement in place, so such a
/// statement comes out with its references stale and its end truncated or
/// overrun (`afterburner/src/esm.rs`, `rewrite_esm_to_cjs`). It rewrites the
/// references in every other statement where they stand, and a re-export
/// holds none.
pub(super) fn without_imports_in_exports(
    source: &str,
    path: &Path,
    max_bytes: usize,
) -> Result<String, JsCompileError> {
    if source.len() > max_bytes {
        return Err(JsCompileError::BundleTooLarge {
            bytes: source.len(),
        });
    }
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(path).unwrap_or(SourceType::mjs());
    let parsed = Parser::new(&allocator, source, source_type).parse();
    if !parsed.errors.is_empty() {
        return Ok(source.to_owned());
    }
    let mut module_specifiers = 0usize;
    for statement in &parsed.program.body {
        match statement {
            Statement::ImportDeclaration(import) => {
                module_specifiers = module_specifiers
                    .saturating_add(import.specifiers.as_ref().map_or(0, |s| s.len()));
            }
            Statement::ExportNamedDeclaration(export) => {
                module_specifiers = module_specifiers.saturating_add(export.specifiers.len());
            }
            _ => {}
        }
        if module_specifiers > MAX_MODULE_SPECIFIERS {
            return Err(JsCompileError::TooManyModuleSpecifiers {
                path: path.to_string_lossy().into_owned(),
                count: module_specifiers,
                limit: MAX_MODULE_SPECIFIERS,
            });
        }
    }
    let mut binding = String::from("__gents_default");
    while source.contains(&binding) {
        binding.push('_');
        if binding.len() > max_bytes {
            return Err(JsCompileError::BundleTooLarge {
                bytes: binding.len(),
            });
        }
    }
    let mut rewrite = Rewrite {
        source,
        imports: Vec::new(),
        binding,
        edits: Vec::new(),
        projected_bytes: source.len(),
        max_bytes,
    };
    for statement in &parsed.program.body {
        let Statement::ImportDeclaration(import) = statement else {
            continue;
        };
        if import.import_kind.is_type() {
            continue;
        }
        for specifier in import.specifiers.iter().flatten() {
            if let ImportDeclarationSpecifier::ImportSpecifier(named) = specifier {
                if !named.import_kind.is_type() {
                    rewrite.imports.push(NamedImport {
                        local: named.local.name.as_str(),
                        imported: rewrite.text(named.imported.span()),
                        module: rewrite.text(import.source.span),
                    });
                }
            }
        }
    }
    for statement in &parsed.program.body {
        match statement {
            Statement::ExportDefaultDeclaration(export) => rewrite.default_export(export)?,
            Statement::ExportNamedDeclaration(export)
                if export.declaration.is_none()
                    && export.source.is_none()
                    && !export.export_kind.is_type() =>
            {
                rewrite.export_list(export)?;
            }
            _ => {}
        }
    }
    let mut edits = rewrite.edits;
    edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    let mut out = source.to_owned();
    for (range, text) in edits {
        out.replace_range(range, &text);
        if out.len() > max_bytes {
            return Err(JsCompileError::BundleTooLarge { bytes: out.len() });
        }
    }
    Ok(out)
}
