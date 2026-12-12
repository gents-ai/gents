//! Links the modules of a page into one flat ES module. Every top-level
//! binding of every module becomes a top-level binding of the output, renamed
//! where two modules chose the same name; an import binding is replaced, at
//! each place it is read, by the binding it names, so a reader sees an
//! exporter's later writes as it would through a real import. Modules keep
//! their evaluation order, and only imports of the loader's specifiers remain.
//!
//! An export resolves as an ES module loader resolves it: a module's own
//! export first, then its `export *`s, where one name reaching two different
//! bindings is ambiguous and is no export at all.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use oxc::syntax::identifier::is_identifier_name;
use oxc::syntax::keyword::is_reserved_keyword;
use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};

use super::analyze::{DefaultExport, Exported, Imported, Range, Shorthand, Site};
use super::graph::{Module, Source};
use super::{PageCompileError, MAX_EXPORT_ENTRIES, MAX_PAGE_SOURCE_BYTES};

/// The globals the linker's own code reads; no binding of the output takes
/// one of their names.
const GENERATED_GLOBALS: &[&str] = &["Object"];

/// The name asked for a binding nothing in the sources names legally.
const UNNAMED: &str = "_binding";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotKind {
    External,
    Internal,
}

/// One top-level binding of the output.
struct Slot {
    kind: SlotKind,
    /// The name asked for it.
    desired: String,
    /// The linker chose `desired`; the first import binding that reads the
    /// slot names it instead.
    unnamed: bool,
    /// The name it has in the output.
    name: String,
    sites: Vec<(usize, Site)>,
}

struct External {
    specifier: &'static str,
    imported: Imported,
    slot: usize,
}

/// What a name resolves to among a module's exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Resolution {
    Slot(usize),
    Missing,
    /// Two `export *`s supply the name from different bindings.
    Ambiguous,
}

enum Replacement {
    Empty,
    DefaultConst(usize),
    Semicolon,
    Rename { slot: usize, shorthand: Shorthand },
}

/// A replacement of `range` in a module's code.
struct Edit {
    range: Range,
    replacement: Replacement,
}

/// Output buffer bounded to `limit` emitted bytes; appending past `limit`
/// fails fast with [`PageCompileError::TooLarge`].
struct Output {
    buf: String,
    limit: usize,
}

impl Output {
    fn new(limit: usize) -> Self {
        Self {
            buf: String::new(),
            limit,
        }
    }

    fn len(&self) -> usize {
        self.buf.len()
    }

    fn push_str(&mut self, s: &str) -> Result<(), PageCompileError> {
        let next = self.buf.len().saturating_add(s.len());
        if next > self.limit {
            return Err(PageCompileError::TooLarge {
                bytes: next,
                limit: self.limit,
            });
        }
        self.buf.push_str(s);
        Ok(())
    }

    fn push(&mut self, ch: char) -> Result<(), PageCompileError> {
        let next = self.buf.len().saturating_add(ch.len_utf8());
        if next > self.limit {
            return Err(PageCompileError::TooLarge {
                bytes: next,
                limit: self.limit,
            });
        }
        self.buf.push(ch);
        Ok(())
    }

    fn push_json_string(&mut self, s: &str) -> Result<(), PageCompileError> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        self.push('"')?;
        for ch in s.chars() {
            match ch {
                '"' => self.push_str("\\\"")?,
                '\\' => self.push_str("\\\\")?,
                '\x08' => self.push_str("\\b")?,
                '\x0c' => self.push_str("\\f")?,
                '\n' => self.push_str("\\n")?,
                '\r' => self.push_str("\\r")?,
                '\t' => self.push_str("\\t")?,
                ch if (ch as u32) < 0x20 => {
                    let byte = ch as u8;
                    let esc = [
                        b'\\',
                        b'u',
                        b'0',
                        b'0',
                        HEX[(byte >> 4) as usize],
                        HEX[(byte & 0xf) as usize],
                    ];
                    let esc = std::str::from_utf8(&esc).expect("hex escape is ASCII");
                    self.push_str(esc)?;
                }
                ch => self.push(ch)?,
            }
        }
        self.push('"')
    }

    fn trim_end_from(&mut self, start: usize) {
        let trimmed = self.buf[start..].trim_end().len();
        self.buf.truncate(start + trimmed);
    }
}

