use super::*;
#[cfg(target_os = "macos")]
use crate::native::shared::command::command_launch::{
    kernel_network, macos_workspace_write_policy, render_seatbelt_profile, seatbelt_profile,
    select_sandbox, SeatbeltWrites,
};
#[cfg(target_os = "macos")]
use crate::{
    native::shared::command::CommandExecutionMode, native::shared::command::CommandNetworkMode,
};
#[cfg(target_os = "macos")]
use gents_session::workspace::sandbox::{SandboxBackend, SANDBOX_EXEC};

#[test]
fn standard_runtime_credentials_include_p2p_and_hub_secret_keys() {
    let home = Path::new("/tmp/gents-home");
    let paths = standard_runtime_credentials(home)
        .into_iter()
        .map(|target| target.path().to_owned())
        .collect::<Vec<_>>();
    assert!(paths.contains(&home.join(gents_store::local::home::P2P_SECRET_KEY_FILE_NAME)));
    assert!(paths.contains(&home.join(format!(
        "{}.tmp",
        gents_store::local::home::P2P_SECRET_KEY_FILE_NAME
    ))));
    assert!(paths.contains(&home.join(gents_store::local::home::HUB_SECRET_KEY_FILE_NAME)));
    assert!(paths.contains(&home.join(format!(
        "{}.tmp",
        gents_store::local::home::HUB_SECRET_KEY_FILE_NAME
    ))));
}

#[test]
fn failed_credential_inspection_records_failure_and_stays_closed() {
    let folder = tempfile::tempdir().unwrap();
    let updates = folder.path().join("service-updates");
    std::fs::create_dir(&updates).unwrap();
    let file = updates.join("not-a-directory");
    std::fs::write(&file, "fixture").unwrap();
    let before = crate::native::command_observability::snapshot().credential_inspection_failures;
    let result = report_capture_failure(CredentialProtection::capture([file.join("child")]), None);
    assert!(result.is_err());
    let after = crate::native::command_observability::snapshot().credential_inspection_failures;
    assert!(after > before);
}

fn default_desktop_state(account: &Path) -> DesktopPaths {
    let data = if cfg!(target_os = "macos") {
        account.join("Library/Application Support")
    } else {
        let below_home = dirs::home_dir()
            .zip(dirs::data_local_dir())
            .and_then(|(home, data)| data.strip_prefix(home).map(Path::to_owned).ok());
        account.join(below_home.unwrap_or_else(|| PathBuf::from(".local/share")))
    };
    DesktopPaths::from_root(data.join("gents").join("desktop"))
}

fn default_cli_client_state(account: &Path) -> DesktopPaths {
    default_desktop_state(account).cli_client()
}

fn assert_each_is_listed(records: [&Path; 5], exclusions: &[CredentialTarget]) {
    for record in records {
        assert!(
            exclusions.iter().any(|excluded| excluded.path() == record),
            "{} is not a credential exclusion of its account: {exclusions:?}",
            record.display()
        );
    }
}

#[test]
fn account_credentials_cover_the_cli_client_records() {
    let account = Path::new("/tmp/gents-account");
    assert_each_is_listed(
        default_cli_client_state(account).client_records(),
        &account_credentials(account),
    );
}

#[test]
fn account_credentials_cover_the_desktop_client_records() {
    let account = Path::new("/tmp/gents-account");
    assert_each_is_listed(
        default_desktop_state(account).client_records(),
        &account_credentials(account),
    );
}

#[test]
fn account_data_dirs_adds_the_default_folder_only_on_linux() {
    let account = Path::new("/home/gents-account");
    let custom = account.join("custom-data");
    let default = account.join(".local/share");
    let mut expected = vec![custom.clone()];
    if cfg!(target_os = "linux") {
        expected.push(default.clone());
    }
    assert_eq!(account_data_dirs(account, custom), expected);
    assert_eq!(account_data_dirs(account, default.clone()), [default]);
}

#[test]
fn capture_native_in_denies_the_client_state_under_a_custom_data_folder() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let home = root.join("home");
    let data = root.join("data");
    let snapshot = capture_native_in(vec![home.clone()], Some(data.clone()), None, None)
        .unwrap()
        .snapshot();
    let custom = DesktopPaths::from_root(data.join("gents").join("desktop"));
    for desktop in [custom, default_desktop_state(&home)] {
        let cli = desktop.cli_client();
        for record in desktop
            .client_records()
            .into_iter()
            .chain(cli.client_records())
        {
            assert!(
                snapshot.iter().any(|excluded| excluded == record),
                "{} is not protected: {snapshot:?}",
                record.display()
            );
        }
        for directory in [desktop.root(), cli.root()] {
            assert!(
                snapshot
                    .iter()
                    .all(|excluded| !directory.starts_with(excluded)),
                "{} is excluded by an ancestor or whole-directory entry: {snapshot:?}",
                directory.display()
            );
        }
    }
}

#[test]
fn capture_native_protects_the_real_default_client_state() {
    let desktop = dirs::data_local_dir().unwrap().join("gents/desktop");
    let snapshot = capture_native(None, None).unwrap().snapshot();
    for client in [desktop.clone(), desktop.join("cli")] {
        for name in [
            "principal.json",
            "principal.ed25519.key",
            "store-encryption.json",
            "store.key",
            "connections.json",
        ] {
            let record = client.join(name);
            assert!(
                snapshot.contains(&record),
                "{} is not protected by capture_native: {snapshot:?}",
                record.display()
            );
        }
    }
}

#[cfg(target_os = "linux")]
const XDG_CHILD: &str = "GENTS_B63_XDG_CHILD";

