use super::support::{named_exceptions, package_name, repo_root, toml_file, Workspace};
use std::collections::{BTreeMap, BTreeSet};

const WATCHED_CRYPTO_CRATES: &[&str] = &[
    "aead",
    "aes",
    "aes-gcm",
    "aes-kw",
    "aws-lc-rs",
    "aws-lc-sys",
    "base64",
    "block-buffer",
    "cipher",
    "crypto-common",
    "ctr",
    "curve25519-dalek",
    "digest",
    "ecdsa",
    "ed25519",
    "ed25519-dalek",
    "elliptic-curve",
    "ghash",
    "hkdf",
    "hmac",
    "k256",
    "p256",
    "polyval",
    "sha1",
    "sha2",
    "sha3",
    "signature",
    "universal-hash",
    "x25519-dalek",
];

const CRYPTO_DUPLICATES: &[(&str, usize, &str)] = &[
    (
        "base64",
        4,
        "spm_precompiled (0.13), swift-rs (0.21), async-graphql/hyper-util/oxc/reqwest (0.22), gents/defradb.rs/afterburner (0.23)",
    ),
    (
        "block-buffer",
        2,
        "digest 0.10 pulls block-buffer 0.10 while digest 0.11 and cipher 0.5 use block-buffer 0.12",
    ),
    (
        "crypto-common",
        2,
        "digest 0.10 pulls crypto-common 0.1 while digest 0.11 / cipher 0.5 use 0.2",
    ),
    (
        "digest",
        3,
        "ark-serialize 0.3 pulls digest 0.9, rsa/sha2 0.10 pull digest 0.10, defradb.rs/vera use digest 0.11",
    ),
    (
        "ecdsa",
        2,
        "alloy-primitives / k256 0.13 pull ecdsa 0.16 while defradb.rs/vera use ecdsa 0.17",
    ),
    (
        "elliptic-curve",
        2,
        "alloy-primitives / k256 0.13 pull elliptic-curve 0.13 while defradb.rs/vera use 0.14",
    ),
    (
        "hmac",
        2,
        "vera-node -> alloy-primitives -> k256 0.13 -> rfc6979 0.4 pulls hmac 0.12 while gents / defradb.rs / hpke use hmac 0.13",
    ),
    (
        "k256",
        2,
        "vera-node -> alloy-primitives pulls k256 0.13 while defradb.rs/vera-crypto use k256 0.14",
    ),
    (
        "sha1",
        2,
        "defra-pinc / soketto / tungstenite 0.26 pull sha1 0.10 while multihash / oxc / tungstenite 0.30 use sha1 0.11",
    ),
    (
        "sha2",
        2,
        "afterburner / cranelift-codegen / wasmtime / sourcenetwork-acp pull sha2 0.10 while gents / defradb.rs / vera use sha2 0.11",
    ),
    (
        "sha3",
        2,
        "alloy/commonware/multihash (0.11), hpke/ml-kem/x-wing (0.12)",
    ),
    (
        "signature",
        2,
        "ecdsa 0.16 / rsa 0.9 pull signature 2 while defradb.rs/vera use signature 3",
    ),
];

const WATCHED_WASMTIME_CRATES: &[&str] = &[
    "wasmtime",
    "cranelift-codegen",
    "wasmparser",
    "wasm-encoder",
    "wasmprinter",
];

const WASMTIME_DUPLICATES: &[(&str, usize, &str)] = &[];

const RING_LOCK_CALLERS: &[(&str, usize, &str)] = &[
    (
        "quinn-proto",
        1,
        "reqwest 0.13 lists optional quinn -> quinn-proto whose default features include rustls-ring (uncompiled; http3 is disabled)",
    ),
    (
        "rustls",
        1,
        "afterburner-node-compat enables ureq default rustls/_ring",
    ),
    (
        "rustls-webpki",
        1,
        "rustls/ring enables rustls-webpki/ring via afterburner-node-compat and ureq",
    ),
];