struct Linker<'m> {
    modules: &'m [Module],
    slots: Vec<Slot>,
    /// The slot of each local of each module.
    locals: Vec<Vec<usize>>,
    /// The slot holding each module's unnamed default value.
    defaults: Vec<Option<usize>>,
    /// The slot of each module's namespace object, once something reads it.
    namespaces: Vec<Option<usize>>,
    externals: Vec<External>,
    /// Every loader specifier the bundle imports, in first-seen order.
    specifiers: Vec<&'static str>,
    /// What each name asked of each module resolved to.
    resolved: RapidHashMap<(usize, Imported), Resolution>,
    /// The names each module exports, once asked for.
    exported: Vec<Option<Rc<BTreeSet<String>>>>,
    /// Cumulative export-name and resolution entries recorded so far.
    export_entries: usize,
}

fn write_property_name(out: &mut Output, name: &str) -> Result<(), PageCompileError> {
    if is_identifier_name(name) {
        out.push_str(name)
    } else {
        out.push_json_string(name)
    }
}

/// Whether `name` can be a binding of a module's top level.
fn is_binding_name(name: &str) -> bool {
    is_identifier_name(name) && !is_reserved_keyword(name) && !matches!(name, "eval" | "arguments")
}

impl<'m> Linker<'m> {
    fn new(modules: &'m [Module]) -> Self {
        let mut linker = Self {
            modules,
            slots: Vec::new(),
            locals: Vec::new(),
            defaults: vec![None; modules.len()],
            namespaces: vec![None; modules.len()],
            externals: Vec::new(),
            specifiers: Vec::new(),
            resolved: RapidHashMap::new(),
            exported: vec![None; modules.len()],
            export_entries: 0,
        };
        let entry = modules.len() - 1;
        for (index, module) in modules.iter().enumerate() {
            let slots = module
                .info
                .locals
                .iter()
                .map(|local| {
                    let sites = local.sites.iter().cloned().map(|site| (index, site));
                    linker.slot(SlotKind::Internal, &local.name, false, sites.collect())
                })
                .collect();
            linker.locals.push(slots);
            if index != entry && matches!(module.info.default, Some(DefaultExport::Value { .. })) {
                linker.defaults[index] =
                    Some(linker.slot(SlotKind::Internal, "_default", false, Vec::new()));
            }
            for source in &module.sources {
                if let Source::External(specifier) = source {
                    if !linker.specifiers.contains(specifier) {
                        linker.specifiers.push(specifier);
                    }
                }
            }
        }
        linker
    }

    fn slot(
        &mut self,
        kind: SlotKind,
        desired: &str,
        unnamed: bool,
        sites: Vec<(usize, Site)>,
    ) -> usize {
        self.slots.push(Slot {
            kind,
            desired: desired.to_owned(),
            unnamed,
            name: String::new(),
            sites,
        });
        self.slots.len() - 1
    }

    fn external(&mut self, specifier: &'static str, imported: &Imported) -> usize {
        if let Some(external) = self
            .externals
            .iter()
            .find(|external| external.specifier == specifier && external.imported == *imported)
        {
            return external.slot;
        }
        let desired = match imported {
            Imported::Named(name) => name.as_str(),
            Imported::Default => "_default",
            Imported::Namespace => "_namespace",
        };
        let slot = self.slot(SlotKind::External, desired, true, Vec::new());
        self.externals.push(External {
            specifier,
            imported: imported.clone(),
            slot,
        });
        slot
    }

    fn namespace(&mut self, module: usize) -> usize {
        if let Some(slot) = self.namespaces[module] {
            return slot;
        }
        let slot = self.slot(SlotKind::Internal, "_namespace", true, Vec::new());
        self.namespaces[module] = Some(slot);
        slot
    }

    fn charge_export_entries(&mut self, count: usize) -> Result<(), PageCompileError> {
        self.export_entries = self.export_entries.saturating_add(count);
        if self.export_entries > MAX_EXPORT_ENTRIES {
            return Err(PageCompileError::ExportLimit {
                limit: MAX_EXPORT_ENTRIES,
            });
        }
        Ok(())
    }

