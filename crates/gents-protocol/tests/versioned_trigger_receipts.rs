use gents_lean_vocab::families::versioned_receipts_keys as wire;
use gents_protocol::trigger_delivery::{verified_task_fire, FireIdentity};
use serde_json::json;

#[test]
fn receipt_keys_and_verification_follow_the_modeled_version() {
    wire::replay(|input: &wire::ReceiptInput| {
        let identity = FireIdentity {
            owner_did: input.owner.clone(),
            trigger_id: input.trigger.clone(),
            source_collection: input.collection.clone(),
            source_doc_id: input.document.clone(),
            source_update_cid: input.update_cid.clone(),
        };
        let fire_key = identity.fire_key();
        let request_id = identity.request_id();
        let session_id = identity.session_id();
        let mut receipt = json!({
            "fire_key": fire_key,
            "trigger_id": input.trigger,
            "session_id": session_id,
            "task_id": "task",
            "source_collection": input.collection,
            "source_doc_id": input.document,
        });
        if input.receipt_cid_present {
            receipt["source_update_cid"] = json!(input.receipt_cid);
        }
        let valid_receipt = verified_task_fire(
            &receipt,
            &input.owner,
            &session_id,
            &request_id,
            &input.trigger,
        )
        .is_some();
        wire::ReceiptOutput {
            fire_key,
            request_id,
            session_id,
            outcome_id: identity.outcome_id(),
            valid_receipt,
        }
    });
}
