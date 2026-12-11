//! What the linker needs to know about one transpiled module, read off its
//! syntax tree and scopes once and kept as owned data: its import and export
//! statements, every top-level binding with each place it is named, and the
//! scopes those places sit in.

use oxc::allocator::Allocator;
use oxc::ast::ast::{
    ArrowFunctionExpression, AssignmentTargetPropertyIdentifier, AwaitExpression,
    BindingIdentifier, BindingPattern, BindingProperty, ExportAllDeclaration,
    ExportDefaultDeclaration, ExportDefaultDeclarationKind, ExportNamedDeclaration, Expression,
    ForOfStatement, Function, IdentifierReference, ImportDeclaration, ImportDeclarationSpecifier,
    ImportExpression, ModuleExportName, ObjectProperty, Program, Statement, VariableDeclaration,
    VariableDeclarationKind,
};
use oxc::ast_visit::{walk, Visit};
use oxc::parser::Parser;
use oxc::semantic::{ReferenceId, Scoping, SemanticBuilder, SymbolId};
use oxc::span::{GetSpan, SourceType, Span};
use oxc::syntax::scope::{ScopeFlags, ScopeId};
use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};

use super::transpile::describe;
use super::PageCompileError;

/// A half-open byte range of a module's code.
pub(super) type Range = (u32, u32);

fn range(span: Span) -> Range {
    (span.start, span.end)
}

/// Whether a name stands for both a property and its value, as in `{ name }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Shorthand {
    No,
    /// In an object literal, where the key `__proto__` written out in full
    /// would set the prototype instead of a property.
    Literal,
    /// In a destructuring pattern.
    Pattern,
}

/// One place a top-level binding is named.
#[derive(Debug, Clone)]
pub(super) struct Site {
    pub range: Range,
    /// The scope the name is read in; unused where it is declared.
    pub scope: usize,
    pub shorthand: Shorthand,
    pub declares: bool,
}

/// What an import binding or a re-export takes from the module it names.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Imported {
    Default,
    Named(String),
    Namespace,
}

impl Imported {
    /// What the export name `name` takes.
    pub fn named(name: &str) -> Self {
        match name {
            "default" => Self::Default,
            name => Self::Named(name.to_owned()),
        }
    }

    fn of(name: &ModuleExportName<'_>) -> Self {
        Self::named(name.name().as_str())
    }

    /// The export name it takes; a namespace takes none.
    pub fn export_name(&self) -> &str {
        match self {
            Self::Default => "default",
            Self::Named(name) => name,
            Self::Namespace => "*",
        }
    }
}

#[derive(Debug)]
pub(super) struct ImportBinding {
    pub record: usize,
    pub imported: Imported,
    pub local: String,
    pub sites: Vec<Site>,
}

/// A top-level binding the module declares itself.
#[derive(Debug)]
pub(super) struct Local {
    pub name: String,
    pub sites: Vec<Site>,
}

#[derive(Debug, Clone)]
pub(super) enum Exported {
    Local(usize),
    Import(usize),
    From {
        record: usize,
        imported: Imported,
    },
    /// The value of an `export default` that binds no name of its own.
    DefaultValue,
}

/// The module's `export default` statement.
#[derive(Debug, Clone)]
pub(super) enum DefaultExport {
    /// A named function or class: dropping `prefix` leaves its declaration.
    Declaration { prefix: Range },
    /// An expression or an anonymous function or class: `prefix` becomes a
    /// `const` declaration, closed with a `;` at `close` when the value is a
    /// declaration that carries none.
    Value { prefix: Range, close: Option<u32> },
}

#[derive(Debug, Default)]
pub(super) struct Scopes {
    parents: Vec<Option<usize>>,
    names: Vec<RapidHashSet<String>>,
}

impl Scopes {
    /// Whether a scope between `scope` and the module's top level binds `name`.
    pub fn shadows(&self, scope: usize, name: &str) -> bool {
        let mut at = Some(scope);
        while let Some(scope) = at {
            let Some(parent) = self.parents[scope] else {
                return false;
            };
            if self.names[scope].contains(name) {
                return true;
            }
            at = Some(parent);
        }
        false
    }

    /// Every name any scope of the module binds.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.names.iter().flatten().map(String::as_str)
    }
}

#[derive(Debug)]
pub(super) struct ModuleInfo {
    /// The specifier of each `import` and `export … from`.
    pub records: Vec<String>,
    /// The records in the order the module requests them.
    pub requests: Vec<usize>,
    pub imports: Vec<ImportBinding>,
    pub locals: Vec<Local>,
    pub exports: Vec<(String, Exported)>,
    /// The records of each `export * from`.
    pub stars: Vec<usize>,
    pub default: Option<DefaultExport>,
    /// Import and export syntax the linked module does not keep.
    pub removals: Vec<Range>,
    /// Names the module reads without binding them.
    pub globals: Vec<String>,
    pub scopes: Scopes,
}

