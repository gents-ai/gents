//! The imports a plugin module makes, read from the module as the webview
//! parses it: every `import` declaration, every `export … from`, and every
//! `import(…)`, wherever it sits. A specifier the parser did not place there
//! (one in a string, a comment or a template) is never one.

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    ExportAllDeclaration, ExportNamedDeclaration, Expression, ImportDeclaration, ImportExpression,
    StringLiteral,
};
use oxc_ast_visit::{walk, Visit};
use oxc_parser::Parser;
use oxc_span::SourceType;

use super::SDK_SPECIFIERS;

/// An import the lint refuses.
pub(super) enum Foreign {
    /// A specifier that is not an SDK one, or a dynamic import whose argument
    /// is anything but an SDK string literal; at its byte offset.
    Specifier { offset: usize },
    /// The module does not parse as an ES module, so what it imports cannot
    /// be known.
    Unparsed { offset: usize, message: String },
}

struct Imports {
    foreign: Vec<Foreign>,
}

impl Imports {
    fn specifier(&mut self, literal: &StringLiteral<'_>) {
        if !SDK_SPECIFIERS.contains(&literal.value.as_str()) {
            self.foreign.push(Foreign::Specifier {
                offset: literal.span.start as usize,
            });
        }
    }
}

impl<'a> Visit<'a> for Imports {
    fn visit_import_declaration(&mut self, it: &ImportDeclaration<'a>) {
        self.specifier(&it.source);
    }

    fn visit_export_named_declaration(&mut self, it: &ExportNamedDeclaration<'a>) {
        if let Some(source) = &it.source {
            self.specifier(source);
        }
        walk::walk_export_named_declaration(self, it);
    }

    fn visit_export_all_declaration(&mut self, it: &ExportAllDeclaration<'a>) {
        self.specifier(&it.source);
    }

    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        match &it.source {
            Expression::StringLiteral(literal) => self.specifier(literal),
            _ => self.foreign.push(Foreign::Specifier {
                offset: it.span.start as usize,
            }),
        }
        walk::walk_import_expression(self, it);
    }
}

/// Every import of `source` that is not an SDK specifier, in source order.
pub(super) fn foreign_imports(source: &str) -> Vec<Foreign> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::mjs()).parse();
    if let Some(error) = parsed.errors.first() {
        let mut offset = error
            .labels
            .as_ref()
            .and_then(|labels| labels.first())
            .map_or(0, |label| label.offset())
            .min(source.len());
        while !source.is_char_boundary(offset) {
            offset -= 1;
        }
        return vec![Foreign::Unparsed {
            offset,
            message: error.message.to_string(),
        }];
    }
    let mut imports = Imports {
        foreign: Vec::new(),
    };
    imports.visit_program(&parsed.program);
    imports.foreign
}
