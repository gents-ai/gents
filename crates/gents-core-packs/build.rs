//! Embeds the release's starter bundle: the manifest
//! `release/starter-bundle.json` (or `GENTS_STARTER_BUNDLE_MANIFEST`, which
//! `make core-packs` reads too; a relative path is taken from the workspace
//! root) and, for each pack it lists, the archive `make core-packs` builds
//! into `target/core-packs/` (or `GENTS_CORE_PACKS_DIR`). A build without the
//! archives carries none, which init reports; `GENTS_REQUIRE_CORE_PACKS=1`,
//! set by release builds, refuses a build missing any of them, and one whose
//! archives `make core-packs` built from another manifest. Also embeds
//! the synced Engineer persona from `crates/gents-core-packs/engineer`: its
//! prompt and the `self_config` grant of its Tools.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const PROFILES: [&str; 3] = ["standard", "tool_caller", "opt_in_dynamic"];

/// External premise: `.github/scripts/fetch-release-core-packs.sh` downloads
/// only archives named `gents.<name>.pack`, so a release leg can embed no
/// pack of another namespace.
const NAMESPACE: &str = "gents";

/// External premise: `gents_documents::pack_spec::is_valid_pack_name`, which
/// the home's install record applies to both halves of a coordinate; a build
/// script below that crate cannot call it.
fn is_valid_pack_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// Refuses a git pin whose `repo`, `rev` or `path` is malformed. When
/// `expected_name` is set, the path must end in a directory of that name.
fn check_git_pin(
    manifest_path: &Path,
    owner: &str,
    git: &serde_json::Value,
    expected_name: Option<&str>,
) {
    let manifest = manifest_path.display();
    let field = |key: &str| git[key].as_str().unwrap_or_default();
    let (repo, rev, path) = (field("repo"), field("rev"), field("path"));
    assert!(
        !repo.is_empty() && !repo.starts_with('-') && !repo.contains(char::is_whitespace),
        "{manifest}: {owner} has git.repo {}, which is not a repository URL",
        git["repo"]
    );
    assert!(
        rev.len() == 40
            && rev
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
        "{manifest}: {owner} has git.rev {}, which is not a full lowercase commit SHA",
        git["rev"]
    );
    let segments: Vec<&str> = path.split('/').collect();
    let valid_path = !path.contains(char::is_whitespace)
        && segments
            .iter()
            .all(|segment| !matches!(*segment, "" | "." | ".."))
        && expected_name.is_none_or(|name| segments.last() == Some(&name));
    assert!(
        valid_path,
        "{manifest}: {owner} has git.path {}, which is not a valid relative path{}",
        git["path"],
        expected_name
            .map(|name| format!(" to a directory named {name}"))
            .unwrap_or_default()
    );
}

/// Refuses a pack whose `source` is not `git`, a path named after the pack in
/// a repository at a full commit SHA.
fn check_source(manifest_path: &Path, coordinate: &str, name: &str, source: &serde_json::Value) {
    let manifest = manifest_path.display();
    let git = source
        .as_object()
        .filter(|kinds| kinds.len() == 1)
        .and_then(|kinds| kinds.get("git"))
        .unwrap_or_else(|| {
            panic!("{manifest}: {coordinate} has a \"source\" that is not \"git\": {source}")
        });
    check_git_pin(manifest_path, coordinate, git, Some(name));
}