    /// What `imported` names in what `record` of `module` requests.
    fn requested(
        &mut self,
        module: usize,
        record: usize,
        imported: &Imported,
    ) -> Result<Resolution, PageCompileError> {
        match self.modules[module].sources[record] {
            Source::External(specifier) => Ok(Resolution::Slot(self.external(specifier, imported))),
            Source::Module(target) => self.export(target, imported),
        }
    }

    /// What `module` exports as `imported`, through its re-exports.
    fn export(
        &mut self,
        module: usize,
        imported: &Imported,
    ) -> Result<Resolution, PageCompileError> {
        if *imported == Imported::Namespace {
            return Ok(Resolution::Slot(self.namespace(module)));
        }
        let key = (module, imported.clone());
        if let Some(resolution) = self.resolved.get(&key) {
            return Ok(*resolution);
        }
        let info = &self.modules[module].info;
        let name = imported.export_name();
        let own = info.exports.iter().find(|(exported, _)| exported == name);
        let resolution = match own {
            Some((_, Exported::Local(local))) => Resolution::Slot(self.locals[module][*local]),
            Some((_, Exported::Import(import))) => {
                let binding = &info.imports[*import];
                self.requested(module, binding.record, &binding.imported)?
            }
            Some((_, Exported::From { record, imported })) => {
                self.requested(module, *record, imported)?
            }
            Some((_, Exported::DefaultValue)) => {
                self.defaults[module].map_or(Resolution::Missing, Resolution::Slot)
            }
            None if *imported == Imported::Default => Resolution::Missing,
            None => self.starred(module, imported)?,
        };
        self.charge_export_entries(1)?;
        self.resolved.insert(key, resolution);
        Ok(resolution)
    }

    /// What the `export *`s of `module` supply as `imported`.
    fn starred(
        &mut self,
        module: usize,
        imported: &Imported,
    ) -> Result<Resolution, PageCompileError> {
        let mut found = Resolution::Missing;
        for star in &self.modules[module].info.stars {
            found = match (found, self.requested(module, *star, imported)?) {
                (found, Resolution::Missing) => found,
                (Resolution::Missing, supplied) => supplied,
                (Resolution::Slot(held), Resolution::Slot(supplied)) if held == supplied => found,
                _ => return Ok(Resolution::Ambiguous),
            };
        }
        Ok(found)
    }

    fn unresolved(
        &self,
        module: usize,
        record: usize,
        imported: &Imported,
        resolution: Resolution,
    ) -> PageCompileError {
        let importer = self.modules[module].path.clone();
        let specifier = self.modules[module].info.records[record].clone();
        let name = imported.export_name().to_owned();
        match resolution {
            Resolution::Ambiguous => PageCompileError::AmbiguousExport {
                importer,
                specifier,
                name,
            },
            Resolution::Missing | Resolution::Slot(_) => PageCompileError::MissingExport {
                importer,
                specifier,
                name,
            },
        }
    }

    /// The slot `imported` names in what `record` of `module` requests, which
    /// has to supply it.
    fn required(
        &mut self,
        module: usize,
        record: usize,
        imported: &Imported,
    ) -> Result<usize, PageCompileError> {
        match self.requested(module, record, imported)? {
            Resolution::Slot(slot) => Ok(slot),
            resolution => Err(self.unresolved(module, record, imported, resolution)),
        }
    }

    /// Points every read of an import binding at the slot it stands for.
    fn bind_imports(&mut self) -> Result<(), PageCompileError> {
        for (index, module) in self.modules.iter().enumerate() {
            for binding in &module.info.imports {
                let slot = self.required(index, binding.record, &binding.imported)?;
                let external_specifier = match module.sources[binding.record] {
                    Source::External(specifier) => Some(specifier),
                    Source::Module(_) => None,
                };
                let synthetic_jsx_alias = external_specifier == Some("react/jsx-runtime")
                    && matches!(
                        &binding.imported,
                        Imported::Named(name) if binding.local.strip_prefix('_') == Some(name.as_str())
                    );
                let slot = &mut self.slots[slot];
                if slot.unnamed && !synthetic_jsx_alias {
                    slot.desired.clone_from(&binding.local);
                    slot.unnamed = false;
                }
                let reads = binding.sites.iter().filter(|site| !site.declares);
                slot.sites.extend(reads.cloned().map(|site| (index, site)));
            }
        }
        Ok(())
    }

