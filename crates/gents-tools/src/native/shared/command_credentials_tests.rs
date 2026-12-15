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
    let paths = standard_runtime_credentials(home);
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
