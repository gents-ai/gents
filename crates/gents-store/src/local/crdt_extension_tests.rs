//! The conformance replay of `Proofs/Store/CustomCrdts.lean` and the
//! end-to-end behaviour it decides: a node registers a caller's custom type,
//! writes a field of it, and a build without the type refuses that store
//! while naming the type.

use crdt::stored::{Part, StoredField, ValueKind};
use crdt::{DeltaParts, FieldCrdt, FieldCrdtError, FieldWrite, MergeResult};
use defra_core::block::{CrdtDelta, CustomDeltaPayload};
use document::{FieldOp, NormalValue};
use schema::{CType, CrdtName, FieldDescription};

use super::crdt_extension::{CrdtExtensions, CrdtExtensionsError, CrdtType, StoreDisposition};
use crate::local::backend_protection::unregistered_stored_crdt;

/// defradb.rs's sentence, kept beside the premise in
/// `backend_protection::unregistered_stored_crdt`.
const MARKER: &str = "which this node does not register: register it with `NodeBuilder::with_crdt`";

const NAME: &str = "maxreg";

/// A register, written as a third party writes a custom type: an integer
/// field whose value is the greatest any replica wrote. Its name is a field,
/// so a test list can hold several registers that differ only in name.
#[derive(Clone, Copy)]
struct MaxRegister {
    name: CrdtName,
}

impl MaxRegister {
    fn new() -> Self {
        Self { name: name() }
    }

    fn named(name: &str) -> Self {
        Self {
            name: CrdtName::new(name).expect("the fixtures use valid custom names"),
        }
    }
}

fn name() -> CrdtName {
    CrdtName::new(NAME).expect("a valid custom CRDT name")
}

fn bytes(ctype: CType, value: &NormalValue) -> Result<Vec<u8>, FieldCrdtError> {
    match value {
        NormalValue::Int(value) => Ok(value.to_be_bytes().to_vec()),
        other => Err(FieldCrdtError::InvalidInput {
            crdt: ctype,
            message: format!("{other:?}; a max register holds integers"),
        }),
    }
}

fn value(bytes: &[u8]) -> Option<i64> {
    Some(i64::from_be_bytes(bytes.try_into().ok()?))
}

fn rank(bytes: &[u8]) -> Option<i128> {
    match bytes {
        [] => Some(i128::MIN),
        bytes => value(bytes).map(i128::from),
    }
}

impl FieldCrdt for MaxRegister {
    fn ctype(&self) -> CType {
        CType::Custom(self.name)
    }

    fn replicates_ops(&self) -> bool {
        false
    }

    fn op(&self, input: NormalValue, _creating: bool) -> Result<FieldOp, FieldCrdtError> {
        bytes(self.ctype(), &input)?;
        Ok(FieldOp::Set(input))
    }

    fn apply(
        &self,
        _field: &FieldDescription,
        current: Option<&NormalValue>,
        op: &FieldOp,
    ) -> Result<NormalValue, FieldCrdtError> {
        let FieldOp::Set(input) = op else {
            return Err(FieldCrdtError::UnsupportedOp {
                crdt: self.ctype(),
                op: op.name(),
            });
        };
        let current = current.unwrap_or(&NormalValue::Null);
        Ok(
            match (
                rank(&bytes(self.ctype(), current)?),
                rank(&bytes(self.ctype(), input)?),
            ) {
                (Some(current_rank), Some(input_rank)) if current_rank > input_rank => {
                    current.clone()
                }
                _ => input.clone(),
            },
        )
    }

    fn write<'value>(
        &self,
        value: &'value NormalValue,
        _op: Option<&'value FieldOp>,
    ) -> FieldWrite<'value> {
        FieldWrite {
            data: value,
            merges: true,
        }
    }

    fn block_data(
        &self,
        value: &NormalValue,
        _op: Option<&FieldOp>,
    ) -> Result<Option<Vec<u8>>, FieldCrdtError> {
        bytes(self.ctype(), value).map(Some)
    }

    fn decode(&self, field: &FieldDescription, data: &[u8]) -> Result<NormalValue, FieldCrdtError> {
        value(data)
            .map(NormalValue::Int)
            .ok_or_else(|| FieldCrdtError::Decode {
                field: field.name.clone(),
                message: format!("{} bytes are not a max register", data.len()),
            })
    }

    fn delta(&self, parts: DeltaParts<'_>) -> CrdtDelta {
        CrdtDelta::Custom(CustomDeltaPayload {
            crdt: self.name.as_str().to_owned(),
            field_name: parts.field_name.to_owned(),
            priority: parts.priority,
            nonce: None,
            collection_version_id: parts.collection_version_id.to_owned(),
            data: parts.data,
        })
    }

    fn state(
        &self,
        field: &FieldDescription,
        priority: u64,
        value: &NormalValue,
    ) -> Result<StoredField, FieldCrdtError> {
        Ok(StoredField {
            name: field.name.clone(),
            kind: ValueKind::Custom(self.name),
            priority,
            value: bytes(self.ctype(), value)?,
        })
    }

    fn materialize(&self, state: Part<'_>) -> Option<NormalValue> {
        (state.kind == ValueKind::Custom(self.name))
            .then(|| value(state.value).map(NormalValue::Int))
            .flatten()
    }

    fn merge(&self, state: &mut StoredField, incoming: StoredField) -> Option<MergeResult> {
        let current = (rank(&state.value)?, state.priority);
        let offered = (rank(&incoming.value)?, incoming.priority);
        if offered <= current {
            return Some(MergeResult::RejectedTieBreak);
        }
        *state = incoming;
        Some(MergeResult::Applied)
    }

    fn folds_exactly(&self, _state: Part<'_>) -> bool {
        true
    }
}