/// The plugin names a pack lists under `plugins`: `make core-packs` holds them
/// to the `plugins` of the pack's own manifest.
fn plugins(manifest_path: &Path, coordinate: &str, pack: &serde_json::Value) -> Vec<String> {
    pack["plugins"]
        .as_array()
        .and_then(|plugins| {
            plugins
                .iter()
                .map(|plugin| {
                    plugin
                        .as_str()
                        .filter(|name| is_valid_pack_name(name))
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_else(|| {
            panic!(
                "{}: {coordinate} needs \"plugins\", an array of snake_case plugin names: {}",
                manifest_path.display(),
                pack["plugins"]
            )
        })
}

fn raw_string_literal(value: &str) -> String {
    if value.contains('\r') {
        return format!("{value:?}");
    }
    let mut hashes = String::from("#");
    while value.contains(&format!("\"{hashes}")) {
        hashes.push('#');
    }
    format!("r{hashes}\"{value}\"{hashes}")
}

/// Refuses archives `make core-packs` built from another starter bundle
/// manifest than `manifest_bytes`. The first `+`-separated field of the
/// `SOURCE` it writes beside them is the manifest's SHA-256
/// (`scripts/starter-bundle-stamp.sh`).
///
/// External premise: `.github/scripts/fetch-release-core-packs.sh` downloads
/// the archives and their checksums without a `SOURCE`, so a directory
/// without one is not checked.
fn check_archives_source(
    dir: &Path,
    watch_dir: &Path,
    manifest_path: &Path,
    manifest_bytes: &[u8],
) {
    let source = dir.join("SOURCE");
    if !source.is_file() {
        return;
    }
    println!(
        "cargo:rerun-if-changed={}",
        watch_dir.join("SOURCE").display()
    );
    let stamp = std::fs::read_to_string(&source)
        .unwrap_or_else(|error| panic!("reading {}: {error}", source.display()));
    let built = stamp.trim().split('+').next().unwrap_or_default();
    let current = Sha256::digest(manifest_bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    assert!(
        built == current,
        "GENTS_REQUIRE_CORE_PACKS=1 but the core packs in {} were built from a starter bundle manifest with SHA-256 {built}, not {} ({current}); run `make core-packs`",
        dir.display(),
        manifest_path.display()
    );
}

/// Writes `engineer.rs`: the Engineer's prompt and the `self_config` grant of
/// the `engineer-tools` Tools in the synced Engineer persona directory.
fn embed_engineer(manifest_dir: &Path, out_dir: &Path) {
    let pack = manifest_dir.join("engineer");
    let prompt = pack.join("prompts/engineer.md");
    let config_path = pack.join("pack_config.json");
    println!("cargo:rerun-if-changed=engineer/prompts/engineer.md");
    println!("cargo:rerun-if-changed=engineer/pack_config.json");
    let config: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&config_path)
            .unwrap_or_else(|error| panic!("reading {}: {error}", config_path.display())),
    )
    .unwrap_or_else(|error| panic!("{} is not JSON: {error}", config_path.display()));
    let self_config = config["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|tools| tools["tools_id"] == "engineer-tools")
        .map(|tools| &tools["self_config"])
        .filter(|grant| grant.is_object())
        .unwrap_or_else(|| {
            panic!(
                "{}: no Tools \"engineer-tools\" with a \"self_config\" object",
                config_path.display()
            )
        });
    let prompt_text = std::fs::read_to_string(&prompt)
        .unwrap_or_else(|error| panic!("reading {}: {error}", prompt.display()));
    let prompt_literal = raw_string_literal(&prompt_text);
    std::fs::write(
        out_dir.join("engineer.rs"),
        format!(
            "pub static PROMPT: &str = {prompt_literal};\npub static SELF_CONFIG_JSON: &str = {:?};\n",
            self_config.to_string()
        ),
    )
    .expect("write engineer.rs");
}

fn main() {
    println!("cargo:rerun-if-env-changed=GENTS_CORE_PACKS_DIR");
    println!("cargo:rerun-if-env-changed=GENTS_REQUIRE_CORE_PACKS");
    println!("cargo:rerun-if-env-changed=GENTS_STARTER_BUNDLE_MANIFEST");
    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let workspace = manifest_dir.join("../..");
    let manifest_spec = std::env::var_os("GENTS_STARTER_BUNDLE_MANIFEST")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("release/starter-bundle.json"));
    let manifest_watch = if manifest_spec.is_absolute() {
        manifest_spec.clone()
    } else {
        Path::new("../..").join(&manifest_spec)
    };
    let manifest_path = workspace.join(&manifest_spec);
    println!("cargo:rerun-if-changed={}", manifest_watch.display());
    let manifest_bytes = std::fs::read(&manifest_path)
        .unwrap_or_else(|error| panic!("reading {}: {error}", manifest_path.display()));
    let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes)
        .unwrap_or_else(|error| panic!("{} is not JSON: {error}", manifest_path.display()));
    if let Some(engineer) = manifest.get("engineer") {
        check_git_pin(&manifest_path, "engineer", engineer, None);
    }
    let packs = manifest["packs"]
        .as_array()
        .unwrap_or_else(|| panic!("{} has no \"packs\" array", manifest_path.display()));
    assert!(
        !packs.is_empty(),
        "{}: \"packs\" lists no packs",
        manifest_path.display()
    );

    let (dir, watch_dir) = match std::env::var_os("GENTS_CORE_PACKS_DIR").map(PathBuf::from) {
        Some(configured) => {
            let resolved = if configured.is_absolute() {
                configured.clone()
            } else {
                manifest_dir.join(&configured)
            };
            (resolved, configured)
        }
        None => (
            manifest_dir.join("../../target/core-packs"),
            PathBuf::from("../../target/core-packs"),
        ),
    };
    // Cargo treats a watched path that does not exist as changed on every
    // build, which recompiled this crate and everything above it each time.
    // An empty directory embeds the same empty set as a missing one, and its
    // mtime changes when `make core-packs` writes the packs into it.
    std::fs::create_dir_all(&dir).expect("create the core packs directory");
    println!("cargo:rerun-if-changed={}", watch_dir.display());
    let required = std::env::var("GENTS_REQUIRE_CORE_PACKS").is_ok_and(|value| value == "1");
    if required {
        check_archives_source(&dir, &watch_dir, &manifest_path, &manifest_bytes);
    }

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("out dir"));
    let mut coordinates = Vec::new();
    let mut archives = Vec::new();
    let mut metas = Vec::new();
    let mut missing = Vec::new();
    for pack in packs {
        let field = |name: &str| {
            pack[name]
                .as_str()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| {
                    panic!(
                        "{}: a pack needs a non-empty string \"{name}\": {pack}",
                        manifest_path.display()
                    )
                })
        };
        let coordinate = field("coordinate");
        let profile = field("profile");
        let name = coordinate
            .strip_prefix(NAMESPACE)
            .and_then(|rest| rest.strip_prefix('/'))
            .filter(|name| is_valid_pack_name(name))
            .unwrap_or_else(|| {
                panic!(
                    "{}: coordinate {coordinate:?} is not written {NAMESPACE}/<name> with a snake_case name",
                    manifest_path.display()
                )
            });
        check_source(&manifest_path, coordinate, name, &pack["source"]);
        assert!(
            !coordinates.contains(&coordinate),
            "{}: {coordinate} is listed twice",
            manifest_path.display()
        );
        let profile_variant = match profile {
            "standard" => "crate::StarterProfile::Standard",
            "tool_caller" => "crate::StarterProfile::ToolCaller",
            "opt_in_dynamic" => "crate::StarterProfile::OptInDynamic",
            other => panic!(
                "{}: {coordinate} has profile {other:?}, not one of {}",
                manifest_path.display(),
                PROFILES.join(", ")
            ),
        };
        coordinates.push(coordinate);
        metas.push(format!(
            "    crate::StarterPack {{ coordinate: {coordinate:?}, profile: {profile_variant}, plugins: &{:?}, purpose: {:?}, without: {:?} }},\n",
            plugins(&manifest_path, coordinate, pack),
            field("purpose"),
            field("without"),
        ));
        let file_name = format!("{}.pack", coordinate.replace('/', "."));
        let path = dir.join(&file_name);
        let staged = out_dir.join(&file_name);
        if path.is_file() {
            println!(
                "cargo:rerun-if-changed={}",
                watch_dir.join(&file_name).display()
            );
            std::fs::copy(&path, &staged).unwrap_or_else(|error| {
                panic!(
                    "copying {} to {}: {error}",
                    path.display(),
                    staged.display()
                )
            });
            archives.push(format!(
                "    ({coordinate:?}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{file_name}\"))),\n",
            ));
        } else {
            let _ = std::fs::remove_file(&staged);
            missing.push(path.display().to_string());
        }
    }
    assert!(
        !required || missing.is_empty(),
        "GENTS_REQUIRE_CORE_PACKS=1 but these core packs are not built: {}; run `make core-packs`",
        missing.join(", ")
    );
    embed_engineer(&manifest_dir, &out_dir);
    std::fs::write(
        out_dir.join("archives.rs"),
        format!(
            "pub static ARCHIVES: &[(&str, &[u8])] = &[\n{}];\npub static MANIFEST: &[crate::StarterPack] = &[\n{}];\n",
            archives.concat(),
            metas.concat()
        ),
    )
    .expect("write archives.rs");
}
