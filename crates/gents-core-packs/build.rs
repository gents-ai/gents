//! Embeds the release's starter bundle: the manifest
//! `release/starter-bundle.json` (or `GENTS_STARTER_BUNDLE_MANIFEST`, which
//! `make core-packs` reads too; a relative path is taken from the workspace
//! root) and, for each pack it lists, the archive `make core-packs` builds
//! into `target/core-packs/` (or `GENTS_CORE_PACKS_DIR`). A build without the
//! archives carries none, which init reports; `GENTS_REQUIRE_CORE_PACKS=1`,
//! set by release builds, refuses a build missing any of them. Also embeds
//! the Engineer persona from `core-packs/engineer`: its prompt and the
//! `self_config` grant of its Tools.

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

/// Writes `engineer.rs`: the Engineer's prompt and the `self_config` grant of
/// the `engineer-tools` Tools in its pack's configuration.
fn embed_engineer(workspace: &Path, out_dir: &Path) {
    let pack = workspace.join("core-packs/engineer");
    let prompt = pack.join("prompts/engineer.md");
    let config_path = pack.join("pack_config.json");
    println!("cargo:rerun-if-changed={}", prompt.display());
    println!("cargo:rerun-if-changed={}", config_path.display());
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
    let prompt = prompt
        .canonicalize()
        .unwrap_or_else(|error| panic!("reading {}: {error}", prompt.display()));
    std::fs::write(
        out_dir.join("engineer.rs"),
        format!(
            "pub static PROMPT: &str = include_str!({:?});\npub static SELF_CONFIG_JSON: &str = {:?};\n",
            prompt.display().to_string(),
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
    let manifest_path = workspace.join(
        std::env::var_os("GENTS_STARTER_BUNDLE_MANIFEST")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("release/starter-bundle.json")),
    );
    println!("cargo:rerun-if-changed={}", manifest_path.display());
    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&manifest_path)
            .unwrap_or_else(|error| panic!("reading {}: {error}", manifest_path.display())),
    )
    .unwrap_or_else(|error| panic!("{} is not JSON: {error}", manifest_path.display()));
    let packs = manifest["packs"]
        .as_array()
        .unwrap_or_else(|| panic!("{} has no \"packs\" array", manifest_path.display()));

    let dir = std::env::var_os("GENTS_CORE_PACKS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir.join("../../target/core-packs"));
    // Cargo treats a watched path that does not exist as changed on every
    // build, which recompiled this crate and everything above it each time.
    // An empty directory embeds the same empty set as a missing one, and its
    // mtime changes when `make core-packs` writes the packs into it.
    std::fs::create_dir_all(&dir).expect("create the core packs directory");
    println!("cargo:rerun-if-changed={}", dir.display());
    let required = std::env::var("GENTS_REQUIRE_CORE_PACKS").is_ok_and(|value| value == "1");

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
        let source = pack["source"]["local"].as_str().unwrap_or_else(|| {
            panic!(
                "{}: {coordinate} needs a string \"source\".\"local\"",
                manifest_path.display()
            )
        });
        let source_dir = workspace.join(source);
        assert!(
            source_dir.is_dir() && source_dir.file_name().is_some_and(|base| base == name),
            "{}: {coordinate} has source.local {source:?}, which is not a directory named {name} in the workspace",
            manifest_path.display()
        );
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
            "    crate::StarterPack {{ coordinate: {coordinate:?}, profile: {profile_variant}, purpose: {:?}, without: {:?} }},\n",
            field("purpose"),
            field("without"),
        ));
        let path = dir.join(format!("{}.pack", coordinate.replace('/', ".")));
        if path.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
            let path = path.canonicalize().expect("canonical core pack path");
            archives.push(format!(
                "    ({coordinate:?}, include_bytes!({:?})),\n",
                path.display().to_string()
            ));
        } else {
            missing.push(path.display().to_string());
        }
    }
    assert!(
        !required || missing.is_empty(),
        "GENTS_REQUIRE_CORE_PACKS=1 but these core packs are not built: {}; run `make core-packs`",
        missing.join(", ")
    );
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("out dir"));
    embed_engineer(&workspace, &out_dir);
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
