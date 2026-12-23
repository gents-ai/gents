/// An access policy the runtime adds to every home it opens. The bundled SDL
/// names one by its [`BuiltInPolicy::placeholder`], never by its ID: a home's
/// [`HomePolicyIds`] fills the IDs in when the schema is loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltInPolicy {
    Household,
    Mailbox,
    ClientJournal,
    ToolFileChange,
}

impl BuiltInPolicy {
    /// In the order a home adds them.
    pub const ALL: [Self; 4] = [
        Self::Household,
        Self::Mailbox,
        Self::ClientJournal,
        Self::ToolFileChange,
    ];

    pub const fn definition(self) -> &'static str {
        match self {
            Self::Household => crate::AGENT_OWNERSHIP_POLICY,
            Self::Mailbox => crate::MAILBOX_POLICY,
            Self::ClientJournal => crate::CLIENT_JOURNAL_POLICY,
            Self::ToolFileChange => crate::TOOL_FILE_CHANGE_POLICY,
        }
    }

    /// The `@policy(id:)` value the bundled SDL carries in place of the ID.
    pub const fn placeholder(self) -> &'static str {
        match self {
            Self::Household => "$household",
            Self::Mailbox => "$mailbox",
            Self::ClientJournal => "$client_journal",
            Self::ToolFileChange => "$tool_file_change",
        }
    }
}

/// The governance root of every Gents collection that binds a relation
/// field to its policy (`@governed(root:)`): the binding is admitted only in
/// a governed collection, and the root is part of the collection's identity,
/// so every home names the same one.
const GOVERNANCE_ROOT: &str = "gents";

/// The relation field a transport v2 document names its publisher's Node by,
/// bound to the policy's `parent`; DefraDB keeps the Node's document ID in
/// [`PUBLISHER_NODE_ID_FIELD`].
const PUBLISHER_NODE_FIELD: &str = "publisher_node";
pub const PUBLISHER_NODE_ID_FIELD: &str = "_publisher_nodeID";

/// The ID of each built-in policy in one home. Every reader of a built-in
/// policy's ID, and every load of the bundled SDL, takes it from here.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HomePolicyIds {
    household: &'static str,
    mailbox: &'static str,
    client_journal: &'static str,
    tool_file_change: &'static str,
    transport_v2: bool,
}

impl HomePolicyIds {
    /// The IDs of a home on the node's own store
    /// (`DocumentAcpChoice.PolicyIds.counter`): each policy is added under
    /// counter 0, so every such home holds the same IDs.
    pub fn node_store() -> &'static Self {
        const NODE_STORE: HomePolicyIds = HomePolicyIds {
            household: "a73a4f6a6a88858c469ef4f8c85ab78288bf9751a5544b6c4d697085ca51263c",
            mailbox: "3280e28893c64e447bd5aaaaa93985ba5694380b7ed482c007dd9e448a4a8f30",
            client_journal: "0db680be49781d06d5793ca0eecc8fad2b1a5d05467c535325ddeb148f679b9c",
            tool_file_change: "2e14bb0746cf90a5e955db6b9bb5d9098f6aa0776849c8bcb68db4dd1e67ea82",
            transport_v2: false,
        };
        &NODE_STORE
    }

    /// The IDs of a home on an embedded Vera node
    /// (`DocumentAcpChoice.PolicyIds.seeded`): the policies its deployment is
    /// seeded with, under one creator and a fixed nonce each, so every such
    /// home holds the same IDs. gents-store checks them against the seeds.
    pub fn embedded_vera() -> &'static Self {
        const EMBEDDED_VERA: HomePolicyIds = HomePolicyIds {
            household: "00fc36da28b05649f32d3b308e5b14f0aa629e761016be493a93951c15de5d4a",
            mailbox: "c3295233740bf8da413b07d4e871eac571f0441d02804e00fba45133364fd01e",
            client_journal: "892a0e58078046d272f53661a1d1ec4091d13948122b4dc82a14eeddb3955618",
            tool_file_change: "da40747a0af6694036fad9782e338525e2ad60b41e1eebd234c22916c2beff53",
            transport_v2: false,
        };
        &EMBEDDED_VERA
    }

    pub fn embedded_vera_transport_v2() -> &'static Self {
        static V2: HomePolicyIds = HomePolicyIds {
            household: "c3131f0081d87463366e22f6cee977cd09d1fba6129628481235da527a9fcd4d",
            mailbox: "c3295233740bf8da413b07d4e871eac571f0441d02804e00fba45133364fd01e",
            client_journal: "892a0e58078046d272f53661a1d1ec4091d13948122b4dc82a14eeddb3955618",
            tool_file_change: "da40747a0af6694036fad9782e338525e2ad60b41e1eebd234c22916c2beff53",
            transport_v2: true,
        };
        &V2
    }

    pub fn id(&self, policy: BuiltInPolicy) -> &str {
        match policy {
            BuiltInPolicy::Household => self.household,
            BuiltInPolicy::Mailbox => self.mailbox,
            BuiltInPolicy::ClientJournal => self.client_journal,
            BuiltInPolicy::ToolFileChange => self.tool_file_change,
        }
    }

    /// `sdl` with each built-in policy's placeholder replaced by this home's
    /// ID. Any other policy ID is left as written.
    pub fn render(&self, sdl: &str) -> String {
        let mut rendered = sdl.to_owned();
        if self.transport_v2 {
            // Device admission binds the account-signed Node to its original device.
            rendered = rendered.replace(
                "@policy(id: \"$household\", resource: \"nodes\") {\n    node_did: String @index(unique: true)",
                "@policy(id: \"$household\", resource: \"nodes\") {\n    node_did: String @index(unique: true) @immutable",
            );
            for resource in ["discovery", "scoped_discovery", "enrollment_records"] {
                let before =
                    format!("@policy(id: \"$household\", resource: \"{resource}\") @branchable {{");
                let after = format!(
                    "@governed(root: \"{GOVERNANCE_ROOT}\") {before}\n    {PUBLISHER_NODE_FIELD}: Node @immutable @policy(relation: \"parent\")"
                );
                rendered = rendered.replace(&before, &after);
            }
        }
        for policy in BuiltInPolicy::ALL {
            rendered = rendered.replace(
                &format!("id: \"{}\"", policy.placeholder()),
                &format!("id: \"{}\"", self.id(policy)),
            );
        }
        rendered
    }
}