/// The error a build answers with when a store holds a type it lacks, worded
/// as defradb.rs words it (`db::Error::UnregisteredStoredCrdt`; that type is
/// private to defradb.rs, so the adapter keys on this text and its marker).
fn stored_type_error(name: Option<&str>) -> anyhow::Error {
    match name {
        Some(name) => anyhow::anyhow!(
            "failed to open database: this store holds values of the custom CRDT type `{name}`, {MARKER} before opening the store"
        ),
        None => anyhow::anyhow!("failed to open database: a store this build can read"),
    }
}

#[test]
fn custom_crdts_contract_matches_lean_model() {
    use gents_lean_vocab::families;
    families::custom_crdts_registrations::replay(|input| {
        let types = input
            .names
            .iter()
            .map(|name| CrdtType::new(MaxRegister::named(name)))
            .collect();
        match CrdtExtensions::new(types) {
            Ok(extensions) => families::custom_crdts_registrations::Outcome {
                registered: extensions.names(),
                refusal: None,
            },
            Err(CrdtExtensionsError::Duplicate { name }) => {
                families::custom_crdts_registrations::Outcome {
                    registered: Vec::new(),
                    refusal: Some(name),
                }
            }
        }
    });
    families::custom_crdts_disposition::replay(|input| {
        let name = unregistered_stored_crdt(stored_type_error(input.missing.as_deref()).as_ref());
        families::custom_crdts_disposition::DispositionOutput {
            disposition: StoreDisposition::of(name.as_deref()),
            named: name,
            offers_fresh_start: false,
        }
    });
}

#[test]
fn a_registered_list_keeps_the_callers_order_and_refuses_a_duplicate() {
    let one = CrdtExtensions::new(vec![CrdtType::new(MaxRegister::new())])
        .expect("a distinct list registers");
    assert_eq!(one.names(), [NAME]);
    let two = CrdtExtensions::new(vec![
        CrdtType::new(MaxRegister::new()),
        CrdtType::new(MaxRegister::named("minreg")),
    ])
    .expect("two distinct names register");
    assert_eq!(two.names(), [NAME, "minreg"]);
    assert!(matches!(
        CrdtExtensions::new(vec![
            CrdtType::new(MaxRegister::new()),
            CrdtType::new(MaxRegister::new()),
        ]),
        Err(CrdtExtensionsError::Duplicate { name }) if name == NAME
    ));
}

#[test]
fn the_empty_list_registers_nothing() {
    assert!(CrdtExtensions::none().names().is_empty());
    assert!(CrdtExtensions::none().is_empty());
}

#[test]
fn a_store_holding_a_custom_value_opens_only_with_its_type() {
    workers::block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let identity_path = dir.path().join("identity.key");
        let identity = crate::identity::KeyIdentity::load_or_create(identity_path, None).unwrap();
        let did = crate::identity::NodeIdentity::did(&identity).to_owned();
        let sdl = r#"type Score { player: String best: Int @crdt(custom: "maxreg") }"#;
        let build = |crdts: &CrdtExtensions| {
            let data = data.clone();
            let did = did.clone();
            crdts
                .register(
                    defra_node::Node::builder()
                        .data_path(&data)
                        .with_storage_backend(defra_node::StorageBackend::Regolith)
                        .with_node_identity_did(did),
                )
                .build()
        };

        let registered = CrdtExtensions::new(vec![CrdtType::new(MaxRegister::new())]).unwrap();
        let node = build(&registered).await.expect("the node builds");
        node.add_collection(sdl)
            .await
            .expect("the collection is accepted");
        let created = node
            .execute(r#"mutation { add_Score(input: {player: "ann", best: 5}) { _docID } }"#)
            .await;
        assert!(!created.has_errors(), "{:?}", created.errors);
        node.shutdown().await.expect("node shutdown");
        drop(node);

        let refused = build(&CrdtExtensions::none()).await;
        match refused {
            Err(error) => assert_eq!(
                unregistered_stored_crdt(&error).as_deref(),
                Some(NAME),
                "a build without the type is refused for the wrong reason: {error}"
            ),
            Ok(_) => panic!("a build without the type opened a store holding its values"),
        }

        let node = build(&registered)
            .await
            .expect("the type opens its own store");
        let read = node.execute("{ Score { player best } }").await;
        assert_eq!(
            read.data.unwrap()["Score"],
            serde_json::json!([{"player": "ann", "best": 5}])
        );
        node.shutdown().await.expect("node shutdown");
    })
    .unwrap();
}

#[test]
fn a_store_needing_an_unregistered_type_is_named_and_never_a_fresh_start() {
    let error = stored_type_error(Some("yrs"));
    assert_eq!(
        unregistered_stored_crdt(error.as_ref()).as_deref(),
        Some("yrs")
    );
    assert_eq!(
        unregistered_stored_crdt(stored_type_error(None).as_ref()),
        None
    );
    let refusal =
        crate::local::backend_protection::BackendProtectionError::UnregisteredStoredCrdt {
            name: "yrs".to_owned(),
        };
    let text = refusal.to_string();
    assert!(text.contains("'yrs'"), "{text}");
    assert!(text.contains("Nothing in it was changed"), "{text}");
    assert!(!text.contains("rm -rf"), "{text}");
    assert!(
        gents_protocol::error_chain::find_source::<
            gents_protocol::operations::install_repair::IncompatibleStore,
        >(error.as_ref())
        .is_none(),
        "an unregistered type is not a store an older Gents made"
    );
}
