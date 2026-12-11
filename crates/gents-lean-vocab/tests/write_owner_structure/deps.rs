use super::support::{named_exceptions, repo_root, toml_file, Workspace};
use std::collections::{BTreeMap, BTreeSet};

const WATCHED_CRYPTO_CRATES: &[&str] = &[
    "aead",
    "aes",
    "aes-gcm",
    "aes-kw",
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
        "aead",
        2,
        "afterburner-node-compat pulls aead 0.5 via aes-gcm 0.10 while defradb.rs uses aead 0.6",
    ),
    (
        "aes",
        2,
        "afterburner-node-compat pulls aes 0.8 while defradb.rs uses aes 0.9",
    ),
    (
        "aes-gcm",
        2,
        "afterburner-node-compat pulls aes-gcm 0.10 while defradb.rs uses aes-gcm 0.11",
    ),
    (
        "aes-kw",
        2,
        "afterburner-node-compat pulls aes-kw 0.2 while defradb.rs keyring uses aes-kw 0.3",
    ),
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
        "cipher",
        2,
        "afterburner-node-compat pulls cipher 0.4 via aes 0.8 while defradb.rs uses cipher 0.5",
    ),
    (
        "crypto-common",
        2,
        "digest 0.10 / cipher 0.4 pull crypto-common 0.1 while digest 0.11 / cipher 0.5 use 0.2",
    ),
    (
        "ctr",
        2,
        "afterburner-node-compat pulls ctr 0.9 while defradb.rs uses ctr 0.10",
    ),
    (
        "curve25519-dalek",
        2,
        "afterburner-node-compat pulls curve25519-dalek 4 via ed25519-dalek 2 / x25519-dalek 2 while defradb.rs/vera use 5",
    ),
    (
        "digest",
        3,
        "ark-serialize 0.3 pulls digest 0.9, rsa/sha2 0.10 pull digest 0.10, defradb.rs/vera use digest 0.11",
    ),
    (
        "ecdsa",
        2,
        "alloy-primitives / afterburner-node-compat pull ecdsa 0.16 while defradb.rs/vera use ecdsa 0.17",
    ),
    (
        "ed25519",
        2,
        "afterburner-node-compat pulls ed25519 2 via ed25519-dalek 2 while defradb.rs/vera use ed25519 3",
    ),
    (
        "ed25519-dalek",
        2,
        "afterburner-node-compat pulls ed25519-dalek 2 while defradb.rs/vera use ed25519-dalek 3",
    ),
    (
        "elliptic-curve",
        2,
        "alloy-primitives / afterburner-node-compat pull elliptic-curve 0.13 while defradb.rs/vera use 0.14",
    ),
    (
        "ghash",
        2,
        "afterburner-node-compat pulls ghash 0.5 via aes-gcm 0.10 while defradb.rs uses ghash 0.6",
    ),
    (
        "hkdf",
        2,
        "gents-store / defradb.rs crypto use hkdf 0.12 while hpke 0.15 pulls hkdf 0.13",
    ),
    (
        "hmac",
        2,
        "gents / defradb.rs / afterburner use hmac 0.12 while hpke / rfc6979 pull hmac 0.13",
    ),
    (
        "k256",
        2,
        "vera-node -> alloy-primitives pulls k256 0.13 while defradb.rs/vera-crypto use k256 0.14",
    ),
    (
        "p256",
        2,
        "afterburner-node-compat pulls p256 0.13 while defradb.rs/vera use p256 0.14",
    ),
    (
        "polyval",
        2,
        "afterburner-node-compat pulls polyval 0.6 via ghash 0.5 while defradb.rs uses polyval 0.7",
    ),
    (
        "sha1",
        2,
        "afterburner / soketto / tungstenite 0.26 pull sha1 0.10 while multihash / oxc / tungstenite 0.30 use sha1 0.11",
    ),
    (
        "sha2",
        2,
        "gents / defradb.rs / afterburner use sha2 0.10 while vera/ed25519-dalek 3/k256 0.14 use sha2 0.11",
    ),
    (
        "sha3",
        3,
        "afterburner-node-compat (0.10), alloy/commonware/multihash (0.11), hpke/ml-kem/x-wing (0.12)",
    ),
    (
        "signature",
        2,
        "afterburner-node-compat / rsa 0.9 pull signature 2 while defradb.rs/vera use signature 3",
    ),
    (
        "universal-hash",
        2,
        "afterburner-node-compat pulls universal-hash 0.5 via polyval 0.6 while defradb.rs uses 0.6",
    ),
    (
        "x25519-dalek",
        2,
        "afterburner-node-compat pulls x25519-dalek 2 while defradb.rs/vera use x25519-dalek 3",
    ),
];

const WATCHED_WASMTIME_CRATES: &[&str] = &[
    "wasmtime",
    "cranelift-codegen",
    "wasmparser",
    "wasm-encoder",
    "wasmprinter",
];

