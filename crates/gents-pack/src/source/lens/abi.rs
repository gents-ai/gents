//! What DefraDB's lens host needs of a module (Lean `Pack.LensBuild.abiAdmitted`)
//! and the inspector that reads a module's imports, exports and structure
//! for it.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValType {
    I32,
    I64,
    F32,
    F64,
    V128,
    Funcref,
    Externref,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternKind {
    Function,
    Memory,
    Global,
    Table,
}

/// One import. `params` and `results` are a function's signature and empty
/// for any other kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Import {
    pub module: String,
    pub name: String,
    pub kind: ExternKind,
    pub params: Vec<ValType>,
    pub results: Vec<ValType>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Export {
    pub name: String,
    pub kind: ExternKind,
    pub params: Vec<ValType>,
    pub results: Vec<ValType>,
}

/// What the inspector reads from a module: its imports and exports, how
/// many memories and tables it defines, whether it names a start function,
/// and the largest initial size of a defined memory (pages) and table
/// (elements).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Module {
    pub imports: Vec<Import>,
    pub exports: Vec<Export>,
    pub memories: u64,
    pub tables: u64,
    pub start: bool,
    pub initial_pages: u64,
    pub initial_elements: u64,
}

/// The largest initial memory a lens defines, in 64 KiB pages (Lean
/// `Pack.LensBuild.maxInitialPages`).
pub const MAX_INITIAL_PAGES: u64 = 256;

/// The largest initial table a lens defines, in elements (Lean
/// `Pack.LensBuild.maxInitialElements`).
pub const MAX_INITIAL_ELEMENTS: u64 = 10_000;

/// What the workspace asks of its module: `inverse` when its spec sets it
/// or a case round-trips, `set_param` when its spec has arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Needs {
    pub inverse: bool,
    pub set_param: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Abi {
    Admitted,
    ForeignImport,
    StartFunction,
    ManyMemories,
    ManyTables,
    LargeMemory,
    LargeTable,
    MissingMemory,
    MissingExport,
    WrongExportKind,
    WrongSignature,
    MissingInverse,
    MissingSetParam,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    Missing,
    WrongKind,
    WrongSignature,
    Ok,
}

fn lens_next(item: &Import) -> bool {
    item.module == "lens"
        && item.name == "next"
        && item.kind == ExternKind::Function
        && item.params.is_empty()
        && item.results == [ValType::I32]
}

fn find(
    module: &Module,
    name: &str,
    kind: ExternKind,
    params: &[ValType],
    results: &[ValType],
) -> Found {
    match module.exports.iter().find(|item| item.name == name) {
        None => Found::Missing,
        Some(item) if item.kind != kind => Found::WrongKind,
        Some(item) if item.params == params && item.results == results => Found::Ok,
        Some(_) => Found::WrongSignature,
    }
}

const I32: &[ValType] = &[ValType::I32];

/// What the module exports under each of the host's five names: `memory`,
/// `alloc`, `transform`, `inverse`, `set_param`.
fn host_exports(module: &Module) -> [Found; 5] {
    [
        find(module, "memory", ExternKind::Memory, &[], &[]),
        find(module, "alloc", ExternKind::Function, I32, I32),
        find(module, "transform", ExternKind::Function, &[], I32),
        find(module, "inverse", ExternKind::Function, &[], I32),
        find(module, "set_param", ExternKind::Function, I32, I32),
    ]
}

/// What the module holds before the host reads a document (Lean
/// `Pack.LensBuild.shapeAdmitted`).
fn shape_admitted(module: &Module) -> Abi {
    if module.start {
        Abi::StartFunction
    } else if module.memories > 1 {
        Abi::ManyMemories
    } else if module.tables > 1 {
        Abi::ManyTables
    } else if module.initial_pages > MAX_INITIAL_PAGES {
        Abi::LargeMemory
    } else if module.initial_elements > MAX_INITIAL_ELEMENTS {
        Abi::LargeTable
    } else {
        Abi::Admitted
    }
}

/// Whether the module exports what the host calls (Lean
/// `Pack.LensBuild.exportsAdmitted`).
fn exports_admitted(module: &Module, needs: Needs) -> Abi {
    let found = host_exports(module);
    let [memory, alloc, transform, inverse, set_param] = found;
    if found.contains(&Found::WrongKind) {
        Abi::WrongExportKind
    } else if memory != Found::Ok {
        Abi::MissingMemory
    } else if alloc == Found::Missing || transform == Found::Missing {
        Abi::MissingExport
    } else if found.contains(&Found::WrongSignature) {
        Abi::WrongSignature
    } else if needs.inverse && inverse != Found::Ok {
        Abi::MissingInverse
    } else if needs.set_param && set_param != Found::Ok {
        Abi::MissingSetParam
    } else {
        Abi::Admitted
    }
}