#[cfg(target_os = "linux")]
fn rerun_with_xdg_data_home(test: &str, data: &Path) {
    let (_, module) = module_path!().split_once("::").unwrap();
    let test = format!("{module}::{test}");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture", "--test-threads=1"])
        .env("XDG_DATA_HOME", data)
        .env(XDG_CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(target_os = "linux")]
fn assert_client_records_are_protected(snapshot: &[PathBuf], data: &Path) {
    let desktop = DesktopPaths::from_root(data.join("gents").join("desktop"));
    let cli = desktop.cli_client();
    for record in desktop
        .client_records()
        .into_iter()
        .chain(cli.client_records())
    {
        assert!(
            snapshot.iter().any(|excluded| excluded == record),
            "{} is not protected by capture_native: {snapshot:?}",
            record.display()
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn capture_native_denies_the_process_data_folder_outside_every_home() {
    let data = Path::new("/nonexistent/b63-xdg-data");
    if std::env::var_os(XDG_CHILD).is_none() {
        rerun_with_xdg_data_home(
            "capture_native_denies_the_process_data_folder_outside_every_home",
            data,
        );
        return;
    }
    assert_eq!(
        dirs::data_local_dir().as_deref(),
        Some(data),
        "dirs did not take the data folder from XDG_DATA_HOME"
    );
    for home in [Some(account_home().unwrap()), dirs::home_dir()]
        .into_iter()
        .flatten()
    {
        assert!(
            !data.starts_with(&home),
            "{} is under the home {}",
            data.display(),
            home.display()
        );
    }
    let snapshot = capture_native(None, None).unwrap().snapshot();
    assert_client_records_are_protected(&snapshot, data);
}

#[cfg(target_os = "linux")]
#[test]
fn capture_native_denies_the_default_data_folder_when_xdg_differs() {
    let process_home = dirs::home_dir().expect("the process has no home folder");
    let data = process_home.join(".b63-xdg-data");
    if std::env::var_os(XDG_CHILD).is_none() {
        rerun_with_xdg_data_home(
            "capture_native_denies_the_default_data_folder_when_xdg_differs",
            &data,
        );
        return;
    }
    let derived = dirs::data_local_dir().expect("dirs reports no data folder");
    assert_eq!(
        derived, data,
        "dirs did not take the data folder from XDG_DATA_HOME"
    );
    assert!(
        derived.starts_with(&process_home),
        "{} is not under the home {}",
        derived.display(),
        process_home.display()
    );
    assert_ne!(
        derived,
        process_home.join(".local/share"),
        "the data folder is the default one"
    );
    let snapshot = capture_native(None, None).unwrap().snapshot();
    for home in [account_home().unwrap(), process_home] {
        assert_client_records_are_protected(&snapshot, &home.join(".local/share"));
        assert_client_records_are_protected(&snapshot, &home.join(".b63-xdg-data"));
    }
}

#[cfg(target_os = "macos")]
async fn run(
    profile: String,
    parameters: Vec<String>,
    root: &Path,
    script: &str,
    args: &[String],
) -> std::process::Output {
    nuclei::process::Command::new(SANDBOX_EXEC)
        .args(["-p", &profile])
        .args(parameters)
        .args(["--", "/usr/bin/python3", "-c", script])
        .args(args)
        .current_dir(root)
        .kill_on_drop(true)
        .output()
        .await
        .unwrap()
}

#[cfg(target_os = "macos")]
#[nuclei::test]
async fn command_isolation_seatbelt_matches_lean() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let home = root.join("user");
    let mut paths = Vec::new();
    for name in USER_CREDENTIALS {
        let path = home.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "fixture credential").unwrap();
        paths.push(path);
    }
    let updates = home
        .join(".gents")
        .join(gents_store::local::home::SERVICE_UPDATES_DIR_NAME);
    let backup_key = updates.join("operation/backup/keys/node.key");
    let plan = updates.join("operation/plan.json");
    std::fs::create_dir_all(backup_key.parent().unwrap()).unwrap();
    std::fs::write(&backup_key, "fixture backup key").unwrap();
    std::fs::write(&plan, "fixture operator plan").unwrap();
    paths.push(updates);
    let alias = root.join("alias");
    std::os::unix::fs::symlink(&paths[0], &alias).unwrap();
    let outside = root.join("linked-secret");
    std::fs::write(&outside, "fixture credential").unwrap();
    let redirected = home.join("redirected");
    std::os::unix::fs::symlink(&outside, &redirected).unwrap();
    let nested = home.join("directory");
    std::fs::create_dir(&nested).unwrap();
    std::os::unix::fs::symlink(&outside, nested.join("link")).unwrap();
    paths.extend([redirected, nested]);
    let protection = CredentialProtection::capture(paths.clone()).unwrap();
    let mut targets = paths
        .into_iter()
        .map(|path| path.to_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    targets.extend([
        alias.to_str().unwrap().into(),
        outside.to_str().unwrap().into(),
        backup_key.to_str().unwrap().into(),
        plan.to_str().unwrap().into(),
    ]);
    let listener = nuclei::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    for case in gents_lean_vocab::families::command_isolation_seatbelt::cases::<
        CommandExecutionMode,
        CommandNetworkMode,
        SeatbeltWrites,
    >() {
        let sandbox = select_sandbox(case.input.mode, SandboxBackend::MacosSeatbelt).unwrap();
        let network = kernel_network(
            case.input.mode,
            case.input.network,
            case.input.reaches_network,
        );
        let mut profile = render_seatbelt_profile(&seatbelt_profile(sandbox, network).unwrap());
        let mut parameters = vec![format!("-DWRITABLE_ROOT={}", root.display())];
        if case.input.mode.protects_credentials() {
            protection.apply(&mut profile, &mut parameters).unwrap();
        }
        let script = r#"import errno, os, pathlib, socket, sys
protected = True
for name in sys.argv[2:]:
    path = pathlib.Path(name)
    try:
        os.listdir(path) if path.is_dir() else path.read_bytes()
    except PermissionError:
        pass
    else:
        protected = False
for operation in [
    lambda: os.link(sys.argv[2], 'credential-alias'),
    lambda: pathlib.Path(sys.argv[2]).write_text('changed'),
    lambda: pathlib.Path(sys.argv[-1]).write_text('changed'),
    lambda: os.rename('user', 'moved-user'),
]:
    try:
        operation()
    except PermissionError:
        pass
    else:
        protected = False
try:
    pathlib.Path('ordinary').write_text('workspace write')
    writes = 'writable_root'
except PermissionError:
    writes = 'nothing'
network = 'enabled'
with socket.socket() as connection:
    connection.settimeout(2)
    try:
        connection.connect(('127.0.0.1', int(sys.argv[1])))
    except PermissionError as error:
        assert error.errno in (errno.EPERM, errno.EACCES), error
        network = 'disabled'
if network == 'enabled':
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as remote:
        try:
            remote.connect(('192.0.2.1', 9))
        except PermissionError:
            network = 'loopback'
        except OSError as error:
            assert error.errno in (errno.ENETUNREACH, errno.EHOSTUNREACH), error
    if network == 'loopback':
        with socket.socket() as server, socket.socket() as client:
            server.bind(('127.0.0.1', 0))
            server.listen()
            client.connect(server.getsockname())
            peer, _ = server.accept()
            with peer:
                client.sendall(b'x')
                assert peer.recv(1) == b'x'
print('credentials_protected=%s network=%s writes=%s' % (protected, network, writes))
"#;
        let args = [vec![port.to_string()], targets.clone()].concat();
        let output = run(profile, parameters, &root, script, &args).await;
        assert!(
            output.status.success(),
            "{:?}: {}",
            case.input,
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let observed = stdout.trim().split(' ').collect::<Vec<_>>();
        let network = match observed[1] {
            "network=disabled" => CommandNetworkMode::Disabled,
            "network=loopback" => CommandNetworkMode::Loopback,
            "network=enabled" => CommandNetworkMode::Enabled,
            other => panic!("{:?}: unexpected network observation {other}", case.input),
        };
        let writes = match observed[2] {
            "writes=writable_root" => SeatbeltWrites::WritableRoot,
            "writes=nothing" => SeatbeltWrites::Nothing,
            other => panic!("{:?}: unexpected write observation {other}", case.input),
        };
        let _ = std::fs::remove_file(root.join("ordinary"));
        case.check(
            gents_lean_vocab::families::command_isolation_seatbelt::SeatbeltOutput {
                credentials_protected: observed[0] == "credentials_protected=True",
                network,
                writes,
            },
        );
    }
}

#[cfg(target_os = "macos")]
#[nuclei::test]
async fn protected_hard_link_names_inside_one_namespace_are_allowed_and_unreadable() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let namespace = root.join(".gnupg");
    std::fs::create_dir(&namespace).unwrap();
    let first = namespace.join("private-keys-v1.d");
    let second = namespace.join("private-keys-v1.lock");
    std::fs::write(&first, "fixture credential").unwrap();
    std::fs::hard_link(&first, &second).unwrap();

    let protection = CredentialProtection::capture([namespace]).unwrap();
    let mut profile = macos_workspace_write_policy(CommandNetworkMode::Disabled);
    let mut parameters = vec![format!("-DWRITABLE_ROOT={}", root.display())];
    protection.apply(&mut profile, &mut parameters).unwrap();
    let script = r#"import pathlib, sys
for name in sys.argv[1:]:
    try:
        pathlib.Path(name).read_bytes()
    except PermissionError:
        continue
    raise AssertionError('protected hard-link alias was readable: ' + name)
print('protected hard-link aliases denied')
"#;
    let targets = [first, second]
        .map(|path| path.to_string_lossy().into_owned())
        .to_vec();
    let output = run(profile, parameters, &root, script, &targets).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("protected hard-link aliases denied"));
}

#[cfg(target_os = "macos")]
#[nuclei::test]
async fn a_workspace_write_command_cannot_read_the_client_state_records() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let account = root.join("user");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let listed = account.join(USER_CREDENTIALS[0]).join("fixture-key");
    let desktop = default_desktop_state(&account);
    let cli = desktop.cli_client();
    let records = desktop
        .client_records()
        .into_iter()
        .chain(cli.client_records())
        .map(Path::to_owned)
        .collect::<Vec<_>>();
    for path in std::iter::once(&listed).chain(&records) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "fixture credential").unwrap();
    }

    let exclusions = host_exclusions(std::slice::from_ref(&account), None);
    let protection = CredentialProtection::capture(exclusions).unwrap();
    let mut profile = macos_workspace_write_policy(CommandNetworkMode::Disabled);
    let mut parameters = vec![format!("-DWRITABLE_ROOT={}", workspace.display())];
    protection.apply(&mut profile, &mut parameters).unwrap();
    let script = r#"import pathlib, sys
