use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

pub const MARKER_FILE_NAME: &str = "gents.install-owner.json";
pub const MARKER_SCHEMA: &str = "gents.install-owner";
pub const MARKER_SCHEMA_VERSION: u32 = 1;
pub const MARKER_OWNER_DESKTOP_APP: &str = "desktop-app";
pub const INSTALL_OWNER_ENV: &str = "GENTS_INSTALL_OWNER";
pub const RUNTIME_DIR_NAME: &str = "runtime";

const MAX_MARKER_BYTES: u64 = 64 * 1024;
const SYSTEM_BIN_DIRS: [&str; 3] = ["/usr/bin", "/usr/sbin", "/bin"];
const HOMEBREW_FIXED_ROOTS: [&str; 2] = ["/opt/homebrew", "/home/linuxbrew/.linuxbrew"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallOwnerMarker {
    pub schema: String,
    pub schema_version: u32,
    pub owner: String,
    pub install_id: String,
    pub created_at: String,
    pub updated_at: String,
    pub app: MarkerApp,
    pub runtime: MarkerRuntime,
    pub link: MarkerLink,
    pub desktop_home: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkerApp {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    pub package: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkerRuntime {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blake3: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkerLink {
    pub path: PathBuf,
    pub target: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkerRead {
    Absent,
    Supported(Box<InstallOwnerMarker>),
    Newer {
        schema_version: u32,
        runtime_path: PathBuf,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallOwner {
    DesktopApp {
        marker: Option<Box<InstallOwnerMarker>>,
    },
    Homebrew {
        formula: Option<String>,
    },
    SystemPackage,
    Container,
    Manual,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnerEnv {
    pub owner_override: Option<String>,
}

impl OwnerEnv {
    pub fn from_process() -> Self {
        Self {
            owner_override: std::env::var(INSTALL_OWNER_ENV).ok(),
        }
    }
}

pub fn read_marker_file(path: &Path) -> MarkerRead {
    if !fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return MarkerRead::Absent;
    }
    let Ok(file) = fs::File::open(path) else {
        return MarkerRead::Absent;
    };
    if !file.metadata().is_ok_and(|meta| meta.is_file()) {
        return MarkerRead::Absent;
    }
    let mut text = String::new();
    if file
        .take(MAX_MARKER_BYTES + 1)
        .read_to_string(&mut text)
        .is_err()
        || text.len() as u64 > MAX_MARKER_BYTES
    {
        return MarkerRead::Absent;
    }
    parse_marker(&text)
}

pub fn parse_marker(text: &str) -> MarkerRead {
    let Ok(header) = serde_json::from_str::<MarkerHeader>(text) else {
        return MarkerRead::Absent;
    };
    if header.schema != MARKER_SCHEMA
        || header.owner != MARKER_OWNER_DESKTOP_APP
        || !header.runtime.path.is_absolute()
    {
        return MarkerRead::Absent;
    }
    match header.schema_version {
        0 => MarkerRead::Absent,
        1 => match serde_json::from_str::<InstallOwnerMarker>(text) {
            Ok(marker) => MarkerRead::Supported(Box::new(marker)),
            Err(_) => MarkerRead::Absent,
        },
        schema_version => MarkerRead::Newer {
            schema_version,
            runtime_path: header.runtime.path,
        },
    }
}

#[derive(Deserialize)]
struct MarkerHeader {
    schema: String,
    schema_version: u32,
    owner: String,
    runtime: HeaderRuntime,
}

#[derive(Deserialize)]
struct HeaderRuntime {
    path: PathBuf,
}

pub fn marker_path_beside(exe: &Path) -> PathBuf {
    exe.with_file_name(MARKER_FILE_NAME)
}

pub fn marker_path_in_desktop_home(desktop_home: &Path) -> PathBuf {
    desktop_home.join(RUNTIME_DIR_NAME).join(MARKER_FILE_NAME)
}

pub fn next_temp_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

pub fn incoming_temp_name(final_name: &OsStr, pid: u32, seq: u64) -> OsString {
    let mut name = final_name.to_os_string();
    name.push(format!(".incoming.{pid}.{seq}"));
    name
}

pub fn is_incoming_temp_name(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let Some((base, tail)) = name.rsplit_once(".incoming.") else {
        return false;
    };
    let is_number = |part: Option<&str>| {
        part.is_some_and(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    };
    let mut parts = tail.split('.');
    !base.is_empty() && is_number(parts.next()) && is_number(parts.next()) && parts.next().is_none()
}

pub fn write_file_atomic(final_path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let (Some(dir), Some(name)) = (final_path.parent(), final_path.file_name()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path has no parent directory or file name",
        ));
    };
    let temp = dir.join(incoming_temp_name(
        name,
        std::process::id(),
        next_temp_seq(),
    ));
    let result = write_new_temp(&temp, bytes, mode).and_then(|()| fs::rename(&temp, final_path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn write_new_temp(temp: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(mode);
    #[cfg(not(unix))]
    let _ = mode;
    let mut file = options.open(temp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    #[cfg(unix)]
    fs::set_permissions(temp, fs::Permissions::from_mode(mode))?;
    Ok(())
}

pub fn classify_current_exe() -> InstallOwner {
    classify_current_exe_from(std::env::current_exe(), &OwnerEnv::from_process())
}

pub fn classify_current_exe_from(exe: io::Result<PathBuf>, env: &OwnerEnv) -> InstallOwner {
    match exe {
        Ok(exe) => classify_current_exe_with(&exe, env),
        Err(_) => override_owner(env).unwrap_or(InstallOwner::Manual),
    }
}

pub fn classify_current_exe_with(exe: &Path, env: &OwnerEnv) -> InstallOwner {
    override_owner(env).unwrap_or_else(|| classify_path(exe))
}

pub fn classify_path(path: &Path) -> InstallOwner {
    match fs::canonicalize(path) {
        Ok(real) => classify_install(&real),
        Err(_) => classify_install(path),
    }
}

pub fn classify_install(canonical: &Path) -> InstallOwner {
    let marker = read_marker_file(&marker_path_beside(canonical));
    let runtime_path = match &marker {
        MarkerRead::Absent => None,
        MarkerRead::Supported(marker) => Some(&marker.runtime.path),
        MarkerRead::Newer { runtime_path, .. } => Some(runtime_path),
    };
    if runtime_path.is_some_and(|path| same_file(path, canonical)) {
        return match marker {
            MarkerRead::Supported(marker) if app_is_gone(marker.app.path.as_deref()) => {
                InstallOwner::Manual
            }
            MarkerRead::Supported(marker) => InstallOwner::DesktopApp {
                marker: Some(marker),
            },
            _ => InstallOwner::DesktopApp { marker: None },
        };
    }

    let names = normal_components(canonical);
    if names.windows(3).any(|w| {
        is_app_bundle_name(w[0])
            && w[1].to_str() == Some("Contents")
            && w[2].to_str() == Some("MacOS")
    }) {
        return InstallOwner::DesktopApp { marker: None };
    }

    if let Some(formula) = cellar_formula(&names) {
        return InstallOwner::Homebrew {
            formula: Some(formula),
        };
    }
    if HOMEBREW_FIXED_ROOTS
        .iter()
        .any(|root| canonical.starts_with(root))
    {
        return InstallOwner::Homebrew { formula: None };
    }

    if canonical.parent().is_some_and(|dir| {
        SYSTEM_BIN_DIRS
            .iter()
            .any(|system| dir == Path::new(system))
    }) {
        return InstallOwner::SystemPackage;
    }

    InstallOwner::Manual
}

fn app_is_gone(app_path: Option<&str>) -> bool {
    let Some(raw) = app_path.filter(|p| !p.is_empty()) else {
        return false;
    };
    let path = Path::new(raw);
    path.is_absolute()
        && matches!(fs::metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

fn override_owner(env: &OwnerEnv) -> Option<InstallOwner> {
    env.owner_override.as_deref().and_then(owner_from_override)
}

fn owner_from_override(value: &str) -> Option<InstallOwner> {
    match value {
        "desktop-app" => Some(InstallOwner::DesktopApp { marker: None }),
        "homebrew" => Some(InstallOwner::Homebrew { formula: None }),
        "system-package" => Some(InstallOwner::SystemPackage),
        "container" => Some(InstallOwner::Container),
        "manual" => Some(InstallOwner::Manual),
        _ => None,
    }
}

fn same_file(path: &Path, canonical: &Path) -> bool {
    fs::canonicalize(path).is_ok_and(|real| real.as_os_str() == canonical.as_os_str())
}

fn normal_components(path: &Path) -> Vec<&OsStr> {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect()
}

fn is_app_bundle_name(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| name.len() > ".app".len() && name.ends_with(".app"))
}

fn cellar_formula(names: &[&OsStr]) -> Option<String> {
    names
        .windows(3)
        .find(|w| w[0].to_str() == Some("Cellar"))
        .and_then(|w| w[1].to_str().map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    const LINK_PATH: &str = "/home/me/.local/bin/gents";

    fn env_with_override(value: &str) -> OwnerEnv {
        OwnerEnv {
            owner_override: Some(value.to_owned()),
        }
    }

    fn sample_marker(desktop_home: &Path, copy: &Path) -> InstallOwnerMarker {
        InstallOwnerMarker {
            schema: MARKER_SCHEMA.to_owned(),
            schema_version: 1,
            owner: MARKER_OWNER_DESKTOP_APP.to_owned(),
            install_id: "5b0b6a4e-1d0e-4a54-9f2c-0f7f1f0e2c11".to_owned(),
            created_at: "2026-11-09T12:00:00Z".to_owned(),
            updated_at: "2026-11-12T09:30:00Z".to_owned(),
            app: MarkerApp {
                version: "1.0.0-rc2".to_owned(),
                bundle_id: Some("com.source-inc.gents".to_owned()),
                package: "appimage".to_owned(),
                path: None,
            },
            runtime: MarkerRuntime {
                path: copy.to_path_buf(),
                blake3: None,
            },
            link: MarkerLink {
                path: PathBuf::from(LINK_PATH),
                target: copy.to_path_buf(),
            },
            desktop_home: desktop_home.to_path_buf(),
        }
    }

    fn marker_json(marker: &InstallOwnerMarker) -> String {
        serde_json::to_string_pretty(marker).expect("marker serializes")
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("create dirs");
        fs::write(path, text).expect("write fixture");
    }

    fn desktop_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().expect("tempdir");
        let home = root.path().join("desktop");
        let copy = home.join("runtime").join("gents");
        write(&copy, "binary");
        (root, home, copy)
    }

    fn write_marker(copy: &Path, marker: &InstallOwnerMarker) {
        write(&marker_path_beside(copy), &marker_json(marker));
    }

    #[test]
    fn round_trip_through_serde_and_file_reads_back_equal() {
        let (_root, home, copy) = desktop_fixture();
        let marker = sample_marker(&home, &copy);
        write_marker(&copy, &marker);

        assert_eq!(
            read_marker_file(&marker_path_beside(&copy)),
            MarkerRead::Supported(Box::new(marker.clone()))
        );
        assert_eq!(
            parse_marker(&marker_json(&marker)),
            MarkerRead::Supported(Box::new(marker))
        );
    }

    #[test]
    fn reader_ignores_unknown_fields_at_every_level() {
        let (_root, home, copy) = desktop_fixture();
        let marker = sample_marker(&home, &copy);
        let mut value = serde_json::to_value(&marker).expect("to value");
        value["future_top"] = serde_json::json!({"anything": [1, 2]});
        value["app"]["future_app"] = serde_json::json!(true);
        value["runtime"]["future_runtime"] = serde_json::json!("x");
        value["link"]["future_link"] = serde_json::json!(null);

        assert_eq!(
            parse_marker(&value.to_string()),
            MarkerRead::Supported(Box::new(marker))
        );
    }

    #[test]
    fn app_path_is_parsed_and_decides_only_when_gone() {
        let (root, home, copy) = desktop_fixture();
        let app = present_app_dir(root.path());
        let app_text = app.to_str().expect("utf8").to_owned();
        let mut value = serde_json::to_value(sample_marker(&home, &copy)).expect("to value");
        value["app"]["path"] = serde_json::json!(app_text);
        let text = value.to_string();

        match parse_marker(&text) {
            MarkerRead::Supported(marker) => {
                assert_eq!(marker.app.path.as_deref(), Some(app_text.as_str()));
            }
            other => panic!("expected a supported marker, got {other:?}"),
        }
        write(&marker_path_beside(&copy), &text);
        assert!(matches!(
            classify_path(&copy),
            InstallOwner::DesktopApp { marker: Some(_) }
        ));

        value["app"]["path"] = serde_json::json!(42);
        assert_eq!(parse_marker(&value.to_string()), MarkerRead::Absent);
    }

    fn write_marker_with_app_path(home: &Path, copy: &Path, app_path: &str) {
        let mut value = serde_json::to_value(sample_marker(home, copy)).expect("to value");
        value["app"]["path"] = serde_json::json!(app_path);
        write(&marker_path_beside(copy), &value.to_string());
    }

    fn present_app_dir(root: &Path) -> PathBuf {
        let app = root.join("Gents.app");
        fs::create_dir_all(&app).expect("mkdir app");
        app
    }

    #[test]
    fn app_is_gone_follows_the_table() {
        let root = tempfile::tempdir().expect("tempdir");
        let present = present_app_dir(root.path());
        let gone = root.path().join("Gone.app");
        assert!(!app_is_gone(None));
        assert!(!app_is_gone(Some("")));
        assert!(!app_is_gone(Some("relative/Gents.app")));
        assert!(!app_is_gone(Some(present.to_str().expect("utf8"))));
        assert!(app_is_gone(Some(gone.to_str().expect("utf8"))));
    }

    #[test]
    fn missing_app_path_classifies_the_desktop_copy_as_manual() {
        let (root, home, copy) = desktop_fixture();
        let gone = root.path().join("Gone.app");
        write_marker_with_app_path(&home, &copy, gone.to_str().expect("utf8"));
        assert_eq!(classify_path(&copy), InstallOwner::Manual);
    }

    #[test]
    fn present_app_directory_keeps_desktop_app() {
        let (root, home, copy) = desktop_fixture();
        let app = present_app_dir(root.path());
        write_marker_with_app_path(&home, &copy, app.to_str().expect("utf8"));
        assert!(matches!(
            classify_path(&copy),
            InstallOwner::DesktopApp { marker: Some(_) }
        ));
    }

    #[test]
    fn present_app_file_keeps_desktop_app_for_the_appimage_case() {
        let (root, home, copy) = desktop_fixture();
        let appimage = root.path().join("Gents.AppImage");
        write(&appimage, "appimage");
        write_marker_with_app_path(&home, &copy, appimage.to_str().expect("utf8"));
        assert!(matches!(
            classify_path(&copy),
            InstallOwner::DesktopApp { marker: Some(_) }
        ));
    }

    #[test]
    fn absent_empty_or_relative_app_path_keeps_desktop_app() {
        let (_root, home, copy) = desktop_fixture();
        write_marker(&copy, &sample_marker(&home, &copy));
        assert!(matches!(
            classify_path(&copy),
            InstallOwner::DesktopApp { marker: Some(_) }
        ));
        for value in ["", "relative/Gents.app"] {
            write_marker_with_app_path(&home, &copy, value);
            assert!(
                matches!(
                    classify_path(&copy),
                    InstallOwner::DesktopApp { marker: Some(_) }
                ),
                "app.path {value:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn dangling_symlink_app_path_is_gone() {
        let (root, home, copy) = desktop_fixture();
        let dangling = root.path().join("Gents.app");
        std::os::unix::fs::symlink(root.path().join("nowhere"), &dangling).expect("symlink");
        write_marker_with_app_path(&home, &copy, dangling.to_str().expect("utf8"));
        assert_eq!(classify_path(&copy), InstallOwner::Manual);
    }

    #[cfg(unix)]
    #[test]
    fn enotdir_app_path_is_not_gone() {
        let (root, home, copy) = desktop_fixture();
        let blocker = root.path().join("blocker");
        write(&blocker, "a file, not a directory");
        let under_file = blocker.join("Gents.app");
        let text = under_file.to_str().expect("utf8");
        assert!(!app_is_gone(Some(text)));
        write_marker_with_app_path(&home, &copy, text);
        assert!(matches!(
            classify_path(&copy),
            InstallOwner::DesktopApp { marker: Some(_) }
        ));
    }

    #[test]
    fn newer_schema_never_reads_a_gone_app_path() {
        let (root, home, copy) = desktop_fixture();
        let gone = root.path().join("Gone.app");
        let text = serde_json::json!({
            "schema": MARKER_SCHEMA,
            "schema_version": 2,
            "owner": MARKER_OWNER_DESKTOP_APP,
            "runtime": {"path": copy},
            "app": {"path": gone},
            "desktop_home": home,
        })
        .to_string();
        write(&marker_path_beside(&copy), &text);
        assert_eq!(
            classify_path(&copy),
            InstallOwner::DesktopApp { marker: None }
        );
    }

    #[test]
    fn override_beats_a_gone_app_path() {
        let (root, home, copy) = desktop_fixture();
        let gone = root.path().join("Gone.app");
        write_marker_with_app_path(&home, &copy, gone.to_str().expect("utf8"));
        assert_eq!(
            classify_current_exe_with(&copy, &env_with_override("desktop-app")),
            InstallOwner::DesktopApp { marker: None }
        );
        assert_eq!(
            classify_current_exe_with(&copy, &env_with_override("manual")),
            InstallOwner::Manual
        );
        assert_eq!(
            classify_current_exe_with(&copy, &OwnerEnv::default()),
            InstallOwner::Manual
        );
    }

    #[test]
    fn schema_version_two_is_read_as_newer_with_owner_and_runtime_path_only() {
        let (_root, home, copy) = desktop_fixture();
        let text = serde_json::json!({
            "schema": MARKER_SCHEMA,
            "schema_version": 2,
            "owner": MARKER_OWNER_DESKTOP_APP,
            "runtime": {"path": copy},
            "link": "reshaped in version 2",
            "desktop_home": home,
        })
        .to_string();

        assert_eq!(
            parse_marker(&text),
            MarkerRead::Newer {
                schema_version: 2,
                runtime_path: copy.clone(),
            }
        );
        write(&marker_path_beside(&copy), &text);
        assert_eq!(
            classify_path(&copy),
            InstallOwner::DesktopApp { marker: None }
        );
    }

    #[test]
    fn unknown_owner_falls_through_to_the_path_rules_and_is_not_forced_manual() {
        let root = tempfile::tempdir().expect("tempdir");
        let cellar = root
            .path()
            .join("Cellar")
            .join("gents")
            .join("1.0")
            .join("bin")
            .join("gents");
        write(&cellar, "binary");
        let mut marker = sample_marker(root.path(), &cellar);
        marker.owner = "other".to_owned();
        write_marker(&cellar, &marker);

        assert_eq!(parse_marker(&marker_json(&marker)), MarkerRead::Absent);
        assert_eq!(
            classify_path(&cellar),
            InstallOwner::Homebrew {
                formula: Some("gents".to_owned())
            }
        );
    }

    #[test]
    fn missing_schema_or_wrong_schema_is_not_a_marker() {
        let (_root, home, copy) = desktop_fixture();
        let marker = sample_marker(&home, &copy);
        let mut value = serde_json::to_value(&marker).expect("to value");
        value.as_object_mut().expect("object").remove("schema");
        assert_eq!(parse_marker(&value.to_string()), MarkerRead::Absent);

        value["schema"] = serde_json::json!("gents.other");
        assert_eq!(parse_marker(&value.to_string()), MarkerRead::Absent);
    }

    #[test]
    fn corrupt_or_truncated_json_is_no_marker() {
        let (_root, home, copy) = desktop_fixture();
        let text = marker_json(&sample_marker(&home, &copy));
        assert_eq!(parse_marker(&text[..text.len() / 2]), MarkerRead::Absent);
        assert_eq!(parse_marker("not json at all"), MarkerRead::Absent);
        assert_eq!(parse_marker(""), MarkerRead::Absent);
        assert_eq!(parse_marker("[1, 2, 3]"), MarkerRead::Absent);
    }

    #[test]
    fn version_one_missing_a_required_field_is_no_marker() {
        let (_root, home, copy) = desktop_fixture();
        let mut value = serde_json::to_value(sample_marker(&home, &copy)).expect("to value");
        value.as_object_mut().expect("object").remove("link");
        assert_eq!(parse_marker(&value.to_string()), MarkerRead::Absent);
    }

    #[test]
    fn version_zero_and_relative_runtime_path_are_no_marker() {
        let (_root, home, copy) = desktop_fixture();
        let mut value = serde_json::to_value(sample_marker(&home, &copy)).expect("to value");
        value["schema_version"] = serde_json::json!(0);
        assert_eq!(parse_marker(&value.to_string()), MarkerRead::Absent);

        let mut value = serde_json::to_value(sample_marker(&home, &copy)).expect("to value");
        value["runtime"]["path"] = serde_json::json!("relative/gents");
        assert_eq!(parse_marker(&value.to_string()), MarkerRead::Absent);
    }

    #[test]
    fn missing_or_unreadable_marker_file_is_no_marker() {
        let root = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            read_marker_file(&root.path().join(MARKER_FILE_NAME)),
            MarkerRead::Absent
        );
        fs::create_dir(root.path().join(MARKER_FILE_NAME)).expect("mkdir");
        assert_eq!(
            read_marker_file(&root.path().join(MARKER_FILE_NAME)),
            MarkerRead::Absent
        );
    }

    #[test]
    fn oversized_marker_file_is_no_marker() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = root.path().join(MARKER_FILE_NAME);
        fs::write(&path, " ".repeat(MAX_MARKER_BYTES as usize + 1)).expect("write");
        assert_eq!(read_marker_file(&path), MarkerRead::Absent);
    }

    #[cfg(unix)]
    #[test]
    fn fifo_at_the_marker_path_is_no_marker_and_does_not_block() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = root.path().join(MARKER_FILE_NAME);
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("mkfifo runs");
        assert!(status.success(), "mkfifo failed");

        let (tx, rx) = mpsc::channel();
        let reader = path.clone();
        std::thread::spawn(move || {
            tx.send(read_marker_file(&reader)).ok();
        });
        let read = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the reader returned without blocking on the FIFO");
        assert_eq!(read, MarkerRead::Absent);
    }

    #[test]
    fn marker_matching_the_running_binary_is_desktop_app() {
        let (_root, home, copy) = desktop_fixture();
        let marker = sample_marker(&home, &copy);
        write_marker(&copy, &marker);

        assert_eq!(
            classify_path(&copy),
            InstallOwner::DesktopApp {
                marker: Some(Box::new(marker))
            }
        );
    }

    #[test]
    fn marker_naming_another_path_is_stale_and_ignored() {
        let (root, home, copy) = desktop_fixture();
        let elsewhere = root.path().join("elsewhere").join("gents");
        write(&elsewhere, "other binary");
        write_marker(&copy, &sample_marker(&home, &elsewhere));

        assert_eq!(classify_path(&copy), InstallOwner::Manual);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_home_matches_by_canonical_runtime_path() {
        let root = tempfile::tempdir().expect("tempdir");
        let real_home = root.path().join("real-home");
        let copy = real_home.join("runtime").join("gents");
        write(&copy, "binary");
        let link_home = root.path().join("home-link");
        std::os::unix::fs::symlink(&real_home, &link_home).expect("symlink home");

        let via_link = link_home.join("runtime").join("gents");
        let marker = sample_marker(&link_home, &via_link);
        write_marker(&copy, &marker);

        let real_exe = fs::canonicalize(&copy).expect("canonical exe");
        assert_eq!(
            classify_path(&real_exe),
            InstallOwner::DesktopApp {
                marker: Some(Box::new(marker))
            }
        );
    }

    #[test]
    fn app_bundle_path_is_desktop_app_without_marker() {
        let path = Path::new("/Applications/Gents.app/Contents/MacOS/gents");
        assert_eq!(
            classify_install(path),
            InstallOwner::DesktopApp { marker: None }
        );
    }

    #[test]
    fn app_bundle_components_must_be_consecutive() {
        let path = Path::new("/Applications/Gents.app/Resources/Contents/tools/MacOS/gents");
        assert_eq!(classify_install(path), InstallOwner::Manual);
    }

    #[test]
    fn homebrew_cellar_paths_name_the_formula() {
        assert_eq!(
            classify_install(Path::new("/opt/homebrew/Cellar/gents/1.0/bin/gents")),
            InstallOwner::Homebrew {
                formula: Some("gents".to_owned())
            }
        );
        assert_eq!(
            classify_install(Path::new("/usr/local/Cellar/gents/1.2.3/bin/gents")),
            InstallOwner::Homebrew {
                formula: Some("gents".to_owned())
            }
        );
    }

    #[test]
    fn homebrew_fixed_roots_have_no_formula() {
        assert_eq!(
            classify_install(Path::new("/opt/homebrew/bin/gents")),
            InstallOwner::Homebrew { formula: None }
        );
        assert_eq!(
            classify_install(Path::new("/home/linuxbrew/.linuxbrew/bin/gents")),
            InstallOwner::Homebrew { formula: None }
        );
    }

    #[test]
    fn hand_copied_usr_local_bin_is_manual_even_though_it_is_a_brew_prefix_on_intel() {
        assert_eq!(
            classify_install(Path::new("/usr/local/bin/gents")),
            InstallOwner::Manual
        );
    }

    #[test]
    fn custom_cellar_roots_need_a_cellar_component() {
        assert_eq!(
            classify_install(Path::new("/srv/brew/bin/gents")),
            InstallOwner::Manual
        );
        assert_eq!(
            classify_install(Path::new("/srv/cellar/gents/1/bin/gents")),
            InstallOwner::Manual
        );
        assert_eq!(
            classify_install(Path::new("/srv/brew/Cellar/gents/1/bin/gents")),
            InstallOwner::Homebrew {
                formula: Some("gents".to_owned())
            }
        );
    }

    #[test]
    fn system_bin_directories_are_system_packages() {
        for path in ["/usr/bin/gents", "/usr/sbin/gents", "/bin/gents"] {
            assert_eq!(
                classify_install(Path::new(path)),
                InstallOwner::SystemPackage,
                "{path}"
            );
        }
    }

    #[test]
    fn system_package_rule_requires_the_direct_parent() {
        assert_eq!(
            classify_install(Path::new("/usr/bin/tools/gents")),
            InstallOwner::Manual
        );
    }

    #[test]
    fn cargo_home_and_usr_local_are_manual() {
        assert_eq!(
            classify_install(Path::new("/Users/me/.cargo/bin/gents")),
            InstallOwner::Manual
        );
        assert_eq!(
            classify_install(Path::new("/usr/local/bin/gents")),
            InstallOwner::Manual
        );
    }

    #[test]
    fn regular_file_outside_any_rule_is_manual() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = root
            .path()
            .join("usr")
            .join("local")
            .join("bin")
            .join("gents");
        write(&path, "binary");
        assert_eq!(classify_path(&path), InstallOwner::Manual);
    }

    #[test]
    fn canonicalize_failure_classifies_the_path_as_given() {
        assert_eq!(
            classify_path(Path::new("/opt/homebrew/Cellar/gents/1.0/bin/gents")),
            InstallOwner::Homebrew {
                formula: Some("gents".to_owned())
            }
        );
        assert_eq!(
            classify_path(Path::new("/usr/bin/gents-does-not-exist")),
            InstallOwner::SystemPackage
        );
        assert_eq!(
            classify_path(Path::new("relative/does/not/exist/gents")),
            InstallOwner::Manual
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_is_classified_by_its_canonical_target() {
        let root = tempfile::tempdir().expect("tempdir");
        let target = root
            .path()
            .join("Cellar")
            .join("gents")
            .join("1.0")
            .join("bin")
            .join("gents");
        write(&target, "binary");
        let link = root.path().join("gents");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");

        let via_link = classify_path(&link);
        assert_eq!(
            via_link,
            InstallOwner::Homebrew {
                formula: Some("gents".to_owned())
            }
        );
        assert_eq!(via_link, classify_path(&target));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_into_a_marked_copy_is_desktop_app_with_marker() {
        let (root, home, copy) = desktop_fixture();
        let marker = sample_marker(&home, &copy);
        write_marker(&copy, &marker);
        let link = root.path().join("bin").join("gents");
        fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");
        std::os::unix::fs::symlink(&copy, &link).expect("symlink");

        assert_eq!(
            classify_path(&link),
            InstallOwner::DesktopApp {
                marker: Some(Box::new(marker))
            }
        );
        assert_eq!(classify_path(&link), classify_path(&copy));
    }

    #[test]
    fn override_container_applies_to_the_running_binary_only() {
        let env = env_with_override("container");
        let image_binary = Path::new("/usr/local/bin/gents");
        assert_eq!(
            classify_current_exe_with(image_binary, &env),
            InstallOwner::Container
        );
        assert_eq!(classify_install(image_binary), InstallOwner::Manual);
        assert_eq!(classify_path(image_binary), InstallOwner::Manual);
    }

    #[test]
    fn classify_install_without_the_override_skips_rule_zero() {
        assert_eq!(
            classify_install(Path::new("/Users/me/.local/bin/gents")),
            InstallOwner::Manual
        );
        assert_eq!(
            classify_current_exe_with(
                Path::new("/Users/me/.local/bin/gents"),
                &OwnerEnv::default()
            ),
            InstallOwner::Manual
        );
    }

    #[test]
    fn every_override_spelling_is_honoured_and_unknown_values_fall_through() {
        let image_binary = Path::new("/usr/local/bin/gents");
        let cases = [
            ("desktop-app", InstallOwner::DesktopApp { marker: None }),
            ("homebrew", InstallOwner::Homebrew { formula: None }),
            ("system-package", InstallOwner::SystemPackage),
            ("container", InstallOwner::Container),
            ("manual", InstallOwner::Manual),
        ];
        for (value, expected) in cases {
            assert_eq!(
                classify_current_exe_with(image_binary, &env_with_override(value)),
                expected,
                "{value}"
            );
        }

        assert_eq!(
            classify_current_exe_with(Path::new("/usr/bin/gents"), &env_with_override("Container")),
            InstallOwner::SystemPackage
        );
    }

    #[test]
    fn override_does_not_relabel_other_binaries_on_path() {
        assert_eq!(
            classify_path(Path::new("/opt/homebrew/bin/gents")),
            InstallOwner::Homebrew { formula: None }
        );
    }

    #[test]
    fn unreadable_current_exe_uses_the_override_or_is_manual() {
        let err = || Err(io::Error::new(io::ErrorKind::NotFound, "no current exe"));
        assert_eq!(
            classify_current_exe_from(err(), &OwnerEnv::default()),
            InstallOwner::Manual
        );
        assert_eq!(
            classify_current_exe_from(err(), &env_with_override("container")),
            InstallOwner::Container
        );
    }

    #[test]
    fn incoming_temp_names_are_unique_across_threads() {
        let handles: Vec<_> = (0..4)
            .map(|_| std::thread::spawn(|| (0..50).map(|_| next_temp_seq()).collect::<Vec<_>>()))
            .collect();
        let mut all: Vec<u64> = handles
            .into_iter()
            .flat_map(|handle| handle.join().expect("thread"))
            .collect();
        let count = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), count);
    }

    #[test]
    fn incoming_temp_name_format_and_recognition() {
        let name = incoming_temp_name(OsStr::new("gents"), 4242, 7);
        assert_eq!(name.to_str(), Some("gents.incoming.4242.7"));
        assert!(is_incoming_temp_name(&name));
        assert!(is_incoming_temp_name(OsStr::new(
            "gents.install-owner.json.incoming.1.2"
        )));
        for not_ours in [
            "gents",
            "gents.incoming.x.1",
            "gents.incoming.1",
            ".incoming.1.2",
            "gents.incoming.1.2.3",
            "gents.incoming..2",
        ] {
            assert!(!is_incoming_temp_name(OsStr::new(not_ours)), "{not_ours}");
        }
    }
}