/// Whether DefraDB's lens host can run the module for what the workspace
/// needs, refusing imports first, then its structure, then its exports.
pub fn abi_admitted(module: &Module, needs: Needs) -> Abi {
    if !module.imports.iter().all(lens_next) {
        return Abi::ForeignImport;
    }
    match shape_admitted(module) {
        Abi::Admitted => exports_admitted(module, needs),
        refused => refused,
    }
}

fn val_type(value: wasmparser::ValType) -> ValType {
    match value {
        wasmparser::ValType::I32 => ValType::I32,
        wasmparser::ValType::I64 => ValType::I64,
        wasmparser::ValType::F32 => ValType::F32,
        wasmparser::ValType::F64 => ValType::F64,
        wasmparser::ValType::V128 => ValType::V128,
        wasmparser::ValType::Ref(reference) if reference.is_func_ref() => ValType::Funcref,
        wasmparser::ValType::Ref(_) => ValType::Externref,
    }
}

type Signature = (Vec<ValType>, Vec<ValType>);

#[derive(Debug, thiserror::Error)]
pub enum InspectError {
    #[error(transparent)]
    Parse(#[from] wasmparser::BinaryReaderError),
    #[error("a lens is a core WebAssembly module, not a component")]
    Component,
    #[error("type index {0} is out of bounds")]
    Type(u32),
    #[error("export {name:?} names function {index}, which is not defined")]
    Function { name: String, index: u32 },
}

fn signature(types: &[Signature], index: u32) -> Result<Signature, InspectError> {
    types
        .get(index as usize)
        .cloned()
        .ok_or(InspectError::Type(index))
}

/// The imports and exports of a core module, each with its kind and, for a
/// function, its signature, and the module's defined memories, tables and
/// start function. Functions are held by type index; only an import or an
/// export has its signature read. A component, or a module the parser
/// cannot read, is an error.
pub fn inspect(bytes: &[u8]) -> Result<Module, InspectError> {
    use wasmparser::{ExternalKind, Payload, TypeRef};
    let mut types: Vec<Signature> = Vec::new();
    let mut functions: Vec<u32> = Vec::new();
    let mut module = Module::default();
    let mut exports = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(bytes) {
        match payload? {
            Payload::Version {
                encoding: wasmparser::Encoding::Component,
                ..
            } => return Err(InspectError::Component),
            Payload::TypeSection(reader) => {
                for ty in reader.into_iter_err_on_gc_types() {
                    let ty = ty?;
                    types.push((
                        ty.params().iter().copied().map(val_type).collect(),
                        ty.results().iter().copied().map(val_type).collect(),
                    ));
                }
            }
            Payload::ImportSection(reader) => {
                for import in reader.into_imports() {
                    let import = import?;
                    let (kind, (params, results)) = match import.ty {
                        TypeRef::Func(index) | TypeRef::FuncExact(index) => {
                            functions.push(index);
                            (ExternKind::Function, signature(&types, index)?)
                        }
                        TypeRef::Memory(_) => (ExternKind::Memory, Signature::default()),
                        TypeRef::Table(_) => (ExternKind::Table, Signature::default()),
                        TypeRef::Global(_) | TypeRef::Tag(_) => {
                            (ExternKind::Global, Signature::default())
                        }
                    };
                    module.imports.push(Import {
                        module: import.module.to_owned(),
                        name: import.name.to_owned(),
                        kind,
                        params,
                        results,
                    });
                }
            }
            Payload::FunctionSection(reader) => {
                for index in reader {
                    functions.push(index?);
                }
            }
            Payload::MemorySection(reader) => {
                for memory in reader {
                    module.memories += 1;
                    module.initial_pages = module.initial_pages.max(memory?.initial);
                }
            }
            Payload::TableSection(reader) => {
                for table in reader {
                    module.tables += 1;
                    module.initial_elements = module.initial_elements.max(table?.ty.initial);
                }
            }
            Payload::StartSection { .. } => module.start = true,
            Payload::ExportSection(reader) => {
                for export in reader {
                    let export = export?;
                    exports.push((export.name.to_owned(), export.kind, export.index));
                }
            }
            _ => {}
        }
    }
    for (name, kind, index) in exports {
        let (kind, (params, results)) = match kind {
            ExternalKind::Func | ExternalKind::FuncExact => {
                let ty = functions.get(index as usize).copied().ok_or_else(|| {
                    InspectError::Function {
                        name: name.clone(),
                        index,
                    }
                })?;
                (ExternKind::Function, signature(&types, ty)?)
            }
            ExternalKind::Memory => (ExternKind::Memory, Signature::default()),
            ExternalKind::Table => (ExternKind::Table, Signature::default()),
            ExternalKind::Global | ExternalKind::Tag => (ExternKind::Global, Signature::default()),
        };
        module.exports.push(Export {
            name,
            kind,
            params,
            results,
        });
    }
    Ok(module)
}