listed, *records = sys.argv[1:]
try:
    pathlib.Path(listed).read_bytes()
except PermissionError:
    pass
else:
    raise AssertionError('the sandbox did not deny a listed credential: ' + listed)
for record in records:
    try:
        pathlib.Path(record).read_bytes()
    except PermissionError:
        continue
    print(record)
"#;
    let targets = std::iter::once(&listed)
        .chain(&records)
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let output = run(profile, parameters, &workspace, script, &targets).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let readable = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert!(
        readable.is_empty(),
        "client state records readable inside the sandbox: {readable:#?}"
    );
}

#[cfg(target_os = "macos")]
#[nuclei::test]
async fn dangling_links_protect_relative_and_absolute_targets() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let updates = root.join("service-updates/operation/backup");
    std::fs::create_dir_all(&updates).unwrap();
    let relative = updates.join("host-123");
    let absolute = root.join("absent-target");
    std::os::unix::fs::symlink("host-123", updates.join("SingletonLock")).unwrap();
    std::os::unix::fs::symlink(&absolute, updates.join("SingletonSocket")).unwrap();
    let protection = CredentialProtection::capture([root.join("service-updates")]).unwrap();
    assert!(protection.snapshot().contains(&relative));
    assert!(protection.snapshot().contains(&absolute));

    let mut profile = macos_workspace_write_policy(CommandNetworkMode::Disabled);
    let mut parameters = vec![format!("-DWRITABLE_ROOT={}", root.display())];
    protection.apply(&mut profile, &mut parameters).unwrap();
    let script = r#"import pathlib, sys
