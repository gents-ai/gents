use super::*;
use crate::test_support::StatusSupervisor as Fake;

const RUNNING: &str = "state = running\n\tpid = 4242\n";
const WAITING: &str = "state = waiting\n";
const EXITED_69: &str = "state = not running\n\truns = 3\n\tlast exit code = 69\n";
const RUNNING_WITH_PID: &str = "state = running\n\tpid = 7\n\truns = 3\n\tlast exit code = 69\n";

fn config(root: &Path) -> NativeServiceConfig {
    NativeServiceConfig {
        home: root.join("node"),
        executable: root.join("gents"),
        user_home: root.into(),
        service_config_dir: root.into(),
        search_path: Some("/bin".into()),
        associated_bundle_id: None,
        stderr_path: Some(root.join("stderr.log")),
    }
}

fn assert_running_implies_loaded(status: &NativeServiceStatus) {
    assert!(
        !status.running || status.job_loaded,
        "the supervisor reports a running job that is not loaded: {status:?}"
    );
}

fn supervised_status(
    config: NativeServiceConfig,
    platform: NativeServicePlatform,
    fake: Fake,
) -> NativeServiceStatus {
    let status = NativeServiceManager::with_runner(config, platform, fake)
        .status()
        .expect("status reads the fake supervisor");
    assert_running_implies_loaded(&status);
    status
}

struct Case {
    name: &'static str,
    platform: NativeServicePlatform,
    installed: bool,
    print: Option<&'static str>,
    active: &'static str,
    job_loaded: bool,
    running: bool,
}

fn cases() -> Vec<Case> {
    use NativeServicePlatform::{Linux, Macos};
    vec![
        Case {
            name: "macos loaded and running, definition not installed",
            platform: Macos,
            installed: false,
            print: Some(RUNNING),
            active: "",
            job_loaded: true,
            running: true,
        },
        Case {
            name: "macos loaded and waiting, definition not installed",
            platform: Macos,
            installed: false,
            print: Some(WAITING),
            active: "",
            job_loaded: true,
            running: false,
        },
        Case {
            name: "macos not loaded, definition not installed",
            platform: Macos,
            installed: false,
            print: None,
            active: "",
            job_loaded: false,
            running: false,
        },
        Case {
            name: "linux active, definition not installed",
            platform: Linux,
            installed: false,
            print: None,
            active: "active",
            job_loaded: false,
            running: false,
        },
        Case {
            name: "macos installed and running",
            platform: Macos,
            installed: true,
            print: Some(RUNNING),
            active: "",
            job_loaded: true,
            running: true,
        },
        Case {
            name: "macos installed and waiting",
            platform: Macos,
            installed: true,
            print: Some(WAITING),
            active: "",
            job_loaded: true,
            running: false,
        },
        Case {
            name: "macos installed and not loaded",
            platform: Macos,
            installed: true,
            print: None,
            active: "",
            job_loaded: false,
            running: false,
        },
        Case {
            name: "linux installed and active",
            platform: Linux,
            installed: true,
            print: None,
            active: "active",
            job_loaded: true,
            running: true,
        },
        Case {
            name: "linux installed and activating",
            platform: Linux,
            installed: true,
            print: None,
            active: "activating",
            job_loaded: true,
            running: false,
        },
        Case {
            name: "linux installed and inactive",
            platform: Linux,
            installed: true,
            print: None,
            active: "inactive",
            job_loaded: false,
            running: false,
        },
        Case {
            name: "linux installed and failed",
            platform: Linux,
            installed: true,
            print: None,
            active: "failed",
            job_loaded: false,
            running: false,
        },
    ]
}

#[test]
fn running_implies_job_loaded_in_every_status_constructor() {
    for case in cases() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        if case.installed {
            fs::write(
                config.definition_path(case.platform),
                render(case.platform, &config).unwrap(),
            )
            .unwrap();
        }
        let status = supervised_status(
            config,
            case.platform,
            Fake {
                print: case.print,
                active: case.active,
            },
        );
        assert_eq!(
            (status.installed, status.job_loaded, status.running),
            (case.installed, case.job_loaded, case.running),
            "{}",
            case.name
        );
    }
}

#[test]
fn a_macos_job_loaded_without_its_definition_is_reported_as_loaded() {
    let dir = tempfile::tempdir().unwrap();
    let status = supervised_status(
        config(dir.path()),
        NativeServicePlatform::Macos,
        Fake {
            print: Some(RUNNING),
            active: "",
        },
    );
    assert!(!status.installed);
    assert!(status.job_loaded);
    assert!(status.running);
}

#[test]
#[should_panic(expected = "a running job that is not loaded")]
fn the_fake_supervisor_rejects_a_running_job_that_is_not_loaded() {
    assert_running_implies_loaded(&NativeServiceStatus {
        installed: true,
        running: true,
        job_loaded: false,
        enabled: true,
        requires_approval: false,
        background_item: BackgroundItemStatus::Unavailable,
        failed: false,
        detail: None,
    });
}

