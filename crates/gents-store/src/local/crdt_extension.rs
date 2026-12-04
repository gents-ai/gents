//! The custom field CRDT types a binary embedding Gents registers on its
//! nodes, and the refusal of a store whose values need a type this build
//! lacks. The owner is `Proofs/Store/CustomCrdts.lean`.
//!
//! A type belongs to the binary outside Gents that implements it. Gents never
//! names a type's crate and keeps no process-global registry: the list is an
//! argument, so one command's nodes hold exactly the types its caller passed,
//! and a second node in the same process holds only its own.

use std::sync::Arc;

use crdt::stored::Part;
use crdt::{CausalCrdt, DeltaParts, FieldCrdt, FieldWrite, MergeResult, TaggedCrdt};
use defra_core::block::CrdtDelta;
use document::{FieldOp, NormalValue};
use schema::{CType, FieldDescription};

/// One custom type as a caller carries it. The instance is built once, when
/// the caller composes the list, and every node of the invocation shares it:
/// [`FieldCrdt`]'s methods are pure functions of their arguments, and the name
/// a duplicate is decided on is read there, before any store opens (Lean
/// `CustomCrdts.accept`).
#[derive(Clone)]
pub struct CrdtType {
    name: CType,
    crdt: Arc<dyn FieldCrdt>,
}

impl CrdtType {
    pub fn new<T>(crdt: T) -> Self
    where
        T: FieldCrdt + 'static,
    {
        let name = crdt.ctype();
        Self {
            name,
            crdt: Arc::new(crdt),
        }
    }

    /// The type's declared type, which a custom registration answers as
    /// `CType::Custom`.
    pub fn name(&self) -> CType {
        self.name
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CrdtExtensionsError {
    #[error(
        "the custom CRDT type '{name}' is registered twice; one binary registers each type once"
    )]
    Duplicate { name: String },
}

/// The custom types one invocation registers on every node it opens. Cloning
/// shares the list; the empty list registers nothing.
#[derive(Clone, Default)]
pub struct CrdtExtensions(Vec<CrdtType>);

impl CrdtExtensions {
    /// No custom types, as every binary that registers none passes.
    pub fn none() -> Self {
        Self::default()
    }

    /// `types`, refused when one name appears twice. The refusal is the
    /// composition's, not a node build's: a list that fails here is decided
    /// before the first store is touched.
    pub fn new(types: Vec<CrdtType>) -> Result<Self, CrdtExtensionsError> {
        // Lean `CustomCrdts.refusal`: the first name the list repeats. A
        // name's own validity is `CrdtName`'s, at construction.
        let names: Vec<&str> = types
            .iter()
            .filter_map(|crdt| match &crdt.name {
                CType::Custom(name) => Some(name.as_str()),
                _ => None,
            })
            .collect();
        for (index, name) in names.iter().enumerate() {
            if names[..index].contains(name) {
                return Err(CrdtExtensionsError::Duplicate {
                    name: (*name).to_owned(),
                });
            }
        }
        Ok(Self(types))
    }

    /// The names this list registers, in the caller's order.
    pub fn names(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|crdt| match crdt.name {
                CType::Custom(name) => name.as_str().to_owned(),
                name => name.to_string(),
            })
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `builder` with every type of this list registered on it. One call per
    /// node: defradb.rs keeps a node's types on the node's own builder, so
    /// each node a command opens over one home gets this same list (Lean
    /// `CustomCrdts.every_role_registers_the_provided_types`).
    pub fn register(&self, builder: defra_node::NodeBuilder) -> defra_node::NodeBuilder {
        self.0.iter().fold(builder, |builder, crdt| {
            builder.with_crdt(Shared(Arc::clone(&crdt.crdt)))
        })
    }
}

/// What opening a store does, from the one thing a build can observe while it
/// opens: the name defradb.rs reports when the store holds a type this build
/// lacks (Lean `CustomCrdts.Disposition`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreDisposition {
    Open,
    Refuse,
}

impl StoreDisposition {
    /// `missing`: the type a store holds values of and this build does not
    /// register, as [`unregistered_stored_crdt`] reports it. A store this build
    /// can read opens; one that needs a type it lacks is refused, naming the
    /// type (Lean `CustomCrdts.disposition`, `the_refusal_names_the_type`).
    pub fn of(missing: Option<&str>) -> Self {
        match missing {
            None => Self::Open,
            Some(_) => Self::Refuse,
        }
    }
}