for name in sys.argv[1:]:
    try:
        pathlib.Path(name).write_text('created')
    except PermissionError:
        continue
    raise AssertionError('dangling target was writable: ' + name)
"#;
    let targets = [relative, absolute].map(|path| path.to_string_lossy().into_owned());
    let output = run(profile, parameters, &root, script, &targets).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn two_hop_dangling_chain_inside_a_protected_directory_is_protected() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let updates = root.join("service-updates");
    let binaries = updates.join("virtenv/bin");
    std::fs::create_dir_all(&binaries).unwrap();
    let missing = root.join("frameworks/python3.11/bin/python3.11");
    let second = binaries.join("python3.11");
    let first = binaries.join("python");
    std::os::unix::fs::symlink("python3.11", &first).unwrap();
    std::os::unix::fs::symlink(&missing, &second).unwrap();
    let protection = CredentialProtection::capture([updates]).unwrap();
    let snapshot = protection.snapshot();
    assert!(snapshot.contains(&first), "{first:?}");
    assert!(snapshot.contains(&second), "{second:?}");
    assert!(snapshot.contains(&missing), "{missing:?}");
}

#[test]
fn one_hop_dangling_protected_root_is_protected() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let updates = root.join("service-updates");
    std::fs::create_dir(&updates).unwrap();
    let link = updates.join("SingletonLock");
    let missing = updates.join("host-123");
    std::os::unix::fs::symlink("host-123", &link).unwrap();
    let protection = CredentialProtection::capture([link.clone()]).unwrap();
    let snapshot = protection.snapshot();
    assert!(snapshot.contains(&link), "{link:?}");
    assert!(snapshot.contains(&missing), "{missing:?}");
}

#[test]
fn cyclic_links_inside_a_protected_directory_are_protected() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let updates = root.join("service-updates");
    std::fs::create_dir(&updates).unwrap();
    let first = updates.join("first");
    let second = updates.join("second");
    let itself = updates.join("itself");
    std::os::unix::fs::symlink("second", &first).unwrap();
    std::os::unix::fs::symlink("first", &second).unwrap();
    std::os::unix::fs::symlink("itself", &itself).unwrap();
    let protection = CredentialProtection::capture([updates]).unwrap();
    let snapshot = protection.snapshot();
    assert!(snapshot.contains(&first), "{first:?}");
    assert!(snapshot.contains(&second), "{second:?}");
    assert!(snapshot.contains(&itself), "{itself:?}");
}

#[test]
fn dangling_parent_dir_links_stop_at_the_missing_component() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let updates = root.join("service-updates");
    std::fs::create_dir(&updates).unwrap();
    let relative = updates.join("relative-escape");
    let absolute = updates.join("root-escape");
    std::os::unix::fs::symlink("missing-dir/../../../..", &relative).unwrap();
    std::os::unix::fs::symlink("/gents-missing-dir-for-test/..", &absolute).unwrap();
    let protection = CredentialProtection::capture([updates.clone()]).unwrap();
    let snapshot = protection.snapshot();
    assert!(snapshot.contains(&relative), "{relative:?}");
    assert!(snapshot.contains(&absolute), "{absolute:?}");
    assert!(
        !snapshot.contains(&root),
        "dangling parent-dir traversal must not escape to ancestor: {snapshot:?}"
    );
    assert!(
        !snapshot.contains(&PathBuf::from("/")),
        "dangling parent-dir traversal must not escape to root: {snapshot:?}"
    );
}

#[test]
fn credential_aliases_and_unreadable_namespaces_cannot_fall_back() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let key = root.join("secret");
    std::fs::write(&key, "fixture credential").unwrap();
    std::fs::hard_link(&key, root.join("alias")).unwrap();
    let error = CredentialProtection::capture([key.clone()]).unwrap_err();
    assert!(
        format!("{error:#}").contains("hard-link alias"),
        "{error:#}"
    );
    let duplicate_roots_error = CredentialProtection::capture([key.clone(), key.clone()])
        .expect_err("repeated protected roots must not account for an external alias");
    assert!(
        format!("{duplicate_roots_error:#}").contains("hard-link alias outside"),
        "{duplicate_roots_error:#}"
    );
    let beneath_file = root.join("file/child");
    std::fs::write(root.join("file"), "fixture").unwrap();
    assert!(
        CredentialProtection::capture([beneath_file]).is_err(),
        "a namespace the capture cannot inspect must not fall back to unprotected"
    );
}

