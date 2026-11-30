use std::collections::{BTreeMap, BTreeSet, VecDeque};

use anyhow::Result;
use gents_store::collection::Collection;
use gents_store::config_client::body_verification::{
    body_verification, ClosureDocument, MergeCheck, PlacementBodies,
};
use gents_store::config_client::ConfigApplyTxn;
use serde_json::Value;

use crate::references_of;

pub struct PlacementDocument {
    pub doc_id: String,
    pub head: String,
    pub value: Value,
}

pub type PlacementDocuments = BTreeMap<(Collection, String), PlacementDocument>;

/// The Agent document and every document its configuration selects, the
/// Agent first. Another Agent a target names is a body of its own and is not
/// followed.
fn closure<'a>(
    documents: &'a PlacementDocuments,
    owner: &str,
    agent_did: &str,
) -> Result<Vec<(Collection, Option<&'a PlacementDocument>)>> {
    let mut closure = Vec::new();
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::from([(Collection::Agent, agent_did.to_owned())]);
    while let Some((collection, id)) = queue.pop_front() {
        if !seen.insert((collection, id.clone())) {
            continue;
        }
        let document = documents.get(&(collection, id));
        if let Some(document) = document {
            queue.extend(
                references_of(collection, &document.value, owner)?
                    .into_iter()
                    .filter(|reference| reference.collection != Collection::Agent)
                    .map(|reference| (reference.collection, reference.id)),
            );
        }
        closure.push((collection, document));
    }
    Ok(closure)
}

/// Whether the body of each of `owner`'s Agents is authorized, by Agent
/// `_docID`. `snapshot` carries the rows and heads read in `txn`. A
/// document that cannot be read counts as absent and a registration the
/// provider does not answer as not registered: the body waits.
pub async fn placement_bodies(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    agents: &[(String, String)],
    snapshot: &PlacementDocuments,
) -> Result<PlacementBodies> {
    let check = txn.merge_check();
    let issuer_home = txn.home_policy().unwrap_or_default();
    let reads_closure = matches!(&check, MergeCheck::Strict { home } if home == issuer_home);
    let mut registered = BTreeMap::new();
    let mut bodies = PlacementBodies::new();
    for (agent_did, agent_doc) in agents {
        let mut documents = Vec::new();
        if reads_closure {
            let closure = closure(snapshot, owner, agent_did).unwrap_or_else(|error| {
                tracing::warn!(agent_did, %error, "a body document was not read; the body waits");
                vec![(Collection::Agent, None)]
            });
            for (collection, document) in closure {
                let Some(document) = document else {
                    documents.push(ClosureDocument {
                        present: false,
                        registered: false,
                        head: String::new(),
                    });
                    continue;
                };
                let key = (collection, document.doc_id.clone());
                let is_registered = match registered.get(&key) {
                    Some(known) => *known,
                    None => {
                        let read = txn
                            .document_registered(issuer_home, collection, &document.doc_id)
                            .await
                            .unwrap_or_else(|error| {
                                tracing::warn!(
                                    collection = collection.graphql_type(),
                                    doc_id = document.doc_id,
                                    %error,
                                    "registration read was not answered; the body waits"
                                );
                                false
                            });
                        registered.insert(key, read);
                        read
                    }
                };
                documents.push(ClosureDocument {
                    present: true,
                    registered: is_registered,
                    head: document.head.clone(),
                });
            }
        }
        bodies.insert(
            agent_doc.clone(),
            body_verification(&check, issuer_home, &documents),
        );
    }
    Ok(bodies)
}