#[derive(Default)]
struct Collector {
    bindings: Vec<(Span, SymbolId)>,
    references: Vec<(Span, ReferenceId)>,
    literal_shorthand: RapidHashSet<u32>,
    pattern_shorthand: RapidHashSet<u32>,
    dynamic_import: bool,
    /// The functions around the node being visited.
    functions: usize,
    top_level_await: bool,
}

impl Collector {
    fn shorthand(&self, span: Span) -> Shorthand {
        if self.literal_shorthand.contains(&span.start) {
            Shorthand::Literal
        } else if self.pattern_shorthand.contains(&span.start) {
            Shorthand::Pattern
        } else {
            Shorthand::No
        }
    }

    fn awaits(&mut self, awaits: bool) {
        self.top_level_await |= awaits && self.functions == 0;
    }
}

fn shorthand_binding(pattern: &BindingPattern<'_>) -> Option<u32> {
    match pattern {
        BindingPattern::BindingIdentifier(identifier) => Some(identifier.span.start),
        BindingPattern::AssignmentPattern(assignment) => shorthand_binding(&assignment.left),
        _ => None,
    }
}

impl<'a> Visit<'a> for Collector {
    fn visit_binding_identifier(&mut self, it: &BindingIdentifier<'a>) {
        if let Some(symbol) = it.symbol_id.get() {
            self.bindings.push((it.span, symbol));
        }
    }

    fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
        if let Some(reference) = it.reference_id.get() {
            self.references.push((it.span, reference));
        }
    }

    fn visit_object_property(&mut self, it: &ObjectProperty<'a>) {
        if let (true, Expression::Identifier(value)) = (it.shorthand, &it.value) {
            self.literal_shorthand.insert(value.span.start);
        }
        walk::walk_object_property(self, it);
    }

    fn visit_binding_property(&mut self, it: &BindingProperty<'a>) {
        if it.shorthand {
            self.pattern_shorthand.extend(shorthand_binding(&it.value));
        }
        walk::walk_binding_property(self, it);
    }

    fn visit_assignment_target_property_identifier(
        &mut self,
        it: &AssignmentTargetPropertyIdentifier<'a>,
    ) {
        self.pattern_shorthand.insert(it.binding.span.start);
        walk::walk_assignment_target_property_identifier(self, it);
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        self.functions += 1;
        walk::walk_function(self, it, flags);
        self.functions -= 1;
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        self.functions += 1;
        walk::walk_arrow_function_expression(self, it);
        self.functions -= 1;
    }

    fn visit_await_expression(&mut self, it: &AwaitExpression<'a>) {
        self.awaits(true);
        walk::walk_await_expression(self, it);
    }

    fn visit_for_of_statement(&mut self, it: &ForOfStatement<'a>) {
        self.awaits(it.r#await);
        walk::walk_for_of_statement(self, it);
    }

    fn visit_variable_declaration(&mut self, it: &VariableDeclaration<'a>) {
        self.awaits(it.kind == VariableDeclarationKind::AwaitUsing);
        walk::walk_variable_declaration(self, it);
    }

    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        self.dynamic_import = true;
        walk::walk_import_expression(self, it);
    }
}

#[derive(Clone, Copy)]
enum Owner {
    Local(usize),
    Import(usize),
}

struct Builder<'s> {
    scoping: &'s Scoping,
    collected: Collector,
    owners: RapidHashMap<SymbolId, Owner>,
    records: Vec<String>,
    requested_at: Vec<u32>,
    imports: Vec<ImportBinding>,
    locals: Vec<Local>,
    exports: Vec<(String, Exported)>,
    stars: Vec<usize>,
    default: Option<DefaultExport>,
    removals: Vec<Range>,
    /// The first import binding the module writes to.
    written_import: Option<usize>,
}