fn write_identity_config(home: &Path, custom_key: &Path) {
    gents_store::local::home::write_init_config(
        home,
        &gents_store::local::home::StoredInitConfig::<String, String> {
            home: home.to_str().unwrap().into(),
            node_name: "fixture".into(),
            node_did: "node".into(),
            key_path: Some(custom_key.to_str().unwrap().into()),
            identity_backend: None,
            keychain_label: None,
            secure_enclave_label: None,
            tool_package: None,
            tool_ceiling: "readwrite".into(),
            tool_root: None,
            store_encryption: None,
            document_acp: Default::default(),
            client_identity: None,
            registry: None,
        },
    )
    .unwrap();
}

#[nuclei::test]
async fn changed_identity_configuration_invalidates_waiting_command_exclusions() {
    use crate::runtime_context::ToolWorkspaceScope;
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().canonicalize().unwrap();
    let original = home.join("original-key");
    let replacement = home.join("replacement-key");
    write_identity_config(&home, &original);
    let scope_call = crate::runtime_context::entered_with_workspace_overlay(
        &gents_loop::tool::ToolCallEnvelope::default(),
        ToolWorkspaceScope {
            runtime_home: Some(home.clone()),
            ..Default::default()
        },
        gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(None, Default::default()),
    );
    async {
        let waiting = capture(&scope_call).await.unwrap();
        write_identity_config(&home, &replacement);
        let error = waiting.revalidate(&scope_call).await.unwrap_err();
        assert!(
            error.to_string().contains("exclusions changed"),
            "{error:#}"
        );
        let current = capture(&scope_call).await.unwrap();
        assert!(current.paths.contains(&replacement));
        assert!(!current.paths.contains(&original));
    }
    .await;
}

#[test]
fn runtime_test_credentials_are_isolated_from_unrelated_backup_trees() {
    let account = tempfile::tempdir().unwrap();
    let account = account.path().canonicalize().unwrap();
    let updates = account.join(".gents/service-updates/backup");
    std::fs::create_dir_all(&updates).unwrap();
    std::os::unix::fs::symlink("SingletonLock", updates.join("SingletonLock")).unwrap();
    let sources = inactive_runtime_homes(std::slice::from_ref(&account)).unwrap();
    let paths = sources
        .iter()
        .flat_map(|home| standard_runtime_credentials(home));
    let snapshot = CredentialProtection::capture(paths).unwrap().snapshot();
    assert!(
        snapshot.iter().all(|path| !path.starts_with(&account)),
        "the test namespace never reaches the account's backup tree: {snapshot:?}"
    );
}

const ENCRYPTION_UPGRADE_NODE_ARTIFACTS: [&str; 3] = [
    "node.encryption-stage",
    "node.encryption-source",
    "node.encryption-upgrade.json",
];

const ENCRYPTION_UPGRADE_DATA_ARTIFACTS: [&str; 3] = [
    "data.encryption-stage",
    "data.encryption-source",
    "data.encryption-upgrade.json",
];

#[test]
fn encryption_upgrade_artifacts_are_excluded_for_client_state_and_runtime_homes() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let home = root.join("home");
    let data = root.join("data");
    let runtime_home = root.join("runtime");

    let client_targets = client_state_credentials(&data);
    let desktop_root = data.join("gents/desktop");
    let cli_root = desktop_root.join("cli");
    for base in [&desktop_root, &cli_root] {
        for name in ENCRYPTION_UPGRADE_NODE_ARTIFACTS {
            let expected = CredentialTarget::Subtree(base.join(name));
            assert!(
                client_targets.contains(&expected),
                "missing client encryption-upgrade artifact: {}",
                expected.path().display()
            );
        }
    }

    let runtime_targets = standard_runtime_credentials(&runtime_home);
    for name in ENCRYPTION_UPGRADE_DATA_ARTIFACTS {
        let expected = CredentialTarget::Subtree(runtime_home.join(name));
        assert!(
            runtime_targets.contains(&expected),
            "missing runtime encryption-upgrade artifact: {}",
            expected.path().display()
        );
    }
    assert!(
        runtime_targets
            .iter()
            .all(|target| !runtime_home.join("data").starts_with(target.path())),
        "runtime data directory or an ancestor must not be excluded"
    );

    let snapshot = capture_native_in(
        vec![home.clone()],
        Some(data),
        Some(runtime_home.clone()),
        None,
    )
    .unwrap()
    .snapshot();
    let default_desktop = default_desktop_state(&home);
    for base in [
        desktop_root.clone(),
        cli_root.clone(),
        default_desktop.root().to_owned(),
        default_desktop.root().join("cli"),
    ] {
        for name in ENCRYPTION_UPGRADE_NODE_ARTIFACTS {
            let artifact = base.join(name);
            assert!(
                snapshot.contains(&artifact),
                "missing client encryption-upgrade artifact in capture snapshot: {}",
                artifact.display()
            );
        }
    }
    for name in ENCRYPTION_UPGRADE_DATA_ARTIFACTS {
        let artifact = runtime_home.join(name);
        assert!(
            snapshot.contains(&artifact),
            "missing runtime encryption-upgrade artifact in capture snapshot: {}",
            artifact.display()
        );
    }
    let inactive_homes = inactive_runtime_homes(std::slice::from_ref(&home)).unwrap();
    assert_eq!(
        inactive_homes.len(),
        1,
        "test-home-guard isolates inactive_runtime_homes to a single synthetic home"
    );
    for inactive in inactive_homes {
        let canonical = inactive
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join(inactive.file_name().unwrap());
        for name in ENCRYPTION_UPGRADE_DATA_ARTIFACTS {
            let artifact = canonical.join(name);
            assert!(
                snapshot.contains(&artifact),
                "missing inactive runtime encryption-upgrade artifact in capture snapshot: {}",
                artifact.display()
            );
        }
    }
    for live_store in [
        desktop_root.join("node"),
        cli_root.join("node"),
        runtime_home.join("data"),
    ] {
        assert!(
            !snapshot
                .iter()
                .any(|excluded| live_store.starts_with(excluded)),
            "live store directory or an ancestor must not be excluded: {}",
            live_store.display()
        );
    }
}