fn launchd_definition(arguments: &[&str]) -> String {
    let arguments = arguments
        .iter()
        .map(|argument| format!("<string>{argument}</string>"))
        .collect::<String>();
    format!(
        "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>\
         <key>Label</key><string>{SERVICE_LABEL}</string>\
         <key>ProgramArguments</key><array>{arguments}</array>\
         </dict></plist>"
    )
}

#[test]
fn launchd_arguments_accepts_stock_and_custom_server_invocations() {
    let executable = "/opt/gents/bin/gents";
    let home = "/Users/operator/.gents";
    let registry = "https://registry.example";

    let accepted: Vec<Vec<&str>> = vec![
        vec![executable, "server", "--home", home],
        vec![executable, "server", "--home", home, SYSTEM_LOG_FLAG],
        vec![
            executable,
            "server",
            "--home",
            home,
            NO_KEYCHAIN_PROMPTS_FLAG,
        ],
        vec![
            executable,
            "server",
            "--home",
            home,
            NO_KEYCHAIN_PROMPTS_FLAG,
            SYSTEM_LOG_FLAG,
        ],
        vec![
            executable,
            "server",
            "--home",
            home,
            REGISTRY_FLAG,
            registry,
        ],
        vec![
            executable,
            "server",
            "--home",
            home,
            REGISTRY_FLAG,
            registry,
            SYSTEM_LOG_FLAG,
        ],
        vec![
            executable,
            "server",
            "--home",
            home,
            REGISTRY_FLAG,
            registry,
            NO_KEYCHAIN_PROMPTS_FLAG,
        ],
        vec![
            executable,
            "server",
            "--home",
            home,
            REGISTRY_FLAG,
            registry,
            NO_KEYCHAIN_PROMPTS_FLAG,
            SYSTEM_LOG_FLAG,
        ],
        vec![
            executable,
            "runtime",
            "server",
            "--home",
            home,
            "--http-addr",
            "0.0.0.0",
            "--http-port",
            "9191",
            "--p2p-transport",
            "pinc",
            "--p2p-bind-addr",
            "0.0.0.0",
            "--p2p-port",
            "9171",
            "--tool-ceiling",
            "readwrite",
            "--bash-mode",
            "unrestricted",
            "--enable-mcp",
            SYSTEM_LOG_FLAG,
        ],
        vec![
            executable,
            "runtime",
            "server",
            "--http-addr=127.0.0.1",
            "--home=/Users/operator/.gents",
            "--tool-ceiling=readwrite",
            "--bash-mode=workspace-write",
        ],
    ];
    for arguments in &accepted {
        let plist = launchd_definition(arguments);
        assert_eq!(
            launchd_arguments(&plist).expect("the definition is a foreground server invocation"),
            *arguments,
            "arguments: {arguments:?}"
        );
        assert_eq!(
            launchd_home(&plist).expect("the home flag is parsed"),
            home,
            "arguments: {arguments:?}"
        );
        assert_eq!(
            launchd_executable(&plist).expect("the executable is the first argument"),
            executable
        );
    }

    let rejected: Vec<Vec<&str>> = vec![
        vec![executable, "status", "--home", home],
        vec![executable, "runtime", "status", "--home", home],
        vec![executable, "runtime", "--home", home],
        vec![
            "/bin/sh",
            "-c",
            "gents server --home /Users/operator/.gents",
        ],
        vec![executable, "server", "--home"],
        vec![executable, "server", "--home", SYSTEM_LOG_FLAG],
        vec![executable, "server", "--home="],
        vec![executable, "server", "--home=-bad"],
        vec![executable, "server", "---home", home],
        vec![executable, "server", "--home", home, "--foo-"],
        vec![
            executable,
            "server",
            "--home",
            home,
            "--tool-ceiling",
            "unrestricted",
        ],
        vec![
            executable,
            "server",
            "--home",
            home,
            "--bash-mode",
            "invalid",
        ],
        vec![
            executable,
            "server",
            "--home",
            home,
            "--p2p-transport",
            "bogus",
        ],
        vec![executable, "server", "--home", home, "--enable-mcp=true"],
        vec![executable, "server", home],
        vec![executable, "runtime", "server"],
        vec![executable, "runtime", "server", "--http-port", "9191"],
        vec![executable, "server", "--home", home, "--home", home],
        vec![executable, "server", "--home", home, "extra-positional"],
        vec![
            executable,
            "server",
            "--home",
            home,
            SYSTEM_LOG_FLAG,
            "extra-positional",
        ],
        vec![
            executable,
            "runtime",
            "server",
            "--home",
            home,
            "--http-port",
            "9191",
            "extra-positional",
        ],
        vec!["", "server", "--home", home],
    ];
    for arguments in &rejected {
        assert!(
            launchd_arguments(&launchd_definition(arguments)).is_err(),
            "this definition must not parse: {arguments:?}"
        );
    }
}

