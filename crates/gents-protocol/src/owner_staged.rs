use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::enrollment::{
    canonical_domain_payload, signed_command_staleness, SignedCommandStaleness,
};
use crate::pairing_reader::{PairingObservation, PairingReadReason};

/// The runtime route that decides a client's owner-staged relationship change
/// (Lean `Identity.OwnerStaged.overHttp`).
pub const OWNER_STAGED_PATH: &str = "/config/owner-staged";
/// The runtime route that seeds a Node-scoped runtime-owned `EventSourceCursor`
/// for a configuring client (Lean `Identity.OwnerStaged.seedCursorDecision`).
pub const EVENT_CURSOR_SEED_PATH: &str = "/config/event-cursor/seed";
pub const OWNER_STAGED_COMMAND_VERSION: u8 = 1;
const OWNER_STAGED_SIGNATURE_DOMAIN: &str = "gents-owner-staged-command-v1";
const EVENT_CURSOR_SEED_SIGNATURE_DOMAIN: &str = "gents-event-cursor-seed-command-v1";

/// The owner-managed relations a client may ask the runtime to stage
/// (Lean `Identity.OwnerStaged`, one per modeled path). Each names a fixed
/// collection and relation, so the route cannot be asked to change any other
/// relation of a runtime-owned document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum OwnerStagedChange {
    /// `writer` of an EventSourceCursor rebound to a selected Agent.
    EventCursorWriter {
        cursor_doc_id: String,
        agent_did: String,
    },
    /// `reader` of a RepositoryPlacement for a declared reader.
    PlacementReader {
        placement_doc_id: String,
        reader_did: String,
    },
    /// `workspace_selected_by` of an Agent, held by a Callback's readers.
    WorkspaceSelection {
        agent_doc_id: String,
        callback_doc_id: String,
    },
    /// `reader` of selected configuration granted to the Agent it selects.
    ConfigurationReader {
        configuration: SelectedConfiguration,
        doc_id: String,
        agent_did: String,
    },
    /// A pairing observation's reader for one reason.
    PairingReader {
        observation: PairingObservation,
        doc_id: String,
        reason: PairingReadReason,
        reader_did: String,
    },
}

/// The configuration an Agent is granted `reader` of because it selects that
/// Agent (Lean `Identity.OwnerStaged.readerAuthority`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectedConfiguration {
    Trigger,
    EventSource,
    Callback,
    CallbackBinding,
    CallbackModule,
}

impl SelectedConfiguration {
    pub fn collection(self) -> &'static str {
        match self {
            Self::Trigger => "Trigger",
            Self::EventSource => "EventSource",
            Self::Callback => "Callback",
            Self::CallbackBinding => "CallbackBinding",
            Self::CallbackModule => "CallbackModule",
        }
    }
}