    /// Every `export … from` of every module names something its source
    /// supplies, whether or not anything imports it.
    fn check_re_exports(&mut self) -> Result<(), PageCompileError> {
        for (index, module) in self.modules.iter().enumerate() {
            for (_, exported) in &module.info.exports {
                if let Exported::From { record, imported } = exported {
                    self.required(index, *record, imported)?;
                }
            }
        }
        Ok(())
    }

    /// Every name `module` exports, its own and those of its `export *`s.
    fn exported_names(&mut self, module: usize) -> Result<Rc<BTreeSet<String>>, PageCompileError> {
        if let Some(names) = &self.exported[module] {
            return Ok(Rc::clone(names));
        }
        let info = &self.modules[module].info;
        let mut names: BTreeSet<String> = BTreeSet::new();
        for (name, _) in &info.exports {
            if names.insert(name.clone()) {
                self.charge_export_entries(1)?;
            }
        }
        for star in &info.stars {
            if let Source::Module(target) = self.modules[module].sources[*star] {
                let starred = self.exported_names(target)?;
                for name in starred.iter().filter(|name| *name != "default") {
                    if names.insert(name.clone()) {
                        self.charge_export_entries(1)?;
                    }
                }
            }
        }
        let names = Rc::new(names);
        self.exported[module] = Some(Rc::clone(&names));
        Ok(names)
    }

    /// Every name `module` exports with the slot behind it.
    fn exports(&mut self, module: usize) -> Result<BTreeMap<String, usize>, PageCompileError> {
        let names = self.exported_names(module)?;
        let mut resolved = BTreeMap::new();
        for name in names.iter() {
            if let Resolution::Slot(slot) = self.export(module, &Imported::named(name))? {
                resolved.insert(name.clone(), slot);
            }
        }
        Ok(resolved)
    }

    /// Gives every slot its output name: the one it asked for unless it is no
    /// binding name, another slot took it, a module or the linker reads it as
    /// a global, or a scope around one of its reads binds it; otherwise a
    /// name no scope of any module binds.
    fn name_slots(&mut self) {
        let modules = self.modules;
        let globals: RapidHashSet<&str> = modules
            .iter()
            .flat_map(|module| module.info.globals.iter().map(String::as_str))
            .chain(GENERATED_GLOBALS.iter().copied())
            .collect();
        let bound: RapidHashSet<&str> = modules
            .iter()
            .flat_map(|module| module.info.scopes.names())
            .collect();
        let mut taken: RapidHashSet<String> = RapidHashSet::new();
        let mut order: Vec<usize> = (0..self.slots.len()).collect();
        order.sort_by_key(|slot| self.slots[*slot].kind != SlotKind::External);
        for index in order {
            let slot = &self.slots[index];
            let desired = if is_binding_name(&slot.desired) {
                slot.desired.as_str()
            } else {
                UNNAMED
            };
            let shadowed = slot.sites.iter().any(|(module, site)| {
                !site.declares && modules[*module].info.scopes.shadows(site.scope, desired)
            });
            let free = |name: &str| !taken.contains(name) && !globals.contains(name);
            let name = if free(desired) && !shadowed {
                desired.to_owned()
            } else {
                (1..)
                    .map(|n| format!("{desired}${n}"))
                    .find(|name| free(name) && !bound.contains(name.as_str()))
                    .expect("an unbounded search for a fresh name ends")
            };
            taken.insert(name.clone());
            self.slots[index].name = name;
        }
    }

    fn default_edits(&self, index: usize, edits: &mut Vec<Edit>) {
        match (&self.modules[index].info.default, self.defaults[index]) {
            (Some(DefaultExport::Declaration { prefix }), _) => edits.push(Edit {
                range: *prefix,
                replacement: Replacement::Empty,
            }),
            (Some(DefaultExport::Value { prefix, close }), Some(slot)) => {
                edits.push(Edit {
                    range: *prefix,
                    replacement: Replacement::DefaultConst(slot),
                });
                edits.extend(close.map(|at| Edit {
                    range: (at, at),
                    replacement: Replacement::Semicolon,
                }));
            }
            _ => {}
        }
    }