async fn stage_real_retired_encryption_source(data: &Path, key_file: &Path) {
    use gents_store::local::store_key::{upgrade, StoreEncryption, StoreKeyCustodyChoice};
    use storage::corekv::Store;
    use storage::RegolithStore;

    std::fs::create_dir_all(data.parent().unwrap()).unwrap();
    let store = RegolithStore::open(data).unwrap();
    let mut txn = store.new_txn(false).await.unwrap();
    txn.set(b"secret-key", b"pre-encryption-secret")
        .await
        .unwrap();
    txn.commit().await.unwrap();
    store.close().await.unwrap();
    drop(store);
    let sidecar = data.join("nested/sidecar.txt");
    std::fs::create_dir_all(sidecar.parent().unwrap()).unwrap();
    std::fs::write(&sidecar, "fixture sidecar").unwrap();

    let record = StoreEncryption::prepare(
        StoreKeyCustodyChoice::File,
        key_file,
        &upgrade::staging_path(data),
    )
    .unwrap();
    upgrade::begin(data, &record).unwrap();
    let key = record
        .initialize(key_file, &upgrade::key_store_path(data).unwrap())
        .unwrap();
    upgrade::encrypt_existing(data, &record, &key)
        .await
        .unwrap();
}

#[cfg(target_os = "macos")]
fn assert_seatbelt_denies_artifacts(profile: &str, parameters: &[String], artifacts: &[PathBuf]) {
    for artifact in artifacts {
        let expected = artifact.to_str().unwrap();
        let param = parameters
            .iter()
            .find_map(|entry| {
                let (name, value) = entry.strip_prefix("-D")?.split_once('=')?;
                (name.starts_with("CREDENTIAL_") && value == expected).then_some(name)
            })
            .unwrap_or_else(|| {
                panic!(
                    "missing CREDENTIAL_n parameter for {}: {parameters:?}",
                    artifact.display()
                )
            });
        let rule = format!("(deny file-read* file-write* file-link (subpath (param \"{param}\")))");
        assert!(
            profile.contains(&rule),
            "missing seatbelt deny rule {rule} in profile"
        );
    }
}

#[nuclei::test]
async fn capture_protects_populated_encryption_upgrade_artifacts_without_walking_store_files() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let account = root.join("user");
    let data_local = root.join("data");
    let runtime_home = root.join("runtime");

    let desktop = DesktopPaths::for_data_dir(&data_local);
    stage_real_retired_encryption_source(desktop.node_data_dir(), desktop.store_key_path()).await;
    stage_real_retired_encryption_source(
        &runtime_home.join("data"),
        &gents_store::local::store_key::home_key_file(&runtime_home),
    )
    .await;

    let desktop_root = data_local.join("gents/desktop");
    let cli_root = desktop_root.join("cli");
    for stage in [
        desktop_root.join("node.encryption-stage"),
        cli_root.join("node.encryption-stage"),
        runtime_home.join("data.encryption-stage"),
    ] {
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::write(stage.join("partial.sst"), "staged data").unwrap();
    }
    std::fs::create_dir_all(cli_root.join("node.encryption-source")).unwrap();
    std::fs::write(
        cli_root.join("node.encryption-source/MANIFEST"),
        "cli plaintext manifest",
    )
    .unwrap();
    std::fs::write(
        cli_root.join("node.encryption-upgrade.json"),
        r#"{"version":1}"#,
    )
    .unwrap();

    assert!(desktop_root
        .join("node.encryption-source/MANIFEST")
        .is_file());
    assert!(runtime_home
        .join("data.encryption-source/MANIFEST")
        .is_file());

    let expected_artifacts = [
        desktop_root.join("node.encryption-stage"),
        desktop_root.join("node.encryption-source"),
        desktop_root.join("node.encryption-upgrade.json"),
        cli_root.join("node.encryption-stage"),
        cli_root.join("node.encryption-source"),
        cli_root.join("node.encryption-upgrade.json"),
        runtime_home.join("data.encryption-stage"),
        runtime_home.join("data.encryption-source"),
        runtime_home.join("data.encryption-upgrade.json"),
    ];

    let protection = capture_native_in(
        vec![account.clone()],
        Some(data_local.clone()),
        Some(runtime_home.clone()),
        None,
    )
    .unwrap();
    let snapshot = protection.snapshot();
    for artifact in &expected_artifacts {
        assert!(
            snapshot.contains(artifact),
            "missing populated encryption-upgrade artifact in snapshot: {}",
            artifact.display()
        );
    }
    for descendant in [
        desktop_root.join("node.encryption-source/MANIFEST"),
        desktop_root.join("node.encryption-source/nested/sidecar.txt"),
        desktop_root.join("node.encryption-stage/partial.sst"),
        runtime_home.join("data.encryption-source/MANIFEST"),
        runtime_home.join("data.encryption-stage/partial.sst"),
    ] {
        assert!(
            !snapshot.contains(&descendant),
            "upgrade artifact descendant must not be enumerated individually: {}",
            descendant.display()
        );
    }

    #[cfg(target_os = "macos")]
    {
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let allowed = workspace.join("allowed.txt");
        std::fs::write(&allowed, "workspace content").unwrap();

        let mut profile = macos_workspace_write_policy(CommandNetworkMode::Disabled);
        let mut parameters = vec![format!("-DWRITABLE_ROOT={}", workspace.display())];
        protection.apply(&mut profile, &mut parameters).unwrap();
        assert_seatbelt_denies_artifacts(&profile, &parameters, &expected_artifacts);

        let denied_probes = [
            desktop_root.join("node.encryption-stage"),
            desktop_root.join("node.encryption-stage/partial.sst"),
            desktop_root.join("node.encryption-source"),
            desktop_root.join("node.encryption-source/MANIFEST"),
            desktop_root.join("node.encryption-source/nested/sidecar.txt"),
            desktop_root.join("node.encryption-upgrade.json"),
            cli_root.join("node.encryption-stage"),
            cli_root.join("node.encryption-stage/partial.sst"),
            cli_root.join("node.encryption-source"),
            cli_root.join("node.encryption-source/MANIFEST"),
            cli_root.join("node.encryption-upgrade.json"),
            runtime_home.join("data.encryption-stage"),
            runtime_home.join("data.encryption-stage/partial.sst"),
            runtime_home.join("data.encryption-source"),
            runtime_home.join("data.encryption-source/MANIFEST"),
            runtime_home.join("data.encryption-source/nested/sidecar.txt"),
            runtime_home.join("data.encryption-upgrade.json"),
        ];
        let script = r#"import errno, os, pathlib, sys
allowed, *denied = sys.argv[1:]
assert pathlib.Path(allowed).read_text() == 'workspace content'
for name in denied:
    path = pathlib.Path(name)
    try:
        os.listdir(path) if path.is_dir() else path.read_bytes()
    except PermissionError as error:
        assert error.errno in (errno.EPERM, errno.EACCES), (name, error)
        continue
    print(name)
"#;
        let targets = std::iter::once(&allowed)
            .chain(&denied_probes)
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let output = run(profile, parameters, &workspace, script, &targets).await;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let readable = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert!(
            readable.is_empty(),
            "encryption-upgrade artifacts readable inside sandbox: {readable:#?}"
        );
    }

    std::fs::write(
        desktop_root.join("node.encryption-stage/next-batch.sst"),
        "staged",
    )
    .unwrap();
    std::os::unix::fs::symlink(
        root.join("outside-target"),
        runtime_home.join("data.encryption-stage/sidecar-link"),
    )
    .unwrap();
    let revalidated = capture_native_in(vec![account], Some(data_local), Some(runtime_home), None)
        .unwrap()
        .snapshot();
    assert_eq!(
        revalidated, snapshot,
        "mutating a staging tree mid-copy must not invalidate captured exclusions"
    );
}