static COMPOSITION: std::sync::OnceLock<CrdtExtensions> = std::sync::OnceLock::new();

/// The custom types this process's binary composes.
///
/// One value per process, like `gents_automation::lifecycle_hooks::composition`:
/// a type list is the build's shape, not a request's, and every node, command
/// and test in one process must see the same list or a node could refuse a
/// store another node just wrote. An unset record is the empty list, which is
/// every binary that registers no types.
pub fn composed() -> CrdtExtensions {
    COMPOSITION.get().cloned().unwrap_or_default()
}

/// Install `crdts` as this process's composition. The composition root calls
/// this once before anything opens a store; a second call is refused so two
/// libraries in one binary cannot each claim the shape.
pub fn compose(crdts: CrdtExtensions) -> Result<(), ComposeError> {
    COMPOSITION
        .set(crdts)
        .map_err(|_| ComposeError::AlreadyComposed)
}

#[derive(Debug, thiserror::Error)]
pub enum ComposeError {
    #[error("this process's custom CRDT composition is already installed")]
    AlreadyComposed,
}

/// The custom CRDT type a store's own error says it needs and this build does
/// not register. Re-exported from the store owner, which decides it; see
/// `backend_protection::unregistered_stored_crdt` for the premise.
pub use crate::local::backend_protection::unregistered_stored_crdt;

/// [`FieldCrdt`] forwarding to the caller's shared instance, so one
/// registration can seed several nodes: `NodeBuilder::with_crdt` takes the
/// type by value.
struct Shared(Arc<dyn FieldCrdt>);

impl FieldCrdt for Shared {
    fn ctype(&self) -> CType {
        self.0.ctype()
    }

    fn replicates_ops(&self) -> bool {
        self.0.replicates_ops()
    }

    fn op(&self, input: NormalValue, creating: bool) -> Result<FieldOp, crdt::FieldCrdtError> {
        self.0.op(input, creating)
    }

    fn named_op(&self, op: FieldOp) -> Result<FieldOp, crdt::FieldCrdtError> {
        self.0.named_op(op)
    }

    fn apply(
        &self,
        field: &FieldDescription,
        current: Option<&NormalValue>,
        op: &FieldOp,
    ) -> Result<NormalValue, crdt::FieldCrdtError> {
        self.0.apply(field, current, op)
    }

    fn write<'value>(
        &self,
        value: &'value NormalValue,
        op: Option<&'value FieldOp>,
    ) -> FieldWrite<'value> {
        self.0.write(value, op)
    }

    fn block_data(
        &self,
        value: &NormalValue,
        op: Option<&FieldOp>,
    ) -> Result<Option<Vec<u8>>, crdt::FieldCrdtError> {
        self.0.block_data(value, op)
    }

    fn encode(&self, data: &NormalValue) -> Result<Vec<u8>, crdt::FieldCrdtError> {
        self.0.encode(data)
    }

    fn decode(
        &self,
        field: &FieldDescription,
        data: &[u8],
    ) -> Result<NormalValue, crdt::FieldCrdtError> {
        self.0.decode(field, data)
    }

    fn delta(&self, parts: DeltaParts<'_>) -> CrdtDelta {
        self.0.delta(parts)
    }

    fn state(
        &self,
        field: &FieldDescription,
        priority: u64,
        value: &NormalValue,
    ) -> Result<crdt::stored::StoredField, crdt::FieldCrdtError> {
        self.0.state(field, priority, value)
    }

    fn block_state(
        &self,
        field: &FieldDescription,
        priority: u64,
        data: &[u8],
    ) -> Result<crdt::stored::StoredField, crdt::FieldCrdtError> {
        self.0.block_state(field, priority, data)
    }

    fn materialize(&self, state: Part<'_>) -> Option<NormalValue> {
        self.0.materialize(state)
    }

    fn merge(
        &self,
        state: &mut crdt::stored::StoredField,
        incoming: crdt::stored::StoredField,
    ) -> Option<MergeResult> {
        self.0.merge(state, incoming)
    }

    fn folds_exactly(&self, state: Part<'_>) -> bool {
        self.0.folds_exactly(state)
    }

    fn causal(&self) -> Option<&dyn CausalCrdt> {
        self.0.causal()
    }

    fn tagged(&self) -> Option<&dyn TaggedCrdt> {
        self.0.tagged()
    }

    fn blind_op(&self) -> bool {
        self.0.blind_op()
    }
}