    /// Writes module `index` into `out` with its module syntax removed and
    /// every name of a slot written as the slot's output name.
    fn write_rewritten(
        &self,
        index: usize,
        is_entry: bool,
        out: &mut Output,
    ) -> Result<(), PageCompileError> {
        let module = &self.modules[index];
        let code = module.code.as_str();
        let bytes = code.as_bytes();
        let mut edits: Vec<Edit> = Vec::new();
        for (start, end) in &module.info.removals {
            let (from, to) = (*start as usize, *end as usize);
            let whole_line =
                (from == 0 || bytes[from - 1] == b'\n') && bytes.get(to) == Some(&b'\n');
            edits.push(Edit {
                range: (*start, *end + u32::from(whole_line)),
                replacement: Replacement::Empty,
            });
        }
        if !is_entry {
            self.default_edits(index, &mut edits);
        }
        for (slot_index, slot) in self.slots.iter().enumerate() {
            for (_, site) in slot.sites.iter().filter(|(module, _)| *module == index) {
                let written = &code[site.range.0 as usize..site.range.1 as usize];
                if written != slot.name {
                    edits.push(Edit {
                        range: site.range,
                        replacement: Replacement::Rename {
                            slot: slot_index,
                            shorthand: site.shorthand,
                        },
                    });
                }
            }
        }
        edits.sort_by_key(|edit| edit.range);
        let mut cursor = 0;
        for edit in edits {
            let (start, end) = (edit.range.0 as usize, edit.range.1 as usize);
            if start < cursor {
                continue;
            }
            out.push_str(&code[cursor..start])?;
            match edit.replacement {
                Replacement::Empty => {}
                Replacement::DefaultConst(slot) => {
                    out.push_str("const ")?;
                    out.push_str(&self.slots[slot].name)?;
                    out.push_str(" = ")?;
                }
                Replacement::Semicolon => out.push(';')?,
                Replacement::Rename { slot, shorthand } => {
                    let written = &code[start..end];
                    let name = &self.slots[slot].name;
                    match shorthand {
                        Shorthand::No => out.push_str(name)?,
                        Shorthand::Literal if written == "__proto__" => {
                            out.push_str("[\"__proto__\"]: ")?;
                            out.push_str(name)?;
                        }
                        Shorthand::Literal | Shorthand::Pattern => {
                            out.push_str(written)?;
                            out.push_str(": ")?;
                            out.push_str(name)?;
                        }
                    }
                }
            }
            cursor = end;
        }
        out.push_str(&code[cursor..])
    }

    fn write_import_statements(&self, out: &mut Output) -> Result<(), PageCompileError> {
        for specifier in &self.specifiers {
            let quoted = serde_json::Value::from(*specifier).to_string();
            let of = |wanted: fn(&Imported) -> bool| {
                self.externals
                    .iter()
                    .filter(move |external| {
                        external.specifier == *specifier && wanted(&external.imported)
                    })
                    .map(|external| (&external.imported, self.slots[external.slot].name.as_str()))
            };
            let mut has_clause = false;
            let mut has_default = false;
            for (_, local) in of(|imported| *imported == Imported::Default) {
                if has_default {
                    out.push_str(", ")?;
                } else {
                    out.push_str("import ")?;
                    has_default = true;
                    has_clause = true;
                }
                out.push_str(local)?;
            }
            let mut has_named = false;
            for (imported, local) in of(|imported| matches!(imported, Imported::Named(_))) {
                if !has_named {
                    if has_clause {
                        out.push_str(", { ")?;
                    } else {
                        out.push_str("import { ")?;
                        has_clause = true;
                    }
                    has_named = true;
                } else {
                    out.push_str(", ")?;
                }
                match imported {
                    Imported::Named(name) if name == local => out.push_str(local)?,
                    Imported::Named(name) => {
                        write_property_name(out, name)?;
                        out.push_str(" as ")?;
                        out.push_str(local)?;
                    }
                    Imported::Default | Imported::Namespace => out.push_str(local)?,
                }
            }
            if has_named {
                out.push_str(" }")?;
            }
            if has_clause {
                out.push_str(" from ")?;
                out.push_str(&quoted)?;
                out.push_str(";\n")?;
            }
            let mut any_namespace = false;
            for (_, namespace) in of(|imported| *imported == Imported::Namespace) {
                any_namespace = true;
                out.push_str("import * as ")?;
                out.push_str(namespace)?;
                out.push_str(" from ")?;
                out.push_str(&quoted)?;
                out.push_str(";\n")?;
            }
            if !has_clause && !any_namespace {
                out.push_str("import ")?;
                out.push_str(&quoted)?;
                out.push_str(";\n")?;
            }
        }
        Ok(())
    }