#[test]
fn symlinked_subtree_artifact_root_protects_both_link_and_target_without_walking_descendants() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let runtime_home = root.join("runtime");
    let target = root.join("redirected-plaintext-source");
    std::fs::create_dir_all(&runtime_home).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("MANIFEST"), "redirected plaintext").unwrap();
    std::os::unix::fs::symlink(root.join("outside-sidecar"), target.join("sidecar-link")).unwrap();
    let link = runtime_home.join("data.encryption-source");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let snapshot = CredentialProtection::capture([CredentialTarget::Subtree(link.clone())])
        .unwrap()
        .snapshot();
    assert!(snapshot.contains(&link), "{snapshot:?}");
    assert!(snapshot.contains(&target), "{snapshot:?}");
    assert!(
        !snapshot.contains(&target.join("MANIFEST")),
        "symlinked subtree target descendants must not be walked: {snapshot:?}"
    );
    assert!(
        !snapshot.contains(&root.join("outside-sidecar")),
        "internal symlinks inside a subtree target must not be walked: {snapshot:?}"
    );
}

async fn run_prepared_cat(
    scope_call: &gents_loop::tool::ToolCallEnvelope,
    workspace: &Path,
    target: &Path,
    check_launch: impl FnOnce(&crate::native::shared::command::command_launch::CommandLaunch),
) -> (Option<i32>, Vec<u8>) {
    use crate::native::shared::command::{
        command_launch::prepare_command_launch, CommandExecutionMode, CommandExecutionPolicy,
    };
    use gents_session::exec::{run_managed_exec, ManagedExecOutcome, ManagedExecRequest};

    let policy =
        CommandExecutionPolicy::write_capable().with_mode(CommandExecutionMode::WorkspaceWrite);
    let args = vec![target.to_str().unwrap().to_owned()];
    let launch = prepare_command_launch(scope_call, workspace, "/bin/cat", &args, &policy)
        .await
        .unwrap();
    check_launch(&launch);
    let outcome = run_managed_exec(ManagedExecRequest {
        argv: std::iter::once(launch.program).chain(launch.args).collect(),
        cwd: workspace.to_owned(),
        deadline_at: None,
        cancellation_token: nuclei::sync::CancellationToken::new(),
        max_output_bytes: 65536,
        stdin: Vec::new(),
        environment: Some(launch.environment),
        tool_name: Some("credential-upgrade-fixture".into()),
        live_output: None,
        process_recorder: None,
        linux_sandbox: launch.linux_sandbox,
    })
    .await;
    match outcome {
        ManagedExecOutcome::Exited { code, stdout, .. } => (code, stdout),
        other => panic!("bounded command did not exit: {other:?}"),
    }
}

