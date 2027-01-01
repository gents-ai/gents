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
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let p2p_tmp = home.join(format!(
        "{}.0123456789abcdef0123456789abcdef.tmp",
        gents_store::local::home::P2P_SECRET_KEY_FILE_NAME
    ));
    let hub_tmp = home.join(format!(
        "{}.fedcba9876543210fedcba9876543210.tmp",
        gents_store::local::home::HUB_SECRET_KEY_FILE_NAME
    ));
    std::fs::write(&p2p_tmp, [0_u8; 64]).unwrap();
    std::fs::write(&hub_tmp, [0_u8; 64]).unwrap();
    let paths = standard_runtime_credentials(home).unwrap();
    assert!(paths.contains(&home.join(gents_store::local::home::P2P_SECRET_KEY_FILE_NAME)));
    assert!(paths.contains(&p2p_tmp));
    assert!(paths.contains(&home.join(gents_store::local::home::HUB_SECRET_KEY_FILE_NAME)));
    assert!(paths.contains(&hub_tmp));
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

fn assert_each_is_listed(records: [&Path; 5], exclusions: &[PathBuf]) {
    for record in records {
        assert!(
            exclusions.iter().any(|excluded| excluded == record),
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
                snapshot.iter().all(|excluded| excluded != directory),
                "{} is excluded as a whole directory: {snapshot:?}",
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

#[test]
fn a_linked_settings_file_is_kept_and_nothing_it_leads_to_is_excluded() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let settings = root.join("shell.json");
    let kept = root.join("folder");
    std::fs::create_dir(&kept).unwrap();
    std::fs::write(root.join("file"), "in the way").unwrap();
    for target in [
        root.join("file"),
        root.join("missing"),
        root.join("file/below"),
        kept.clone(),
        PathBuf::from("/dev/null"),
    ] {
        std::os::unix::fs::symlink(&target, &settings).unwrap();
        let protection = CredentialProtection::capture([settings.clone()]).unwrap();
        assert_eq!(protection.snapshot(), Vec::<PathBuf>::new(), "{target:?}");
        assert_eq!(protection.kept, BTreeSet::from([settings.clone()]));
        std::fs::remove_file(&settings).unwrap();
    }

    // Under another name a link is a credential like any other.
    let other = root.join("other");
    std::os::unix::fs::symlink(&kept, &other).unwrap();
    let protection = CredentialProtection::capture([other]).unwrap();
    assert!(protection.snapshot().contains(&kept));
}

#[test]
fn command_access_to_kept_names_conforms_to_the_model() {
    use gents_lean_vocab::families::tool_policy_operator_paths_command_access as family;
    family::replay(|input| {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let name = root.join(if input.shell_settings {
            "shell.json"
        } else {
            "credential"
        });
        let target = root.join("target");
        std::fs::write(&target, "led to").unwrap();
        if input.linked {
            std::os::unix::fs::symlink(&target, &name).unwrap();
        } else {
            std::fs::write(&name, "kept").unwrap();
        }
        let protection = CredentialProtection::capture([name.clone()]).unwrap();
        let denied = protection.snapshot();
        family::CommandAccess {
            uses_target: input.linked && !denied.contains(&target),
            replaces_name: !denied.contains(&name) && !protection.kept.contains(&name),
        }
    });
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
        .flat_map(|home| standard_runtime_credentials(home).unwrap());
    let snapshot = CredentialProtection::capture(paths).unwrap().snapshot();
    assert!(
        snapshot.iter().all(|path| !path.starts_with(&account)),
        "the test namespace never reaches the account's backup tree: {snapshot:?}"
    );
}