    fn write_namespace_object(
        &self,
        slot: usize,
        names: &BTreeMap<String, usize>,
        out: &mut Output,
    ) -> Result<(), PageCompileError> {
        out.push_str("const ")?;
        out.push_str(&self.slots[slot].name)?;
        out.push_str(" = Object.freeze({ __proto__: null, ")?;
        for (index, (name, exported)) in names.iter().enumerate() {
            if index > 0 {
                out.push_str(", ")?;
            }
            out.push_str("get ")?;
            write_property_name(out, name)?;
            out.push_str("() { return ")?;
            out.push_str(&self.slots[*exported].name)?;
            out.push_str("; }")?;
        }
        out.push_str(" });\n")
    }

    /// What the bundle exports: the entry's exports, less a default its own
    /// `export default` statement still declares.
    fn write_export_statement(
        &self,
        names: &BTreeMap<String, usize>,
        out: &mut Output,
    ) -> Result<(), PageCompileError> {
        if names.is_empty() {
            return Ok(());
        }
        out.push_str("export { ")?;
        for (index, (name, slot)) in names.iter().enumerate() {
            if index > 0 {
                out.push_str(", ")?;
            }
            let local = self.slots[*slot].name.as_str();
            out.push_str(local)?;
            if local != name {
                out.push_str(" as ")?;
                write_property_name(out, name)?;
            }
        }
        out.push_str(" };\n")
    }
}

/// The flat ES module of `modules`, which are in evaluation order with the
/// entry last, bounded to [`MAX_PAGE_SOURCE_BYTES`] as it emits.
pub(super) fn link(modules: &[Module]) -> Result<String, PageCompileError> {
    let entry = modules.len() - 1;
    let mut linker = Linker::new(modules);
    linker.bind_imports()?;
    linker.check_re_exports()?;
    let mut exported = linker.exports(entry)?;
    let declares_default = modules[entry].info.default.is_some();
    if !declares_default && !exported.contains_key("default") {
        return Err(PageCompileError::MissingDefaultExport {
            entry: modules[entry].path.clone(),
        });
    }
    if declares_default {
        exported.remove("default");
    }
    let mut namespaces: Vec<Option<BTreeMap<String, usize>>> = vec![None; modules.len()];
    while let Some(module) =
        (0..modules.len()).find(|m| linker.namespaces[*m].is_some() && namespaces[*m].is_none())
    {
        namespaces[module] = Some(linker.exports(module)?);
    }
    linker.name_slots();

    let mut out = Output::new(MAX_PAGE_SOURCE_BYTES);
    linker.write_import_statements(&mut out)?;
    for index in 0..modules.len() {
        let module_start = out.len();
        linker.write_rewritten(index, index == entry, &mut out)?;
        out.trim_end_from(module_start);
        out.push('\n')?;
        if let (Some(slot), Some(names)) = (linker.namespaces[index], &namespaces[index]) {
            linker.write_namespace_object(slot, names, &mut out)?;
        }
    }
    linker.write_export_statement(&exported, &mut out)?;
    Ok(out.buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_json_string_matches_serde_and_enforces_cap() {
        for sample in [
            "",
            "a b",
            "\"quoted\"\\path\n\r\t\x08\x0c",
            "\x00\x1f-\u{00e9}\u{1f600}",
        ] {
            let mut out = Output::new(256);
            out.push_json_string(sample).unwrap();
            assert_eq!(out.buf, serde_json::Value::from(sample).to_string());
        }

        let big = "\n".repeat(60);
        let mut bounded = Output::new(64);
        let err = bounded.push_json_string(&big).unwrap_err();
        assert!(
            matches!(err, PageCompileError::TooLarge { bytes, limit: 64 } if bytes <= 66),
            "{err}"
        );
        assert!(bounded.len() <= 64);
    }
}