#[test]
fn launchd_refresh_and_update_preserve_custom_server_flags_without_duplicating_system_log() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    fs::create_dir_all(&cfg.home).unwrap();
    let home = cfg.home.to_str().unwrap().to_owned();
    let executable = cfg.executable.to_str().unwrap().to_owned();
    let custom_args = [
        executable.as_str(),
        "runtime",
        "server",
        "--home",
        home.as_str(),
        SYSTEM_LOG_FLAG,
        "--http-addr",
        "0.0.0.0",
        "--http-port",
        "9191",
        "--tool-ceiling",
        "readwrite",
        "--bash-mode",
        "unrestricted",
    ];
    let custom_plist = launchd_definition(&custom_args);
    let path = cfg.definition_path(NativeServicePlatform::Macos);
    fs::write(&path, &custom_plist).unwrap();

    let manager = NativeServiceManager::with_runner(
        cfg.clone(),
        NativeServicePlatform::Macos,
        Fake {
            print: None,
            active: "",
        },
    );
    let (_, refreshed) = manager
        .refreshed_definition()
        .unwrap()
        .expect("refreshed definition");
    let refreshed_args = launchd_arguments(&refreshed).unwrap();
    assert_eq!(refreshed_args, custom_args);
    assert_eq!(
        refreshed_args
            .iter()
            .filter(|arg| arg.as_str() == SYSTEM_LOG_FLAG)
            .count(),
        1
    );

    let mut next_cfg = cfg;
    next_cfg.executable = dir.path().join("gents-next");
    let next_manager = NativeServiceManager::with_runner(
        next_cfg.clone(),
        NativeServicePlatform::Macos,
        Fake {
            print: None,
            active: "",
        },
    );
    let updated = next_manager
        .update_definition(custom_plist.as_bytes(), None)
        .unwrap();
    let updated_text = String::from_utf8(updated).unwrap();
    let updated_args = launchd_arguments(&updated_text).unwrap();
    assert_eq!(updated_args[0], next_cfg.executable.to_str().unwrap());
    assert_eq!(&updated_args[1..], &custom_args[1..]);
    assert_eq!(
        updated_args
            .iter()
            .filter(|arg| arg.as_str() == SYSTEM_LOG_FLAG)
            .count(),
        1
    );
}

#[test]
fn a_launchd_exit_of_69_is_a_key_refusal() {
    let exit = launchd_exit_failure(EXITED_69).expect("a stopped job reports its last exit");
    assert_eq!(exit.code, Some(STORE_KEY_UNAVAILABLE_EXIT_CODE));
    assert_eq!(exit.restarts, 2);
    assert!(!exit.clean);
    assert_eq!(exit.reason, "exited with code 69");
    assert_eq!(exit.refusal(), Some(ServiceRefusal::StoreKeyUnavailable));

    for code in [0, 1] {
        let print = format!("state = not running\n\truns = 3\n\tlast exit code = {code}\n");
        let exit = launchd_exit_failure(&print).expect("a stopped job reports its last exit");
        assert_eq!(exit.code, Some(code));
        assert_eq!(
            exit.refusal(),
            None,
            "exit code {code} is not a key refusal"
        );
    }
}

#[test]
fn a_running_job_with_a_pid_is_not_an_exit() {
    assert!(launchd_is_running(RUNNING_WITH_PID));
    assert_eq!(launchd_pid(RUNNING_WITH_PID), Some(7));
    assert!(
        launchd_exit_failure(RUNNING_WITH_PID).is_none(),
        "a job that is running has not exited"
    );

    let without_pid = "state = running\n\truns = 3\n\tlast exit code = 69\n";
    assert!(!launchd_is_running(without_pid));
    let exit = launchd_exit_failure(without_pid).expect("a job without a pid is not running");
    assert_eq!(exit.code, Some(STORE_KEY_UNAVAILABLE_EXIT_CODE));
}

/// `ServiceLifecycle.statusReport`, replayed against `status()` over a
/// supervisor holding a running job under the label: launchd keeps a job
/// loaded without its plist, systemd has no unit without its file.
#[test]
fn status_reports_match_lean() {
    use gents_lean_vocab::families::service_lifecycle_status_report as family;
    for case in family::cases::<String>() {
        let platform = if case.input.job_outlives_definition {
            NativeServicePlatform::Macos
        } else {
            NativeServicePlatform::Linux
        };
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let written = match case.input.definition.as_str() {
            "absent" => None,
            "here" => Some(config.clone()),
            "another" => {
                let mut other = config.clone();
                other.home = dir.path().join("other-node");
                fs::create_dir_all(&other.home).unwrap();
                Some(other)
            }
            other => panic!("unknown status definition {other}"),
        };
        if let Some(written) = written {
            fs::write(
                config.definition_path(platform),
                render(platform, &written).unwrap(),
            )
            .unwrap();
        }
        let status = supervised_status(
            config,
            platform,
            Fake {
                print: Some(RUNNING),
                active: "active",
            },
        );
        case.check(
            serde_json::from_value(serde_json::json!({
                "installed": status.installed,
                "reads_job": status.job_loaded && status.running,
            }))
            .unwrap(),
        );
    }
}