impl OwnerStagedChange {
    fn kind(&self) -> &'static str {
        match self {
            Self::EventCursorWriter { .. } => "event_cursor_writer",
            Self::PlacementReader { .. } => "placement_reader",
            Self::WorkspaceSelection { .. } => "workspace_selection",
            Self::ConfigurationReader { .. } => "configuration_reader",
            Self::PairingReader { .. } => "pairing_reader",
        }
    }

    /// Every field the runtime decides on, in signing order.
    fn fields(&self) -> Vec<(&'static str, &str)> {
        match self {
            Self::EventCursorWriter {
                cursor_doc_id,
                agent_did,
            } => vec![("cursor_doc_id", cursor_doc_id), ("agent_did", agent_did)],
            Self::PlacementReader {
                placement_doc_id,
                reader_did,
            } => vec![
                ("placement_doc_id", placement_doc_id),
                ("reader_did", reader_did),
            ],
            Self::WorkspaceSelection {
                agent_doc_id,
                callback_doc_id,
            } => vec![
                ("agent_doc_id", agent_doc_id),
                ("callback_doc_id", callback_doc_id),
            ],
            Self::ConfigurationReader {
                configuration,
                doc_id,
                agent_did,
            } => vec![
                ("configuration", configuration.collection()),
                ("doc_id", doc_id),
                ("agent_did", agent_did),
            ],
            Self::PairingReader {
                observation,
                doc_id,
                reason,
                reader_did,
            } => vec![
                ("observation", observation.collection()),
                ("doc_id", doc_id),
                ("reason", reason.as_str()),
                ("reader_did", reader_did),
            ],
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum OwnerStagedCommandError {
    #[error("unsupported owner-staged command version")]
    UnsupportedVersion,
    #[error("owner-staged command field {name} is empty, padded or has control characters")]
    InvalidField { name: &'static str },
    #[error("invalid owner-staged command signature length")]
    SignatureLength,
    #[error(transparent)]
    ParseTimestamp(#[from] chrono::ParseError),
    #[error("owner-staged command is issued in the future")]
    FutureTimestamp,
    #[error("owner-staged command expired")]
    ExpiredTimestamp,
}

/// A client's signed request that the runtime grant or revoke one
/// owner-staged relation. The runtime acts on it only for the signer it
/// authenticated and decides it exactly as that signer's embedded request
/// would be decided. `audience` is the endpoint authority the client
/// addressed (`host[:port]`, as its bearer's audience), so a command is
/// refused by any other endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerStagedCommand {
    pub version: u8,
    pub audience: String,
    pub change: OwnerStagedChange,
    pub grant: bool,
    pub signer_did: String,
    pub issued_at: String,
    pub nonce: String,
    pub sig: Vec<u8>,
}

impl OwnerStagedCommand {
    pub fn signing_payload(&self) -> Vec<u8> {
        let version = self.version.to_string();
        let mut fields = vec![version.as_str(), &self.audience, self.change.kind()];
        fields.extend(self.change.fields().into_iter().map(|(_, value)| value));
        fields.extend([
            if self.grant { "grant" } else { "revoke" },
            &self.signer_did,
            &self.issued_at,
            &self.nonce,
        ]);
        canonical_domain_payload(OWNER_STAGED_SIGNATURE_DOMAIN, fields)
    }

    pub fn validate_at(&self, now: DateTime<Utc>) -> Result<(), OwnerStagedCommandError> {
        if self.version != OWNER_STAGED_COMMAND_VERSION {
            return Err(OwnerStagedCommandError::UnsupportedVersion);
        }
        let mut fields = vec![
            ("audience", self.audience.as_str()),
            ("signer_did", self.signer_did.as_str()),
            ("issued_at", self.issued_at.as_str()),
            ("nonce", self.nonce.as_str()),
        ];
        fields.extend(self.change.fields());
        for (name, value) in fields {
            if value.is_empty() || value != value.trim() || value.chars().any(char::is_control) {
                return Err(OwnerStagedCommandError::InvalidField { name });
            }
        }
        if self.sig.len() != 64 {
            return Err(OwnerStagedCommandError::SignatureLength);
        }
        let issued = DateTime::parse_from_rfc3339(&self.issued_at)?.with_timezone(&Utc);
        match signed_command_staleness(issued, now) {
            Some(SignedCommandStaleness::FromFuture) => {
                Err(OwnerStagedCommandError::FutureTimestamp)
            }
            Some(SignedCommandStaleness::Expired) => Err(OwnerStagedCommandError::ExpiredTimestamp),
            None => Ok(()),
        }
    }
}

/// Why the runtime refused an authenticated command
/// (Lean `Identity.OwnerStaged.Outcome`). A denied response is the same for
/// every document, so it reveals neither existence nor owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OwnerStagedRefusal {
    Denied,
    Unmanaged,
    /// The grant names a target its operation does not admit.
    OutOfKind,
}

/// Request to seed one Node-scoped runtime-owned `EventSourceCursor`
/// (Lean `Identity.OwnerStaged.seedCursorDecision`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedEventCursorRequest {
    pub owner_did: String,
    pub consumer: crate::event_delivery::EventConsumer,
    pub source_collection: String,
    pub after: String,
    pub writer_agent_did: String,
}

impl SeedEventCursorRequest {
    pub fn consumer_kind(&self) -> &'static str {
        match &self.consumer {
            crate::event_delivery::EventConsumer::Trigger { .. } => "trigger",
            crate::event_delivery::EventConsumer::CallbackBinding { .. } => "callback_binding",
        }
    }

    pub fn consumer_id(&self) -> &str {
        match &self.consumer {
            crate::event_delivery::EventConsumer::Trigger { trigger_id } => trigger_id,
            crate::event_delivery::EventConsumer::CallbackBinding { binding_id } => binding_id,
        }
    }

    pub fn is_tenant_scoped(&self) -> bool {
        let (tenant_id, _) =
            crate::trigger_delivery::split_scoped_automation_key(self.consumer_id());
        !tenant_id.is_empty()
    }

    pub fn cursor_key(&self) -> String {
        match &self.consumer {
            crate::event_delivery::EventConsumer::Trigger { trigger_id } => {
                crate::trigger_delivery::durable_fire_key(
                    "arrival-cursor",
                    &[&self.owner_did, trigger_id, &self.source_collection],
                )
            }
            crate::event_delivery::EventConsumer::CallbackBinding { binding_id } => {
                crate::trigger_delivery::durable_fire_key(
                    "callback-arrival-cursor",
                    &[&self.owner_did, binding_id, &self.source_collection],
                )
            }
        }
    }

    pub fn fields(&self) -> [(&'static str, &str); 6] {
        [
            ("owner_did", self.owner_did.as_str()),
            ("consumer_kind", self.consumer_kind()),
            ("consumer_id", self.consumer_id()),
            ("source_collection", self.source_collection.as_str()),
            ("after", self.after.as_str()),
            ("writer_agent_did", self.writer_agent_did.as_str()),
        ]
    }
}

/// A client's signed request that the runtime seed one Node-scoped
/// `EventSourceCursor` owned by the runtime
/// (Lean `Identity.OwnerStaged.seedCursorDecision`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedEventCursorCommand {
    pub version: u8,
    pub audience: String,
    pub seed: SeedEventCursorRequest,
    pub signer_did: String,
    pub issued_at: String,
    pub nonce: String,
    pub sig: Vec<u8>,
}