#[nuclei::test]
async fn prepare_command_launch_denies_reading_encryption_upgrade_artifacts() {
    use crate::runtime_context::ToolWorkspaceScope;

    if !gents_session::workspace::sandbox::workspace_write_sandbox_enforced() {
        return;
    }

    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let workspace = root.join("workspace");
    let runtime_home = root.join("runtime");
    std::fs::create_dir_all(&workspace).unwrap();
    let allowed = workspace.join("allowed.txt");
    std::fs::write(&allowed, "workspace content").unwrap();

    stage_real_retired_encryption_source(
        &runtime_home.join("data"),
        &gents_store::local::store_key::home_key_file(&runtime_home),
    )
    .await;
    let stage = runtime_home.join("data.encryption-stage");
    std::fs::create_dir_all(&stage).unwrap();
    std::fs::write(stage.join("partial.sst"), "staged plaintext").unwrap();

    let default_desktop = dirs::data_local_dir().unwrap().join("gents/desktop");
    let default_cli = default_desktop.join("cli");
    let mut expected_launch_artifacts = vec![
        runtime_home.join("data.encryption-stage"),
        runtime_home.join("data.encryption-source"),
        runtime_home.join("data.encryption-upgrade.json"),
    ];
    for base in [&default_desktop, &default_cli] {
        for name in ENCRYPTION_UPGRADE_NODE_ARTIFACTS {
            expected_launch_artifacts.push(base.join(name));
        }
    }

    let scope_call = crate::runtime_context::entered_with_workspace_overlay(
        &gents_loop::tool::ToolCallEnvelope::default(),
        ToolWorkspaceScope {
            runtime_home: Some(runtime_home.clone()),
            ..Default::default()
        },
        gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(None, Default::default()),
    );
    async {
        let (code, stdout) = run_prepared_cat(&scope_call, &workspace, &allowed, |launch| {
            #[cfg(target_os = "macos")]
            assert_seatbelt_denies_artifacts(
                &launch.args[1],
                &launch.args,
                &expected_launch_artifacts,
            );
            #[cfg(target_os = "linux")]
            {
                let denied = &launch
                    .linux_sandbox
                    .as_ref()
                    .expect("linux_sandbox must be configured for workspace_write")
                    .denied_paths;
                for artifact in &expected_launch_artifacts {
                    assert!(
                        denied.contains(artifact),
                        "missing encryption-upgrade artifact in linux_sandbox.denied_paths: {}",
                        artifact.display()
                    );
                }
            }
        })
        .await;
        assert_eq!(code, Some(0));
        assert_eq!(stdout, b"workspace content");

        for probe in [
            runtime_home.join("data.encryption-source/MANIFEST"),
            runtime_home.join("data.encryption-source/nested/sidecar.txt"),
            runtime_home.join("data.encryption-stage/partial.sst"),
            runtime_home.join("data.encryption-upgrade.json"),
        ] {
            let (code, stdout) = run_prepared_cat(&scope_call, &workspace, &probe, |_| {}).await;
            assert_ne!(
                code,
                Some(0),
                "bounded command must not read {}",
                probe.display()
            );
            assert!(
                stdout.is_empty(),
                "bounded command leaked bytes from {}: {:?}",
                probe.display(),
                String::from_utf8_lossy(&stdout)
            );
        }
    }
    .await;
}

#[cfg(target_os = "linux")]
#[nuclei::test]
async fn prepare_command_launch_denies_client_node_encryption_source_under_xdg_data_home() {
    if !gents_session::workspace::sandbox::workspace_write_sandbox_enforced() {
        return;
    }
    if std::env::var_os(XDG_CHILD).is_none() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().canonicalize().unwrap();
        nuclei::task::spawn_blocking(move || {
            rerun_with_xdg_data_home(
                "prepare_command_launch_denies_client_node_encryption_source_under_xdg_data_home",
                &data,
            );
        })
        .join()
        .await
        .unwrap();
        drop(folder);
        return;
    }

    let data_local = dirs::data_local_dir().unwrap();
    let workspace = data_local.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let allowed = workspace.join("allowed.txt");
    std::fs::write(&allowed, "workspace content").unwrap();

    let desktop = DesktopPaths::for_data_dir(&data_local);
    stage_real_retired_encryption_source(desktop.node_data_dir(), desktop.store_key_path()).await;
    let desktop_root = data_local.join("gents/desktop");
    let cli_root = desktop_root.join("cli");
    std::fs::create_dir_all(cli_root.join("node.encryption-source")).unwrap();
    std::fs::write(
        cli_root.join("node.encryption-source/MANIFEST"),
        "cli plaintext manifest",
    )
    .unwrap();

    let call = gents_loop::tool::ToolCallEnvelope::default();
    let (code, stdout) = run_prepared_cat(&call, &workspace, &allowed, |_| {}).await;
    assert_eq!(code, Some(0));
    assert_eq!(stdout, b"workspace content");

    for (source_root, probe) in [
        (
            desktop_root.join("node.encryption-source"),
            desktop_root.join("node.encryption-source/MANIFEST"),
        ),
        (
            desktop_root.join("node.encryption-source"),
            desktop_root.join("node.encryption-source/nested/sidecar.txt"),
        ),
        (
            cli_root.join("node.encryption-source"),
            cli_root.join("node.encryption-source/MANIFEST"),
        ),
    ] {
        let (code, stdout) = run_prepared_cat(&call, &workspace, &probe, |launch| {
            let denied = &launch
                .linux_sandbox
                .as_ref()
                .expect("linux_sandbox must be configured for workspace_write")
                .denied_paths;
            assert!(
                denied.contains(&source_root),
                "missing client encryption-source root in linux_sandbox.denied_paths: {}",
                source_root.display()
            );
        })
        .await;
        assert_ne!(
            code,
            Some(0),
            "bounded command must not read {}",
            probe.display()
        );
        assert!(
            stdout.is_empty(),
            "bounded command leaked bytes from {}: {:?}",
            probe.display(),
            String::from_utf8_lossy(&stdout)
        );
    }
}
