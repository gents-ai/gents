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
use super::{PageCompileError, MAX_EXPORT_ENTRIES};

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

/// A replacement of `range` in a module's code.
struct Edit {
    range: Range,
    text: String,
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

fn property_name(name: &str) -> String {
    if is_identifier_name(name) {
        name.to_owned()
    } else {
        serde_json::Value::from(name).to_string()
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
                // Keep oxc's synthetic `_jsx`/`_jsxs`/`_Fragment` aliases unprefixed
                // when uncollided so compiled `.tsx` emits clean `jsx(...)`/`jsxs(...)`.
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
                text: String::new(),
            }),
            (Some(DefaultExport::Value { prefix, close }), Some(slot)) => {
                edits.push(Edit {
                    range: *prefix,
                    text: format!("const {} = ", self.slots[slot].name),
                });
                edits.extend(close.map(|at| Edit {
                    range: (at, at),
                    text: ";".to_owned(),
                }));
            }
            _ => {}
        }
    }

    /// The code of module `index` with its module syntax removed and every
    /// name of a slot written as the slot's output name.
    fn rewritten(&self, index: usize, is_entry: bool) -> String {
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
                text: String::new(),
            });
        }
        if !is_entry {
            self.default_edits(index, &mut edits);
        }
        for slot in &self.slots {
            for (_, site) in slot.sites.iter().filter(|(module, _)| *module == index) {
                let written = &code[site.range.0 as usize..site.range.1 as usize];
                if written != slot.name {
                    edits.push(Edit {
                        range: site.range,
                        text: match site.shorthand {
                            Shorthand::No => slot.name.clone(),
                            Shorthand::Literal if written == "__proto__" => {
                                format!("[\"__proto__\"]: {}", slot.name)
                            }
                            Shorthand::Literal | Shorthand::Pattern => {
                                format!("{written}: {}", slot.name)
                            }
                        },
                    });
                }
            }
        }
        edits.sort_by_key(|edit| edit.range);
        let mut out = String::with_capacity(code.len());
        let mut cursor = 0;
        for edit in edits {
            let (start, end) = (edit.range.0 as usize, edit.range.1 as usize);
            if start < cursor {
                continue;
            }
            out.push_str(&code[cursor..start]);
            out.push_str(&edit.text);
            cursor = end;
        }
        out.push_str(&code[cursor..]);
        out
    }

    fn import_statements(&self) -> String {
        let mut out = String::new();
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
            let mut clauses: Vec<String> = of(|imported| *imported == Imported::Default)
                .map(|(_, local)| local.to_owned())
                .collect();
            let named: Vec<String> = of(|imported| matches!(imported, Imported::Named(_)))
                .map(|(imported, local)| match imported {
                    Imported::Named(name) if name == local => local.to_owned(),
                    Imported::Named(name) => format!("{} as {local}", property_name(name)),
                    Imported::Default | Imported::Namespace => local.to_owned(),
                })
                .collect();
            if !named.is_empty() {
                clauses.push(format!("{{ {} }}", named.join(", ")));
            }
            let namespaces: Vec<&str> = of(|imported| *imported == Imported::Namespace)
                .map(|(_, local)| local)
                .collect();
            if clauses.is_empty() && namespaces.is_empty() {
                out.push_str(&format!("import {quoted};\n"));
            }
            if !clauses.is_empty() {
                out.push_str(&format!("import {} from {quoted};\n", clauses.join(", ")));
            }
            for namespace in namespaces {
                out.push_str(&format!("import * as {namespace} from {quoted};\n"));
            }
        }
        out
    }

    fn namespace_object(&self, slot: usize, names: &BTreeMap<String, usize>) -> String {
        let getters: Vec<String> = names
            .iter()
            .map(|(name, exported)| {
                format!(
                    "get {}() {{ return {}; }}",
                    property_name(name),
                    self.slots[*exported].name
                )
            })
            .collect();
        format!(
            "const {} = Object.freeze({{ __proto__: null, {} }});\n",
            self.slots[slot].name,
            getters.join(", ")
        )
    }

    /// What the bundle exports: the entry's exports, less a default its own
    /// `export default` statement still declares.
    fn export_statement(&self, names: &BTreeMap<String, usize>) -> String {
        let specifiers: Vec<String> = names
            .iter()
            .map(|(name, slot)| {
                let local = self.slots[*slot].name.as_str();
                if local == name {
                    local.to_owned()
                } else {
                    format!("{local} as {}", property_name(name))
                }
            })
            .collect();
        if specifiers.is_empty() {
            String::new()
        } else {
            format!("export {{ {} }};\n", specifiers.join(", "))
        }
    }
}

/// The flat ES module of `modules`, which are in evaluation order with the
/// entry last.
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

    let mut out = linker.import_statements();
    for index in 0..modules.len() {
        out.push_str(linker.rewritten(index, index == entry).trim_end());
        out.push('\n');
        if let (Some(slot), Some(names)) = (linker.namespaces[index], &namespaces[index]) {
            out.push_str(&linker.namespace_object(slot, names));
        }
    }
    out.push_str(&linker.export_statement(&exported));
    Ok(out)
}