impl SeedEventCursorCommand {
    pub fn signing_payload(&self) -> Vec<u8> {
        let version = self.version.to_string();
        let mut fields = vec![version.as_str(), &self.audience];
        fields.extend(self.seed.fields().into_iter().map(|(_, value)| value));
        fields.extend([
            self.signer_did.as_str(),
            self.issued_at.as_str(),
            self.nonce.as_str(),
        ]);
        canonical_domain_payload(EVENT_CURSOR_SEED_SIGNATURE_DOMAIN, fields)
    }

    pub fn validate_at(&self, now: DateTime<Utc>) -> Result<(), OwnerStagedCommandError> {
        if self.version != OWNER_STAGED_COMMAND_VERSION {
            return Err(OwnerStagedCommandError::UnsupportedVersion);
        }
        let mut fields = vec![
            ("audience", self.audience.as_str()),
            ("signer_did", self.signer_did.as_str()),
            ("issued_at", self.issued_at.as_str()),
            ("nonce", self.nonce.as_str()),
        ];
        fields.extend(self.seed.fields());
        for (name, value) in fields {
            if value.is_empty() || value != value.trim() || value.chars().any(char::is_control) {
                return Err(OwnerStagedCommandError::InvalidField { name });
            }
        }
        if self.seed.after.parse::<u64>().is_err() {
            return Err(OwnerStagedCommandError::InvalidField { name: "after" });
        }
        if self.seed.is_tenant_scoped() {
            return Err(OwnerStagedCommandError::InvalidField {
                name: "consumer_id",
            });
        }
        if self.sig.len() != 64 {
            return Err(OwnerStagedCommandError::SignatureLength);
        }
        let issued = DateTime::parse_from_rfc3339(&self.issued_at)?.with_timezone(&Utc);
        match signed_command_staleness(issued, now) {
            Some(SignedCommandStaleness::FromFuture) => {
                Err(OwnerStagedCommandError::FutureTimestamp)
            }
            Some(SignedCommandStaleness::Expired) => Err(OwnerStagedCommandError::ExpiredTimestamp),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn owner_staged_signatures_bind_every_decided_field() {
        let now = Utc::now();
        let command = |change| OwnerStagedCommand {
            version: OWNER_STAGED_COMMAND_VERSION,
            audience: "127.0.0.1:9181".into(),
            change,
            grant: true,
            signer_did: "did:key:signer".into(),
            issued_at: now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            nonce: "nonce".into(),
            sig: vec![0; 64],
        };
        let pairing = command(OwnerStagedChange::PairingReader {
            observation: PairingObservation::Desired,
            doc_id: "bae-doc".into(),
            reason: PairingReadReason::RouteAdmission,
            reader_did: "did:key:reader".into(),
        });
        pairing.validate_at(now).unwrap();
        let payload = pairing.signing_payload();
        let changes: [fn(&mut OwnerStagedCommand); 8] = [
            |c| c.audience.push('x'),
            |c| {
                if let OwnerStagedChange::PairingReader { observation, .. } = &mut c.change {
                    *observation = PairingObservation::Applied;
                }
            },
            |c| {
                if let OwnerStagedChange::PairingReader { doc_id, .. } = &mut c.change {
                    doc_id.push('x');
                }
            },
            |c| {
                if let OwnerStagedChange::PairingReader { reason, .. } = &mut c.change {
                    *reason = PairingReadReason::ToolView;
                }
            },
            |c| {
                if let OwnerStagedChange::PairingReader { reader_did, .. } = &mut c.change {
                    reader_did.push('x');
                }
            },
            |c| c.grant = false,
            |c| c.signer_did.push('x'),
            |c| c.nonce.push('x'),
        ];
        for change in changes {
            let mut changed = pairing.clone();
            change(&mut changed);
            assert_ne!(changed.signing_payload(), payload);
        }
        // The same identifiers under another path sign differently.
        let placement = command(OwnerStagedChange::PlacementReader {
            placement_doc_id: "bae-doc".into(),
            reader_did: "did:key:reader".into(),
        });
        let cursor = command(OwnerStagedChange::EventCursorWriter {
            cursor_doc_id: "bae-doc".into(),
            agent_did: "did:key:reader".into(),
        });
        assert_ne!(placement.signing_payload(), cursor.signing_payload());
        let empty = command(OwnerStagedChange::WorkspaceSelection {
            agent_doc_id: "bae-agent".into(),
            callback_doc_id: String::new(),
        });
        assert!(matches!(
            empty.validate_at(now),
            Err(OwnerStagedCommandError::InvalidField {
                name: "callback_doc_id"
            })
        ));
        assert!(pairing.validate_at(now + Duration::seconds(61)).is_err());
        assert!(pairing.validate_at(now - Duration::seconds(6)).is_err());

        let seed = SeedEventCursorCommand {
            version: OWNER_STAGED_COMMAND_VERSION,
            audience: "127.0.0.1:9181".into(),
            seed: SeedEventCursorRequest {
                owner_did: "did:key:node".into(),
                consumer: crate::event_delivery::EventConsumer::Trigger {
                    trigger_id: "trig".into(),
                },
                source_collection: "WorkItem".into(),
                after: "0".into(),
                writer_agent_did: "did:key:agent".into(),
            },
            signer_did: "did:key:signer".into(),
            issued_at: now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            nonce: "nonce-seed".into(),
            sig: vec![0; 64],
        };
        seed.validate_at(now).unwrap();
        let seed_payload = seed.signing_payload();
        let seed_changes: [fn(&mut SeedEventCursorCommand); 8] = [
            |c| c.audience.push('x'),
            |c| c.seed.owner_did.push('x'),
            |c| {
                c.seed.consumer = crate::event_delivery::EventConsumer::CallbackBinding {
                    binding_id: "trig".into(),
                };
            },
            |c| c.seed.source_collection.push('x'),
            |c| c.seed.after = "1".into(),
            |c| c.seed.writer_agent_did.push('x'),
            |c| c.signer_did.push('x'),
            |c| c.nonce.push('x'),
        ];
        for change in seed_changes {
            let mut changed = seed.clone();
            change(&mut changed);
            assert_ne!(changed.signing_payload(), seed_payload);
        }
        let mut tenant_seed = seed.clone();
        tenant_seed.seed.consumer = crate::event_delivery::EventConsumer::Trigger {
            trigger_id: crate::trigger_delivery::scoped_automation_key("tenant-a", "trig"),
        };
        assert!(matches!(
            tenant_seed.validate_at(now),
            Err(OwnerStagedCommandError::InvalidField {
                name: "consumer_id"
            })
        ));
        let mut bad_after = seed;
        bad_after.seed.after = "not-a-pos".into();
        assert!(matches!(
            bad_after.validate_at(now),
            Err(OwnerStagedCommandError::InvalidField { name: "after" })
        ));
    }
}