impl Builder<'_> {
    fn record(&mut self, specifier: &str, at: Span) -> usize {
        self.records.push(specifier.to_owned());
        self.requested_at.push(at.start);
        self.records.len() - 1
    }

    fn import(&mut self, declaration: &ImportDeclaration<'_>) {
        let record = self.record(declaration.source.value.as_str(), declaration.span);
        self.removals.push(range(declaration.span));
        for specifier in declaration.specifiers.iter().flatten() {
            let (local, imported) = match specifier {
                ImportDeclarationSpecifier::ImportSpecifier(named) => {
                    (&named.local, Imported::of(&named.imported))
                }
                ImportDeclarationSpecifier::ImportDefaultSpecifier(default) => {
                    (&default.local, Imported::Default)
                }
                ImportDeclarationSpecifier::ImportNamespaceSpecifier(namespace) => {
                    (&namespace.local, Imported::Namespace)
                }
            };
            if let Some(symbol) = local.symbol_id.get() {
                self.owners
                    .insert(symbol, Owner::Import(self.imports.len()));
            }
            self.imports.push(ImportBinding {
                record,
                imported,
                local: local.name.as_str().to_owned(),
                sites: Vec::new(),
            });
        }
    }

    /// Every top-level binding that is not an import, in source order.
    fn declare_locals(&mut self) {
        let root = self.scoping.root_scope_id();
        let mut symbols: Vec<SymbolId> = self
            .scoping
            .iter_bindings_in(root)
            .filter(|symbol| !self.owners.contains_key(symbol))
            .collect();
        symbols.sort_by_key(|symbol| {
            let span = self.scoping.symbol_span(*symbol);
            (span.start, span.end)
        });
        for symbol in symbols {
            self.owners.insert(symbol, Owner::Local(self.locals.len()));
            self.locals.push(Local {
                name: self.scoping.symbol_name(symbol).to_owned(),
                sites: Vec::new(),
            });
        }
    }

    fn exported(&self, owner: Owner) -> Exported {
        match owner {
            Owner::Local(local) => Exported::Local(local),
            Owner::Import(import) => Exported::Import(import),
        }
    }

    /// The top-level bindings a declaration spanning `within` declares.
    fn export_declared(&mut self, within: Span) {
        let declared: Vec<Owner> = self
            .collected
            .bindings
            .iter()
            .filter(|(span, _)| within.start <= span.start && span.end <= within.end)
            .filter_map(|(_, symbol)| self.owners.get(symbol).copied())
            .collect();
        for owner in declared {
            if let Owner::Local(local) = owner {
                let name = self.locals[local].name.clone();
                if !self.exports.iter().any(|(exported, _)| *exported == name) {
                    self.exports.push((name, Exported::Local(local)));
                }
            }
        }
    }

    fn export_named(&mut self, declaration: &ExportNamedDeclaration<'_>) {
        if let Some(inner) = &declaration.declaration {
            self.removals
                .push((declaration.span.start, inner.span().start));
            self.export_declared(inner.span());
            return;
        }
        self.removals.push(range(declaration.span));
        let record = declaration
            .source
            .as_ref()
            .map(|source| self.record(source.value.as_str(), declaration.span));
        for specifier in &declaration.specifiers {
            let name = specifier.exported.name().as_str().to_owned();
            let exported = match (record, &specifier.local) {
                (Some(record), local) => Some(Exported::From {
                    record,
                    imported: Imported::of(local),
                }),
                (None, ModuleExportName::IdentifierReference(local)) => local
                    .reference_id
                    .get()
                    .and_then(|reference| self.scoping.get_reference(reference).symbol_id())
                    .and_then(|symbol| self.owners.get(&symbol).copied())
                    .map(|owner| self.exported(owner)),
                (None, _) => None,
            };
            self.exports
                .extend(exported.map(|exported| (name, exported)));
        }
    }

    fn export_all(&mut self, declaration: &ExportAllDeclaration<'_>) {
        let record = self.record(declaration.source.value.as_str(), declaration.span);
        self.removals.push(range(declaration.span));
        match &declaration.exported {
            Some(name) => self.exports.push((
                name.name().as_str().to_owned(),
                Exported::From {
                    record,
                    imported: Imported::Namespace,
                },
            )),
            None => self.stars.push(record),
        }
    }

    fn export_default(&mut self, declaration: &ExportDefaultDeclaration<'_>) {
        let (inner, named, closes) = match &declaration.declaration {
            ExportDefaultDeclarationKind::FunctionDeclaration(function) => {
                (function.span, function.id.as_ref(), true)
            }
            ExportDefaultDeclarationKind::ClassDeclaration(class) => {
                (class.span, class.id.as_ref(), true)
            }
            other => (other.span(), None, false),
        };
        let prefix = (declaration.span.start, inner.start);
        let local = named
            .and_then(|identifier| identifier.symbol_id.get())
            .and_then(|symbol| self.owners.get(&symbol).copied());
        match local {
            Some(owner) => {
                self.default = Some(DefaultExport::Declaration { prefix });
                self.exports
                    .push(("default".to_owned(), self.exported(owner)));
            }
            None => {
                self.default = Some(DefaultExport::Value {
                    prefix,
                    close: closes.then_some(inner.end),
                });
                self.exports
                    .push(("default".to_owned(), Exported::DefaultValue));
            }
        }
    }

    fn statements(&mut self, program: &Program<'_>) {
        for statement in &program.body {
            if let Statement::ImportDeclaration(declaration) = statement {
                self.import(declaration);
            }
        }
        self.declare_locals();
        for statement in &program.body {
            match statement {
                Statement::ExportNamedDeclaration(declaration) => self.export_named(declaration),
                Statement::ExportAllDeclaration(declaration) => self.export_all(declaration),
                Statement::ExportDefaultDeclaration(declaration) => {
                    self.export_default(declaration);
                }
                _ => {}
            }
        }
    }

    fn sites(&mut self, scopes: &RapidHashMap<ScopeId, usize>) {
        let collected = std::mem::take(&mut self.collected);
        let mut placed: Vec<(Owner, Site)> = Vec::new();
        for (span, symbol) in &collected.bindings {
            if let Some(owner) = self.owners.get(symbol) {
                placed.push((
                    *owner,
                    Site {
                        range: range(*span),
                        scope: 0,
                        shorthand: collected.shorthand(*span),
                        declares: true,
                    },
                ));
            }
        }
        for (span, reference) in &collected.references {
            let reference = self.scoping.get_reference(*reference);
            let owner = reference
                .symbol_id()
                .and_then(|symbol| self.owners.get(&symbol));
            if let Some(owner) = owner {
                if let (Owner::Import(import), true, None) =
                    (owner, reference.is_write(), self.written_import)
                {
                    self.written_import = Some(*import);
                }
                placed.push((
                    *owner,
                    Site {
                        range: range(*span),
                        scope: scopes.get(&reference.scope_id()).copied().unwrap_or(0),
                        shorthand: collected.shorthand(*span),
                        declares: false,
                    },
                ));
            }
        }
        for (owner, site) in placed {
            match owner {
                Owner::Local(local) => self.locals[local].sites.push(site),
                Owner::Import(import) => self.imports[import].sites.push(site),
            }
        }
    }
}