#[cfg(test)]
mod tests {
    use super::{BuiltInPolicy, HomePolicyIds};

    #[test]
    fn transport_v2_selects_parent_gates_without_changing_legacy_sdl() {
        let legacy = HomePolicyIds::embedded_vera();
        let v2 = HomePolicyIds::embedded_vera_transport_v2();
        assert_ne!(
            legacy.id(BuiltInPolicy::Household),
            v2.id(BuiltInPolicy::Household)
        );
        let mut gated = 0;
        for (path, sdl) in bundled_sdl() {
            let v2_sdl = v2.render(&sdl);
            let old_sdl = legacy.render(&sdl);
            let transport = ["discovery", "scoped_discovery", "enrollment_records"]
                .iter()
                .any(|resource| sdl.contains(&format!("resource: \"{resource}\") @branchable {{")));
            gated += usize::from(transport);
            let binding = "publisher_node: Node @immutable @policy(relation: \"parent\")";
            assert_eq!(v2_sdl.contains(binding), transport, "{}", path.display());
            assert!(!old_sdl.contains(binding), "{}", path.display());
            assert_eq!(
                v2_sdl.contains("@governed(root: \"gents\")"),
                transport || sdl.contains("@governed(root: \"gents\")"),
                "{}",
                path.display()
            );
        }
        assert_eq!(gated, 10);
    }

    #[test]
    fn shared_node_registration_keeps_its_device_identity() {
        let node = include_str!("../schemas/agent/node.graphql");
        let shared = HomePolicyIds::embedded_vera_transport_v2().render(node);
        let original = HomePolicyIds::embedded_vera().render(node);
        assert_eq!(
            HomePolicyIds::embedded_vera_transport_v2().render(&shared),
            shared
        );
        assert!(shared.contains("node_did: String @index(unique: true) @immutable"));
        assert!(!original.contains("@immutable"));
        let foreign = node.replace("$household", "other-policy");
        assert_eq!(
            HomePolicyIds::embedded_vera_transport_v2().render(&foreign),
            foreign
        );
    }

    /// Every SDL file the build script bundles, as written.
    fn bundled_sdl() -> Vec<(std::path::PathBuf, String)> {
        let manifest = std::path::PathBuf::from(
            std::env::var_os("CARGO_MANIFEST_DIR").expect("runtime CARGO_MANIFEST_DIR"),
        );
        let mut files = Vec::new();
        for dir in [
            "schemas/agent",
            "../gents-protocol/schemas/inference",
            "../gents-protocol/schemas/services",
        ] {
            for entry in std::fs::read_dir(manifest.join(dir)).unwrap() {
                let path = entry.unwrap().path();
                if path.extension().is_some_and(|ext| ext == "graphql") {
                    let sdl = std::fs::read_to_string(&path).unwrap();
                    files.push((path, sdl));
                }
            }
        }
        assert!(!files.is_empty());
        files
    }

    #[test]
    fn every_placeholder_in_the_bundle_is_rendered_and_nothing_else_changes() {
        for (ids, (path, sdl)) in id_sets()
            .into_iter()
            .flat_map(|ids| bundled_sdl().into_iter().map(move |file| (ids, file)))
        {
            let rendered = ids.render(&sdl);
            assert!(!rendered.contains("id: \"$"), "{}", path.display());
            let mut restored = rendered.clone();
            for policy in BuiltInPolicy::ALL {
                restored = restored.replace(
                    &format!("id: \"{}\"", ids.id(policy)),
                    &format!("id: \"{}\"", policy.placeholder()),
                );
            }
            assert_eq!(restored, sdl, "{}", path.display());
        }
    }

    #[test]
    fn the_bundle_names_no_built_in_policy_by_its_id() {
        for ids in id_sets() {
            for (path, sdl) in bundled_sdl() {
                for policy in BuiltInPolicy::ALL {
                    assert!(!sdl.contains(ids.id(policy)), "{}", path.display());
                }
            }
        }
    }

    fn id_sets() -> [&'static HomePolicyIds; 2] {
        [HomePolicyIds::node_store(), HomePolicyIds::embedded_vera()]
    }

    #[test]
    fn the_two_id_sets_share_no_id() {
        for policy in BuiltInPolicy::ALL {
            for other in BuiltInPolicy::ALL {
                assert_ne!(
                    HomePolicyIds::node_store().id(policy),
                    HomePolicyIds::embedded_vera().id(other)
                );
            }
        }
    }
}
