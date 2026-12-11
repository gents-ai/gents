//! The linked module, read once more as the loader will read it. The linker
//! assembles text, so what it admits is decided on the tree that text parses
//! to: it is a module, it imports only what the loader supplies, and it
//! loads nothing while it runs.

use oxc::allocator::Allocator;
use oxc::ast::ast::{ImportExpression, Statement};
use oxc::ast_visit::{walk, Visit};
use oxc::parser::Parser;
use oxc::semantic::SemanticBuilder;
use oxc::span::SourceType;

use super::transpile::describe;
use super::PageCompileError;
use crate::plugin::ux::lint::SDK_SPECIFIERS;

#[derive(Default)]
struct DynamicImports(usize);

impl<'a> Visit<'a> for DynamicImports {
    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        self.0 += 1;
        walk::walk_import_expression(self, it);
    }
}

fn invalid(message: String) -> PageCompileError {
    PageCompileError::InvalidOutput { message }
}

/// Refuses a linked `module` that is not the flat ES module the linker means
/// to write.
pub(super) fn verify(module: &str) -> Result<(), PageCompileError> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, module, SourceType::mjs()).parse();
    if parsed.panicked || !parsed.errors.is_empty() {
        return Err(invalid(describe(module, &parsed.errors)));
    }
    let program = parsed.program;
    let analyzed = SemanticBuilder::new()
        .with_check_syntax_error(true)
        .build(&program);
    if !analyzed.errors.is_empty() {
        return Err(invalid(describe(module, &analyzed.errors)));
    }
    for statement in &program.body {
        let specifier = match statement {
            Statement::ImportDeclaration(import) => Some(import.source.value.as_str()),
            Statement::ExportNamedDeclaration(export) => {
                export.source.as_ref().map(|source| source.value.as_str())
            }
            Statement::ExportAllDeclaration(export) => Some(export.source.value.as_str()),
            _ => None,
        };
        if let Some(specifier) = specifier.filter(|specifier| !SDK_SPECIFIERS.contains(specifier)) {
            return Err(invalid(format!("it imports {specifier:?}")));
        }
    }
    let mut dynamic = DynamicImports::default();
    dynamic.visit_program(&program);
    if dynamic.0 > 0 {
        return Err(invalid("it uses a dynamic import()".to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(module: &str) -> String {
        match verify(module) {
            Err(PageCompileError::InvalidOutput { message }) => message,
            other => panic!("{module:?} must be refused: {other:?}"),
        }
    }

    #[test]
    fn a_linked_module_is_admitted_only_as_the_loader_will_parse_it() {
        verify("import { useState } from \"react\";\nexport default { id: useState };\n").unwrap();
        assert!(refusal("import x from \"lodash\";\nexport default x;\n").contains("lodash"));
        assert!(refusal("export { x } from \"./local.js\";\n").contains("./local.js"));
        assert!(refusal("export default () => import(\"react\");\n").contains("dynamic import()"));
        refusal("import { a as default } from \"react\";\n");
        refusal("const a = 1;\nconst a = 2;\nexport default a;\n");
        let smuggled = "// lib/a\u{2028}import(\"https://example.test/x\");\nexport default 1;\n";
        assert!(refusal(smuggled).contains("dynamic import()"));
    }
}