/// The scope tree as indices, the root first, and the index of each scope.
fn scopes(scoping: &Scoping) -> (Scopes, RapidHashMap<ScopeId, usize>) {
    let mut index = RapidHashMap::new();
    for (position, scope) in scoping.scope_descendants_from_root().enumerate() {
        index.insert(scope, position);
    }
    let mut owned = Scopes {
        parents: vec![None; index.len()],
        names: vec![RapidHashSet::new(); index.len()],
    };
    for (scope, position) in &index {
        owned.parents[*position] = scoping
            .scope_parent_id(*scope)
            .and_then(|parent| index.get(&parent).copied());
        owned.names[*position] = scoping
            .get_bindings(*scope)
            .keys()
            .map(|name| name.as_str().to_owned())
            .collect();
    }
    (owned, index)
}

/// Reads the linker's view of `code`, the transpiled module at `path`.
pub(super) fn analyze(path: &str, code: &str) -> Result<ModuleInfo, PageCompileError> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, code, SourceType::mjs()).parse();
    if parsed.panicked || !parsed.errors.is_empty() {
        return Err(PageCompileError::Syntax {
            path: path.to_owned(),
            message: describe(code, &parsed.errors),
        });
    }
    let program = parsed.program;
    let semantic = SemanticBuilder::new().build(&program).semantic;
    let scoping = semantic.scoping();

    let mut collected = Collector::default();
    collected.visit_program(&program);
    if collected.dynamic_import {
        return Err(PageCompileError::DynamicImport {
            path: path.to_owned(),
        });
    }
    if collected.top_level_await {
        return Err(PageCompileError::TopLevelAwait {
            path: path.to_owned(),
        });
    }
    let (owned_scopes, scope_index) = scopes(scoping);
    let mut builder = Builder {
        scoping,
        collected,
        owners: RapidHashMap::new(),
        records: Vec::new(),
        requested_at: Vec::new(),
        imports: Vec::new(),
        locals: Vec::new(),
        exports: Vec::new(),
        stars: Vec::new(),
        default: None,
        removals: Vec::new(),
        written_import: None,
    };
    builder.statements(&program);
    builder.sites(&scope_index);
    if let Some(import) = builder.written_import {
        return Err(PageCompileError::ImportAssignment {
            path: path.to_owned(),
            name: builder.imports[import].local.clone(),
        });
    }
    let mut globals: Vec<String> = scoping
        .root_unresolved_references()
        .keys()
        .map(|name| name.as_str().to_owned())
        .collect();
    globals.sort();
    let Builder {
        records,
        requested_at,
        imports,
        locals,
        exports,
        stars,
        default,
        removals,
        ..
    } = builder;
    let mut requests: Vec<usize> = (0..records.len()).collect();
    requests.sort_by_key(|record| requested_at[*record]);
    Ok(ModuleInfo {
        records,
        requests,
        imports,
        locals,
        exports,
        stars,
        default,
        removals,
        globals,
        scopes: owned_scopes,
    })
}