const WASMTIME_DUPLICATES: &[(&str, usize, &str)] = &[
    (
        "cranelift-codegen",
        2,
        "afterburner / gents-pack use wasmtime 49 (cranelift 0.136) while defradb.rs lens uses wasmtime 50 (cranelift 0.137)",
    ),
    (
        "wasm-encoder",
        3,
        "wasmtime 49 (0.258), afterburner-wasi -> wast 260 (0.260), wasmtime 50 (0.261)",
    ),
    (
        "wasmparser",
        3,
        "wasmtime 49 (0.258), afterburner-wasi (0.260), wasmtime 50 (0.261)",
    ),
    (
        "wasmprinter",
        2,
        "wasmtime 49 (0.258) while defradb.rs lens uses wasmtime 50 (0.261)",
    ),
    (
        "wasmtime",
        2,
        "afterburner / gents-pack use wasmtime 49 while defradb.rs lens uses wasmtime 50",
    ),
];

const AWS_LC_LOCK_CALLERS: &[(&str, usize, &str)] = &[
    (
        "commonware-cryptography",
        1,
        "vera-node -> commonware-cryptography unconditionally depends on aws-lc-rs on x86_64/aarch64",
    ),
    (
        "commonware-cryptography-ml-dsa",
        1,
        "Vera uses Commonware's AWS-LC-backed ML-DSA implementation for post-quantum certificates",
    ),
    (
        "quinn-proto",
        1,
        "Reqwest records this optional HTTP/3 dependency in Cargo.lock; the Gents Vera CLI does not enable HTTP/3",
    ),
    (
        "rustls",
        1,
        "defradb.rs defra-http/server enables net/hybrid-tls -> rustls/prefer-post-quantum -> aws_lc_rs",
    ),
    (
        "rustls-webpki",
        1,
        "defradb.rs defra-http/server enables net/hybrid-tls -> rustls/prefer-post-quantum -> webpki/aws-lc-rs",
    ),
];

const RUSTLS_CRATES: &[&str] = &["rustls", "futures-rustls", "tokio-rustls"];
const FORBIDDEN_RUSTLS_FEATURES: &[&str] = &["aws-lc-rs", "aws_lc_rs", "prefer-post-quantum"];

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

fn aws_lc_lock_callers(lock: &toml::Table) -> BTreeMap<String, usize> {
    let packages = lock_packages(lock);
    let has_ring = packages
        .iter()
        .any(|package| package.get("name").and_then(toml::Value::as_str) == Some("ring"));
    if !has_ring {
        return BTreeMap::new();
    }
    let mut callers: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for package in packages {
        let Some(name) = package.get("name").and_then(toml::Value::as_str) else {
            continue;
        };
        if name == "aws-lc-rs" {
            continue;
        }
        let version = package
            .get("version")
            .and_then(toml::Value::as_str)
            .unwrap_or("");
        let depends_on_aws_lc = package
            .get("dependencies")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(toml::Value::as_str)
            .any(|dep| {
                let dep_name = dep.split_whitespace().next().unwrap_or("");
                dep_name == "aws-lc-rs" || dep_name == "aws-lc-sys"
            });
        if depends_on_aws_lc {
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

fn workspace_aws_lc_violations(workspace: &Workspace, root_manifest: &toml::Table) -> Vec<String> {
    let mut violations = Vec::new();
    let check =
        |owner: &str, entries: Vec<(String, String, Vec<String>, bool)>, out: &mut Vec<String>| {
            for (_, package, features, _) in entries {
                if package == "aws-lc-rs" || package == "aws-lc-sys" {
                    out.push(format!("{owner}: declares {package}; use ring instead"));
                }
                if RUSTLS_CRATES.contains(&package.as_str()) {
                    for feature in features {
                        if FORBIDDEN_RUSTLS_FEATURES.contains(&feature.as_str()) {
                            out.push(format!(
                                "{owner}: enables {package}/{feature}; use ring instead"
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
    for (name, (member, manifest)) in &workspace.members {
        if name == "gents-workspace-hack" {
            continue;
        }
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
    let manifest_violations = workspace_aws_lc_violations(&workspace, &root_manifest);
    assert!(
        manifest_violations.is_empty(),
        "single_tls_crypto_provider manifest rule failed:\n{}",
        manifest_violations.join("\n")
    );
    let lock = toml_file(&root.join("Cargo.lock"));
    let callers = aws_lc_lock_callers(&lock);
    named_exceptions(
        "single_tls_crypto_provider",
        AWS_LC_LOCK_CALLERS,
        &callers,
        "resolved package(s) pulling aws-lc-rs/aws-lc-sys alongside ring",
        "unify TLS and crypto onto ring instead of pulling aws-lc-rs",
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
        name = "rogue-client"
        version = "0.1.0"
        dependencies = ["aws-lc-rs"]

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
        aws_lc_lock_callers(&dual_lock),
        BTreeMap::from([("rogue-client".to_owned(), 1)])
    );
    assert_eq!(
        duplicate_version_counts(&dual_lock, WATCHED_CRYPTO_CRATES),
        BTreeMap::from([("k256".to_owned(), 2)])
    );
    assert!(duplicate_version_counts(&dual_lock, WATCHED_WASMTIME_CRATES).is_empty());

    let root_manifest: toml::Table = r#"
        [workspace.dependencies]
        rustls = { version = "0.23", features = ["ring"] }
    "#
    .parse()
    .expect("parse synthetic root manifest");
    let bad_member: toml::Table = r#"
        [package]
        name = "example"
        [dependencies]
        aws-lc-rs = "1"
        futures-rustls = { version = "0.26", features = ["aws_lc_rs"] }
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
    let violations = workspace_aws_lc_violations(&workspace, &root_manifest);
    assert_eq!(violations.len(), 2, "{violations:?}");
}