const RUSTLS_CRATES: &[&str] = &["rustls", "rustls-webpki", "futures-rustls", "tokio-rustls"];
const FORBIDDEN_RUSTLS_FEATURES: &[&str] = &["ring"];

fn lock_packages(lock: &toml::Table) -> &[toml::Value] {
    lock.get("package")
        .and_then(toml::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn duplicate_version_counts(lock: &toml::Table, watched: &[&str]) -> BTreeMap<String, usize> {
    let mut versions: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for package in lock_packages(lock) {
        let Some(name) = package.get("name").and_then(toml::Value::as_str) else {
            continue;
        };
        if !watched.contains(&name) {
            continue;
        }
        let Some(version) = package.get("version").and_then(toml::Value::as_str) else {
            continue;
        };
        versions
            .entry(name.to_owned())
            .or_default()
            .insert(version.to_owned());
    }
    versions
        .into_iter()
        .filter_map(|(name, set)| (set.len() > 1).then_some((name, set.len())))
        .collect()
}

fn ring_lock_callers(lock: &toml::Table) -> BTreeMap<String, usize> {
    let packages = lock_packages(lock);
    let has_aws_lc = packages
        .iter()
        .any(|package| package.get("name").and_then(toml::Value::as_str) == Some("aws-lc-rs"));
    if !has_aws_lc {
        return BTreeMap::new();
    }
    let mut callers: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for package in packages {
        let Some(name) = package.get("name").and_then(toml::Value::as_str) else {
            continue;
        };
        if name == "ring" {
            continue;
        }
        let version = package
            .get("version")
            .and_then(toml::Value::as_str)
            .unwrap_or("");
        let depends_on_ring = package
            .get("dependencies")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(toml::Value::as_str)
            .any(|dep| dep.split_whitespace().next().unwrap_or("") == "ring");
        if depends_on_ring {
            callers
                .entry(name.to_owned())
                .or_default()
                .insert(version.to_owned());
        }
    }
    callers
        .into_iter()
        .map(|(name, versions)| (name, versions.len()))
        .collect()
}

fn workspace_ring_violations(workspace: &Workspace, root_manifest: &toml::Table) -> Vec<String> {
    let mut violations = Vec::new();
    let check =
        |owner: &str, entries: Vec<(String, String, Vec<String>, bool)>, out: &mut Vec<String>| {
            for (_, package, features, _) in entries {
                if package == "ring" {
                    out.push(format!(
                        "{owner}: declares {package}; use aws-lc-rs instead"
                    ));
                }
                if RUSTLS_CRATES.contains(&package.as_str()) {
                    for feature in features {
                        if FORBIDDEN_RUSTLS_FEATURES.contains(&feature.as_str()) {
                            out.push(format!(
                                "{owner}: enables {package}/{feature}; use aws-lc-rs instead"
                            ));
                        }
                    }
                }
            }
        };
    check(
        "Cargo.toml [workspace.dependencies]",
        workspace.entries(root_manifest, "workspace.dependencies"),
        &mut violations,
    );
    for (member, manifest) in workspace.members.values() {
        for kind in ["dependencies", "build-dependencies", "dev-dependencies"] {
            check(
                &format!("{member}/Cargo.toml [{kind}]"),
                workspace.entries(manifest, kind),
                &mut violations,
            );
        }
    }
    violations
}

#[test]
fn single_tls_crypto_provider() {
    let root = repo_root();
    let root_manifest = toml_file(&root.join("Cargo.toml"));
    let workspace = Workspace::load(&root);
    let manifest_violations = workspace_ring_violations(&workspace, &root_manifest);
    assert!(
        manifest_violations.is_empty(),
        "single_tls_crypto_provider manifest rule failed:\n{}",
        manifest_violations.join("\n")
    );
    let lock = toml_file(&root.join("Cargo.lock"));
    let callers = ring_lock_callers(&lock);
    named_exceptions(
        "single_tls_crypto_provider",
        RING_LOCK_CALLERS,
        &callers,
        "resolved package(s) pulling ring alongside aws-lc-rs",
        "unify TLS and crypto onto aws-lc-rs instead of pulling ring",
    );
}

fn sha2_version_is_modern(version: &str) -> bool {
    let trimmed = version.trim().trim_start_matches(['^', '~', '=']).trim();
    let mut parts = trimmed.split('.');
    let Some(major) = parts.next().and_then(|part| part.parse::<u64>().ok()) else {
        return false;
    };
    if major >= 1 {
        return true;
    }
    parts
        .next()
        .and_then(|part| part.parse::<u64>().ok())
        .is_some_and(|minor| minor >= 11)
}

fn workspace_sha2_violations(workspace: &Workspace, root_manifest: &toml::Table) -> Vec<String> {
    let mut violations = Vec::new();
    let check_table = |owner: &str,
                       table: &toml::Table,
                       allow_workspace: bool,
                       out: &mut Vec<String>| {
        for (key, spec) in table {
            if package_name(key, spec, &workspace.inherited) != "sha2" {
                continue;
            }
            let is_workspace = spec.get("workspace").and_then(toml::Value::as_bool) == Some(true);
            if allow_workspace && is_workspace {
                continue;
            }
            let version = spec
                .as_str()
                .or_else(|| spec.get("version").and_then(toml::Value::as_str));
            match version {
                Some(version) if sha2_version_is_modern(version) => {}
                Some(version) => out.push(format!(
                    "{owner}: pins sha2 to {version:?}; use sha2.workspace = true (>= 0.11)"
                )),
                None => out.push(format!(
                    "{owner}: declares sha2 without a modern version; use sha2.workspace = true (>= 0.11)"
                )),
            }
        }
    };
    if let Some(table) = root_manifest
        .get("workspace")
        .and_then(|ws| ws.get("dependencies"))
        .and_then(toml::Value::as_table)
    {
        check_table(
            "Cargo.toml [workspace.dependencies]",
            table,
            false,
            &mut violations,
        );
    }
    for (name, (member, manifest)) in &workspace.members {
        if name == "gents-workspace-hack" {
            continue;
        }
        for kind in ["dependencies", "build-dependencies", "dev-dependencies"] {
            if let Some(table) = manifest.get(kind).and_then(toml::Value::as_table) {
                check_table(
                    &format!("{member}/Cargo.toml [{kind}]"),
                    table,
                    true,
                    &mut violations,
                );
            }
            if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
                for (cfg, target) in targets {
                    if let Some(table) = target.get(kind).and_then(toml::Value::as_table) {
                        check_table(
                            &format!("{member}/Cargo.toml [target.{cfg}.{kind}]"),
                            table,
                            true,
                            &mut violations,
                        );
                    }
                }
            }
        }
    }
    violations
}

#[test]
fn workspace_sha2_stays_unified_on_0_11() {
    let root = repo_root();
    let root_manifest = toml_file(&root.join("Cargo.toml"));
    let workspace = Workspace::load(&root);
    let violations = workspace_sha2_violations(&workspace, &root_manifest);
    assert!(
        violations.is_empty(),
        "workspace_sha2_stays_unified_on_0_11 failed:\n{}",
        violations.join("\n")
    );
}

#[test]
fn crypto_major_versions_only_shrink() {
    let lock = toml_file(&repo_root().join("Cargo.lock"));
    let actual = duplicate_version_counts(&lock, WATCHED_CRYPTO_CRATES);
    named_exceptions(
        "crypto_major_versions_only_shrink",
        CRYPTO_DUPLICATES,
        &actual,
        "resolved versions in Cargo.lock",
        "update shared crypto crates through the stack instead of pinning a second major version",
    );
}

#[test]
fn wasmtime_and_cranelift_duplicates_only_shrink() {
    let lock = toml_file(&repo_root().join("Cargo.lock"));
    let actual = duplicate_version_counts(&lock, WATCHED_WASMTIME_CRATES);
    named_exceptions(
        "wasmtime_and_cranelift_duplicates_only_shrink",
        WASMTIME_DUPLICATES,
        &actual,
        "resolved versions in Cargo.lock",
        "align wasmtime and cranelift versions across afterburner, defradb.rs and gents",
    );
}

#[test]
fn dependency_hygiene_fences_flag_dual_tls_and_duplicate_majors() {
    let dual_lock: toml::Table = r#"
        [[package]]
        name = "ring"
        version = "0.17.14"

        [[package]]
        name = "aws-lc-rs"
        version = "1.18.2"
        dependencies = ["aws-lc-sys"]

        [[package]]
        name = "aws-lc-sys"
        version = "0.46.0"

        [[package]]
        name = "aws-lc-sys"
        version = "0.47.0"

        [[package]]
        name = "aws-lc-rs"
        version = "1.19.0"

        [[package]]
        name = "rogue-client"
        version = "0.1.0"
        dependencies = ["ring"]

        [[package]]
        name = "k256"
        version = "0.13.4"

        [[package]]
        name = "k256"
        version = "0.14.0"

        [[package]]
        name = "wasmtime"
        version = "49.0.4"
    "#
    .parse()
    .expect("parse synthetic lockfile");

    assert_eq!(
        ring_lock_callers(&dual_lock),
        BTreeMap::from([("rogue-client".to_owned(), 1)])
    );
    assert_eq!(
        duplicate_version_counts(&dual_lock, WATCHED_CRYPTO_CRATES),
        BTreeMap::from([
            ("aws-lc-rs".to_owned(), 2),
            ("aws-lc-sys".to_owned(), 2),
            ("k256".to_owned(), 2)
        ])
    );
    assert!(duplicate_version_counts(&dual_lock, WATCHED_WASMTIME_CRATES).is_empty());

    let root_manifest: toml::Table = r#"
        [workspace.dependencies]
        rustls = { version = "0.23", features = ["aws_lc_rs"] }
    "#
    .parse()
    .expect("parse synthetic root manifest");
    let bad_member: toml::Table = r#"
        [package]
        name = "example"
        [dependencies]
        ring = "0.17"
        futures-rustls = { version = "0.26", features = ["ring"] }
        rustls-webpki = { version = "0.103", features = ["ring"] }
    "#
    .parse()
    .expect("parse synthetic member manifest");
    let workspace = Workspace {
        inherited: toml::Table::new(),
        members: BTreeMap::from([(
            "example".to_owned(),
            ("crates/example".to_owned(), bad_member),
        )]),
    };
    let violations = workspace_ring_violations(&workspace, &root_manifest);
    assert_eq!(violations.len(), 3, "{violations:?}");

    let legacy_sha2_root: toml::Table = r#"
        [workspace.dependencies]
        sha2 = "0.10"
    "#
    .parse()
    .expect("parse synthetic sha2 root");
    let legacy_sha2_member: toml::Table = r#"
        [package]
        name = "example"
        [dependencies]
        sha2 = "0.10"
        [dev-dependencies]
        sha2_alias = { package = "sha2", version = "^0.10.9" }
    "#
    .parse()
    .expect("parse synthetic sha2 member");
    let modern_sha2_member: toml::Table = r#"
        [package]
        name = "modern"
        [dependencies]
        sha2 = { workspace = true }
    "#
    .parse()
    .expect("parse synthetic modern member");
    let hack_member: toml::Table = r#"
        [package]
        name = "gents-workspace-hack"
        [dependencies]
        sha2 = { version = "0.10" }
    "#
    .parse()
    .expect("parse synthetic hakari member");
    let sha2_workspace = Workspace {
        inherited: toml::Table::new(),
        members: BTreeMap::from([
            (
                "example".to_owned(),
                ("crates/example".to_owned(), legacy_sha2_member),
            ),
            (
                "modern".to_owned(),
                ("crates/modern".to_owned(), modern_sha2_member),
            ),
            (
                "gents-workspace-hack".to_owned(),
                ("crates/gents-workspace-hack".to_owned(), hack_member),
            ),
        ]),
    };
    let sha2_violations = workspace_sha2_violations(&sha2_workspace, &legacy_sha2_root);
    assert_eq!(sha2_violations.len(), 3, "{sha2_violations:?}");
}

const DESKTOP_TRANSITIVE_BANNED_CRATES: &[&str] = &[
    "afterburner",
    "axum",
    "clap",
    "cranelift-codegen",
    "defra-http",
    "defra-node",
    "defra-p2p-adapter",
    "defra-pinc",
    "defra-version",
    "gents",
    "gents-automation",
    "gents-client-ops",
    "gents-core-packs",
    "gents-host",
    "gents-pack",
    "gents-plugin-exec",
    "gents-toolcalls",
    "gents-tools",
    "keyring",
    "libdeflater",
    "libz-ng-sys",
    "opentelemetry",
    "opentelemetry-http",
    "opentelemetry-otlp",
    "opentelemetry_sdk",
    "oxc_parser",
    "ring",
    "rustls-platform-verifier",
    "tracing-opentelemetry",
    "ureq",
    "wasmtime",
    "zstd",
    "zstd-safe",
    "zstd-sys",
];

// Direct workspace-manifest bans additionally exclude `p2p`, `serde_yaml`, and
// `workers`, which upstream `defradb.rs` (`edge`/`db`/`acp`) still pulls transitively.
const DESKTOP_WORKSPACE_EXTRA_BANNED_CRATES: &[&str] = &["p2p", "serde_yaml", "workers"];

const DESKTOP_BANNED_FEATURES: &[(&str, &str)] = &[
    ("defra-node", "embedded-vera"),
    ("defra-node", "http"),
    ("defra-node", "p2p"),
    ("defra-node", "vera"),
    ("defra-node", "wasmtime-runtime"),
    ("gents-claude", "transport"),
    ("gents-documents", "embedded-node"),
    ("gents-documents", "skill-import"),
    ("gents-inference", "embedded-node"),
    ("gents-inference", "provider-clients"),
    ("gents-observe", "embedded-node"),
    ("gents-observe", "http-server"),
    ("gents-service", "cli"),
    ("gents-service", "embedded-node"),
    ("gents-service", "p2p"),
    ("gents-service", "telemetry"),
    ("gents-session", "embedded-node"),
    ("gents-session", "skill-import"),
    ("gents-shared-home", "embedded-node"),
    ("gents-shared-home", "hub"),
    ("gents-shared-home", "vera"),
    ("gents-store", "embedded-node"),
    ("gents-store", "http-server"),
    ("gents-store", "p2p"),
    ("gents-store", "vera"),
];

struct NormalDep {
    key: String,
    package: String,
    features: Vec<String>,
    default_features: bool,
    optional: bool,
}

fn normal_dependencies(workspace: &Workspace, manifest: &toml::Table) -> Vec<NormalDep> {
    let mut tables = vec![manifest.get("dependencies")];
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        tables.extend(targets.values().map(|target| target.get("dependencies")));
    }
    let read_features = |value: Option<&toml::Value>| {
        value
            .and_then(|value| value.get("features"))
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(toml::Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    tables
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_table)
        .flat_map(|table| table.iter())
        .map(|(key, specification)| {
            let mut features = read_features(Some(specification));
            let is_workspace = specification
                .get("workspace")
                .and_then(toml::Value::as_bool)
                == Some(true);
            let default_features = if is_workspace {
                let inherited = workspace.inherited.get(key);
                features.extend(read_features(inherited));
                let inherited_default = inherited
                    .and_then(|value| value.get("default-features"))
                    .and_then(toml::Value::as_bool)
                    != Some(false);
                // Cargo only disables workspace default features when the workspace
                // declaration itself sets `default-features = false`.
                inherited_default
                    || specification
                        .get("default-features")
                        .and_then(toml::Value::as_bool)
                        == Some(true)
            } else {
                specification
                    .get("default-features")
                    .and_then(toml::Value::as_bool)
                    != Some(false)
            };
            NormalDep {
                key: key.clone(),
                package: package_name(key, specification, &workspace.inherited),
                features,
                default_features,
                optional: specification.get("optional").and_then(toml::Value::as_bool)
                    == Some(true),
            }
        })
        .collect()
}

fn manifest_features(manifest: &toml::Table, deps: &[NormalDep]) -> BTreeMap<String, Vec<String>> {
    let mut features = manifest
        .get("features")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flatten()
        .map(|(name, entries)| {
            let entries = entries
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(toml::Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>();
            (name.clone(), entries)
        })
        .collect::<BTreeMap<_, _>>();
    let explicit = features
        .values()
        .flatten()
        .filter_map(|entry| entry.strip_prefix("dep:"))
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    for dep in deps {
        if dep.optional && !explicit.contains(&dep.key) {
            features
                .entry(dep.key.clone())
                .or_insert_with(|| vec![format!("dep:{}", dep.key)]);
        }
    }
    features
}

fn default_normal_reach(
    workspace: &Workspace,
    root: &str,
) -> (BTreeMap<String, String>, BTreeMap<(String, String), String>) {
    let mut pending = vec![
        (root.to_owned(), None, String::new()),
        (root.to_owned(), Some("default".to_owned()), String::new()),
    ];
    let mut reached_crates: BTreeMap<String, String> = BTreeMap::new();
    let mut reached_features: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut deferred_weak: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();

    let enqueue_dep = |pending: &mut Vec<(String, Option<String>, String)>,
                       parent: &str,
                       dep: &NormalDep,
                       extra_feature: Option<String>| {
        pending.push((dep.package.clone(), None, parent.to_owned()));
        if dep.default_features {
            pending.push((
                dep.package.clone(),
                Some("default".to_owned()),
                parent.to_owned(),
            ));
        }
        for feature in &dep.features {
            pending.push((
                dep.package.clone(),
                Some(feature.clone()),
                parent.to_owned(),
            ));
        }
        if let Some(feature) = extra_feature {
            pending.push((dep.package.clone(), Some(feature), parent.to_owned()));
        }
    };

    while let Some((package, feature, parent)) = pending.pop() {
        let step = |label: &str| {
            if parent.is_empty() {
                label.to_owned()
            } else {
                format!("{parent} > {label}")
            }
        };
        let fresh_pkg = if let std::collections::btree_map::Entry::Vacant(entry) =
            reached_crates.entry(package.clone())
        {
            entry.insert(step(&package));
            if let Some(waiting) = deferred_weak.remove(&package) {
                for (weak_feature, weak_parent) in waiting {
                    pending.push((package.clone(), Some(weak_feature), weak_parent));
                }
            }
            true
        } else {
            false
        };
        let fresh_feature = feature.as_ref().is_some_and(|feature| {
            let key = (package.clone(), feature.clone());
            if let std::collections::btree_map::Entry::Vacant(entry) = reached_features.entry(key) {
                entry.insert(step(&format!("{package}/{feature}")));
                true
            } else {
                false
            }
        });
        let Some((_, manifest)) = workspace
            .members
            .get(&package)
            .filter(|_| fresh_pkg || fresh_feature)
        else {
            continue;
        };
        let deps = normal_dependencies(workspace, manifest);
        let features = manifest_features(manifest, &deps);
        if fresh_pkg {
            let path = reached_crates[&package].clone();
            for dep in deps.iter().filter(|dep| !dep.optional) {
                enqueue_dep(&mut pending, &path, dep, None);
            }
        }
        let Some(feature) = feature.filter(|_| fresh_feature) else {
            continue;
        };
        let path = reached_features[&(package.clone(), feature.clone())].clone();
        for entry in features.get(&feature).into_iter().flatten() {
            let (key, sub, weak) = match entry.split_once('/') {
                Some((key, sub)) => match key.strip_suffix('?') {
                    Some(key) => (key, Some(sub.to_owned()), true),
                    None => (key, Some(sub.to_owned()), false),
                },
                None => match entry.strip_prefix("dep:") {
                    Some(key) => (key, None, false),
                    None => {
                        pending.push((package.clone(), Some(entry.clone()), path.clone()));
                        continue;
                    }
                },
            };
            for dep in deps.iter().filter(|dep| dep.key == key) {
                if weak && !reached_crates.contains_key(&dep.package) {
                    if let Some(sub) = &sub {
                        deferred_weak
                            .entry(dep.package.clone())
                            .or_default()
                            .push((sub.clone(), path.clone()));
                    }
                    continue;
                }
                enqueue_dep(&mut pending, &path, dep, sub.clone());
            }
        }
    }

    (reached_crates, reached_features)
}

fn desktop_thin_client_violations(workspace: &Workspace) -> Vec<String> {
    let (crates, features) = default_normal_reach(workspace, "gents-desktop-tauri");
    let mut violations = Vec::new();
    for banned in DESKTOP_TRANSITIVE_BANNED_CRATES
        .iter()
        .chain(DESKTOP_WORKSPACE_EXTRA_BANNED_CRATES)
    {
        if let Some(path) = crates.get(*banned) {
            violations.push(format!("banned crate {banned} reached via {path}"));
        }
    }
    for (crate_name, feature) in DESKTOP_BANNED_FEATURES {
        if let Some(path) = features.get(&((*crate_name).to_owned(), (*feature).to_owned())) {
            violations.push(format!(
                "banned feature {crate_name}/{feature} enabled via {path}"
            ));
        }
    }
    violations
}

fn desktop_transitive_tree_violations(tree_output: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut violations = Vec::new();
    let mut parents = Vec::new();
    for row in tree_output.lines() {
        let line = row.trim_start_matches(|c: char| c.is_ascii_digit());
        let depth = row[..row.len() - line.len()].parse::<usize>().unwrap_or(0);
        parents.truncate(depth);
        let Some(name) = line.split_whitespace().next() else {
            continue;
        };
        // Cargo prints a repeated subtree as (*). Check its incoming edge
        // even when it omits the archive codec's children on that path.
        let archive_parent = match name {
            "car" => Some("db"),
            "zstd" => Some("car"),
            "zstd-safe" => Some("zstd"),
            "zstd-sys" => Some("zstd-safe"),
            _ => None,
        };
        let banned = match archive_parent {
            Some(required) => parents.last() != Some(&required),
            None => DESKTOP_TRANSITIVE_BANNED_CRATES.contains(&name),
        };
        parents.push(name);
        if banned && seen.insert(name.to_owned()) {
            violations.push(format!(
                "banned transitive normal dependency reached by gents-desktop-tauri: {line}"
            ));
        }
    }
    violations
}

fn desktop_normal_cargo_tree(root: &std::path::Path) -> String {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| std::ffi::OsString::from("cargo"));
    let output = std::process::Command::new(cargo)
        .args([
            "tree",
            "--manifest-path",
            root.join("Cargo.toml")
                .to_str()
                .expect("UTF-8 Cargo.toml path"),
            "--locked",
            "--edges",
            "normal",
            "-p",
            "gents-desktop-tauri",
            "--target",
            "all",
            "--prefix",
            "depth",
            "--format",
            "{p}",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run cargo tree for gents-desktop-tauri");
    assert!(
        output.status.success(),
        "cargo tree failed ({}):\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("UTF-8 cargo tree output")
}

#[test]
fn only_the_database_archive_codec_may_pull_in_zstd() {
    let tree = "0gents-desktop-tauri v1\n1db v1\n2car v1\n3zstd v1";
    assert!(desktop_transitive_tree_violations(tree).is_empty());
    let tree = format!("{tree}\n4zstd-safe v1\n5zstd-sys v1");
    assert!(desktop_transitive_tree_violations(&tree).is_empty());
    for name in ["car", "zstd", "zstd-safe", "zstd-sys"] {
        let leak = format!("{tree}\n1service v1\n2{name} v1 (*)");
        assert_eq!(desktop_transitive_tree_violations(&leak).len(), 1, "{name}");
    }
}

#[test]
fn desktop_thin_client_excludes_runtime_crates() {
    let root = repo_root();
    let workspace = Workspace::load(&root);
    let mut violations = desktop_thin_client_violations(&workspace);
    let tree = desktop_normal_cargo_tree(&root);
    assert!(
        tree.lines()
            .any(|line| line.starts_with("0gents-desktop-tauri ")),
        "expected gents-desktop-tauri in cargo tree output"
    );
    violations.extend(desktop_transitive_tree_violations(&tree));
    assert!(
        violations.is_empty(),
        "desktop thin-client dependency fence failed:\n{}",
        violations.join("\n")
    );
}

#[test]
fn desktop_thin_client_fence_catches_leaked_crates_and_features() {
    let desktop: toml::Table = r#"
        [package]
        name = "gents-desktop-tauri"
        [dependencies]
        gents-service = { workspace = true, default-features = false }
        gents-store = { path = "../gents-store", default-features = false }
    "#
    .parse()
    .expect("parse synthetic desktop manifest");
    let service: toml::Table = r#"
        [package]
        name = "gents-service"
        [features]
        default = ["cli"]
        cli = ["dep:clap"]
        [dependencies]
        clap = { version = "4", optional = true }
    "#
    .parse()
    .expect("parse synthetic service manifest");
    let store: toml::Table = r#"
        [package]
        name = "gents-store"
        [dependencies]
        defra-node = { version = "0.5", default-features = false, features = ["http"] }
    "#
    .parse()
    .expect("parse synthetic store manifest");
    let inherited: toml::Table = r#"
        gents-service = { path = "crates/gents-service" }
    "#
    .parse()
    .expect("parse synthetic workspace deps");
    let workspace = Workspace {
        inherited,
        members: BTreeMap::from([
            (
                "gents-desktop-tauri".to_owned(),
                ("apps/gents-desktop/src-tauri".to_owned(), desktop),
            ),
            (
                "gents-service".to_owned(),
                ("crates/gents-service".to_owned(), service),
            ),
            (
                "gents-store".to_owned(),
                ("crates/gents-store".to_owned(), store),
            ),
        ]),
    };
    let violations = desktop_thin_client_violations(&workspace);
    assert!(
        violations.iter().any(|v| v.contains("banned crate clap")),
        "expected clap leak via workspace default-features inheritance: {violations:?}"
    );
    assert!(
        violations
            .iter()
            .any(|v| v.contains("banned feature gents-service/cli")),
        "expected gents-service/cli leak: {violations:?}"
    );
    assert!(
        violations
            .iter()
            .any(|v| v.contains("banned feature defra-node/http")),
        "expected defra-node/http leak: {violations:?}"
    );

    let transitive = desktop_transitive_tree_violations(
        "gents-desktop-tauri v1.0.0\n\
         third-party v0.1.0\n\
         wasmtime v51.0.1\n\
         ring v0.17.14\n\
         axum v0.8.9 (*)\n",
    );
    assert_eq!(transitive.len(), 3, "{transitive:?}");
}
