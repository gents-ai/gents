use clap::error::ErrorKind;
use clap::CommandFactory;

use super::*;

fn parse_init(extra: &[&str]) -> InitArgs {
    let mut argv = vec!["gents", "init"];
    argv.extend_from_slice(extra);
    let cli = Cli::try_parse_from(argv).expect("init should parse");
    match cli.command {
        Some(Command::Init(args)) => args,
        _ => panic!("expected `init`"),
    }
}

#[test]
fn init_uses_the_runtime_backend_defaults_and_preserves_overrides() {
    let defaults = parse_init(&[]);
    assert_eq!(defaults.max_concurrent, None);
    assert_eq!(
        defaults.max_queue_depth,
        gents_documents::inference_defaults::DEFAULT_MAX_QUEUE_DEPTH
    );
    let explicit = parse_init(&["--max-concurrent", "7", "--max-queue-depth", "0"]);
    assert_eq!(explicit.max_concurrent, Some(7));
    assert_eq!(explicit.max_queue_depth, 0);
}

#[test]
fn system_keychain_identity_is_selectable_for_init_and_provision() {
    let init = parse_init(&[
        "--identity-only",
        "--identity-backend",
        "macos-system-keychain",
        "--keychain-label",
        "fixture",
    ]);
    assert_eq!(
        init.identity_backend,
        IdentityBackendArg::MacosSystemKeychain
    );
    assert_eq!(init.keychain_label.as_deref(), Some("fixture"));

    let cli = Cli::try_parse_from([
        "gents",
        "runtime",
        "provision",
        "--root",
        "/tmp/root",
        "--bootstrap-macos-system-keychain",
        "--keychain-label",
        "fixture",
    ])
    .expect("provision should parse");
    let Some(Command::Runtime {
        command: RuntimeCommand::Provision(args),
    }) = cli.command
    else {
        panic!("expected `runtime provision`");
    };
    assert!(args.bootstrap_macos_system_keychain);
    assert_eq!(args.keychain_label.as_deref(), Some("fixture"));
}

#[test]
fn pairing_reader_commands_require_a_physical_document_and_reason() {
    let base = [
        "gents",
        "runtime",
        "p2p",
        "pairings",
        "grant-reader",
        "--observation",
        "applied",
        "--doc-id",
        "physical-document",
        "--reason",
        "tool-view",
        "--agent-did",
        "did:key:agent",
    ];
    let cli = Cli::try_parse_from(base).expect("scoped reader command should parse");
    let Some(Command::Runtime {
        command:
            RuntimeCommand::P2p {
                command:
                    P2pCommand::Pairings {
                        command: P2pPairingsCommand::GrantReader(args),
                    },
            },
    }) = cli.command
    else {
        panic!("expected a pairing reader grant")
    };
    assert_eq!(args.doc_id, "physical-document");
    assert!(matches!(args.observation, PairingObservationArg::Applied));
    assert!(matches!(args.reason, PairingReadReasonArg::ToolView));
    assert!(Cli::try_parse_from([
        "gents",
        "runtime",
        "p2p",
        "pairings",
        "revoke-reader",
        "--observation",
        "desired",
        "--agent-did",
        "did:key:agent",
    ])
    .is_err());
}

#[test]
fn grouped_commands_parse() {
    const PATHS: &[&[&str]] = &[
        &["acp"],
        &["status"],
        &["migrate"],
        &["sessions", "list"],
        &["sessions", "show"],
        &["sessions", "fork"],
        &["automation", "goal"],
        &["automation", "task"],
        &["automation", "job"],
        &["accounts", "login", "codex"],
        &["accounts", "login", "grok"],
        &["accounts", "login", "claude"],
        &["accounts", "login", "claude-gateway"],
        &["accounts", "login", "cloud"],
        &["accounts", "probe", "codex"],
        &["accounts", "probe", "grok"],
        &["accounts", "list"],
        &["accounts", "label"],
        &["accounts", "disable"],
        &["accounts", "remove"],
        &["config", "agent"],
        &["config", "tools", "explain"],
        &["config", "tools", "set"],
        &["config", "mcp", "register"],
        &["config", "mcp", "probe"],
        &["config", "mcp", "list"],
        &["config", "pack", "plugin"],
        &["config", "pack", "ux"],
        &["runtime", "server"],
        &["runtime", "service"],
        &["runtime", "provision"],
        &["runtime", "reset"],
        &["runtime", "diagnose"],
        &["runtime", "p2p"],
        &["runtime", "desktop"],
        &["runtime", "version"],
        &["utils", "data", "query"],
        &["utils", "debug", "request"],
        &["utils", "eval"],
        &["utils", "optimization"],
        &["init"],
        &["prepare-runtime"],
    ];
    for path in PATHS {
        let argv = [&["gents"], *path, &["--help"]].concat();
        let Err(error) = Cli::try_parse_from(argv) else {
            panic!("{path:?} --help should stop at help");
        };
        assert_eq!(error.kind(), ErrorKind::DisplayHelp, "{path:?}");
    }
}

#[test]
fn print_sends_one_message_to_the_chosen_agent() {
    let cli = Cli::try_parse_from(["gents", "-p", "hi", "--agent", "a"]).expect("-p parses");
    assert_eq!(cli.print.as_deref(), Some("hi"));
    assert_eq!(cli.agent.as_deref(), Some("a"));
    assert!(cli.command.is_none());
    let cli = Cli::try_parse_from(["gents", "--yolo", "--print", "hi"]).expect("--yolo -p parses");
    assert!(cli.yolo);
    assert_eq!(cli.print.as_deref(), Some("hi"));
    let empty = Cli::try_parse_from(["gents", "-p", "  "])
        .err()
        .expect("an empty message");
    assert_eq!(empty.kind(), ErrorKind::ValueValidation);
    let conflict = Cli::try_parse_from(["gents", "--yolo", "--agent", "a"])
        .err()
        .expect("--yolo names its own agent");
    assert_eq!(conflict.kind(), ErrorKind::ArgumentConflict);
    assert!(Cli::try_parse_from(["gents", "-p", "hi", "status"]).is_err());
    let detached =
        Cli::try_parse_from(["gents", "--detach", "-p", "hi"]).expect("--detach with -p parses");
    assert!(detached.detach);
    assert_eq!(detached.print.as_deref(), Some("hi"));
    let missing_print = Cli::try_parse_from(["gents", "--detach"])
        .err()
        .expect("--detach requires -p");
    assert_eq!(missing_print.kind(), ErrorKind::MissingRequiredArgument);
}

#[test]
fn a_bare_prompt_opens_the_interface_with_it_and_commands_still_win() {
    let cli =
        Cli::try_parse_from(["gents", "hello there", "--agent", "a"]).expect("a prompt parses");
    assert_eq!(cli.prompt.as_deref(), Some("hello there"));
    assert_eq!(cli.agent.as_deref(), Some("a"));
    assert!(cli.command.is_none());
    let cli = Cli::try_parse_from(["gents", "--yolo", "hi"]).expect("--yolo with a prompt parses");
    assert_eq!(cli.prompt.as_deref(), Some("hi"));
    let cli = Cli::try_parse_from(["gents", "status"]).expect("a command name stays a command");
    assert!(cli.prompt.is_none());
    assert!(matches!(cli.command, Some(Command::Status(_))));
    let conflict = Cli::try_parse_from(["gents", "hi", "-p", "there"])
        .err()
        .expect("a prompt opens an interface, -p does not");
    assert_eq!(conflict.kind(), ErrorKind::ArgumentConflict);
}

#[test]
fn continue_picks_up_a_session_with_its_own_agent() {
    let cli = Cli::try_parse_from(["gents", "--continue", "s1"]).expect("--continue parses");
    assert_eq!(cli.continue_session, Some(Some("s1".to_string())));
    let cli = Cli::try_parse_from(["gents", "--continue"]).expect("--continue alone parses");
    assert_eq!(cli.continue_session, Some(None));
    let cli = Cli::try_parse_from(["gents", "--continue", "-p", "next"])
        .expect("--continue alone with -p parses");
    assert_eq!(cli.continue_session, Some(None));
    assert_eq!(cli.print.as_deref(), Some("next"));
    let cli = Cli::try_parse_from(["gents", "--continue", "s1", "-p", "next"])
        .expect("--continue with -p parses");
    assert_eq!(cli.print.as_deref(), Some("next"));
    let cli = Cli::try_parse_from(["gents", "--continue", "s1", "next step"])
        .expect("--continue with a prompt parses");
    assert_eq!(cli.prompt.as_deref(), Some("next step"));
    for continued in [&["--continue", "s1"][..], &["--continue"][..]] {
        for other in [&["--agent", "a"][..], &["--yolo"][..]] {
            let argv = [&["gents"][..], other, continued].concat();
            let conflict = Cli::try_parse_from(argv)
                .err()
                .expect("the session names its own agent");
            assert_eq!(
                conflict.kind(),
                ErrorKind::ArgumentConflict,
                "{continued:?} {other:?}"
            );
        }
    }
}

#[test]
fn installed_services_and_updaters_keep_their_root_names() {
    let cli = Cli::try_parse_from(["gents", "server", "--home", "/h"]).expect("server parses");
    assert!(matches!(cli.command, Some(Command::Server(args)) if !args.system_log));
    let cli = Cli::try_parse_from([
        "gents",
        "server",
        "--home",
        "/h",
        gents_service::native_service::SYSTEM_LOG_FLAG,
    ])
    .expect("the installed definition's argv parses");
    assert!(matches!(cli.command, Some(Command::Server(args)) if args.system_log));
    let cli = Cli::try_parse_from(["gents", "service", "update-check", "--home", "/h"])
        .expect("the update preflight parses");
    assert!(matches!(cli.command, Some(Command::Service { .. })));
}

#[test]
fn old_names_stop_working() {
    const OLD_COMMANDS: &[&[&str]] = &[
        &["codex-login", "--manual"],
        &["claude-login", "--manual"],
        &["query", "find"],
        &["plugin", "list"],
        &["auth", "login", "claude"],
        &["cloud", "login"],
        &["session", "list"],
        &["goal", "show"],
        &["task", "list"],
        &["job", "list"],
        &["tools", "explain"],
        &["mcp", "probe"],
        &["pack", "install"],
        &["provision", "--root", "r"],
        &["reset", "--home", "h"],
        &["diagnose", "--home", "h"],
        &["p2p", "status"],
        &["desktop", "reset"],
        &["version", "--json"],
        &["data", "query"],
        &["debug", "request"],
        &["eval", "run"],
        &["optimization", "run"],
        &["accounts", "accounts"],
        &["chat", "--session-id", "s"],
    ];
    for path in OLD_COMMANDS {
        let argv = [&["gents"], *path].concat();
        assert!(
            Cli::try_parse_from(argv).is_err(),
            "`gents {path:?}` should no longer parse"
        );
    }
    let misplaced = Cli::try_parse_from(["gents", "--home", "h", "status"])
        .err()
        .expect("a command after a root option is not a prompt");
    assert!(
        misplaced.to_string().contains("gents status --home"),
        "{misplaced}"
    );
    let cli = Cli::try_parse_from(["gents", "reset the demo"]).expect("more words are a prompt");
    assert_eq!(cli.prompt.as_deref(), Some("reset the demo"));
}

#[test]
fn root_help_lists_every_visible_command_exactly_once() {
    let template = crate::ROOT_HELP_TEMPLATE;
    let cli = Cli::command();
    let rows: Vec<(&str, &str)> = template
        .lines()
        .filter_map(|line| line.strip_prefix("  "))
        .map(|row| {
            let (name, about) = row.split_once(' ').expect("a row names and describes");
            (name, about.trim_start())
        })
        .collect();
    assert_eq!(rows.len(), 11, "{rows:?}");
    assert!(
        rows.windows(2).all(|pair| pair[0].0 < pair[1].0),
        "root help lists commands alphabetically: {rows:?}"
    );
    for hidden in [
        "init",
        "prepare-runtime",
        "__native-fs-runner",
        "server",
        "service",
        "shell",
    ] {
        assert!(
            !rows.iter().any(|(name, _)| *name == hidden),
            "{hidden} is hidden: {rows:?}"
        );
    }
    for (name, about) in &rows {
        let command = cli
            .find_subcommand(name)
            .unwrap_or_else(|| panic!("{name} is a command"));
        assert_eq!(
            command.get_about().map(ToString::to_string).as_deref(),
            Some(*about),
            "{name}'s row says what its own help says"
        );
        assert!(
            "  ".len() + 12 + about.chars().count() <= 80,
            "{name}'s row fits an 80 column terminal"
        );
    }

    let mut listed: Vec<&str> = rows.iter().map(|(name, _)| *name).collect();
    let mut visible: Vec<&str> = cli
        .get_subcommands()
        .filter(|command| !command.is_hide_set())
        .map(|command| command.get_name())
        .collect();
    listed.sort_unstable();
    visible.sort_unstable();
    assert_eq!(listed, visible);
}

#[test]
fn acp_command_parses_options() {
    let parsed = Cli::try_parse_from([
        "gents",
        "acp",
        "--home",
        "/tmp/h",
        "--graphql",
        "http://127.0.0.1:9191/api/v0/graphql",
        "--agent",
        "Engineer",
    ])
    .expect("acp parses");
    let Some(Command::Acp(acp)) = parsed.command else {
        panic!("expected `acp`");
    };
    assert_eq!(acp.home, Some(PathBuf::from("/tmp/h")));
    assert_eq!(
        acp.graphql.as_deref(),
        Some("http://127.0.0.1:9191/api/v0/graphql")
    );
    assert_eq!(acp.agent.as_deref(), Some("Engineer"));
}

#[test]
fn export_dataset_parses_sources_tags_and_flags() {
    let cli = Cli::try_parse_from([
        "gents",
        "export",
        "dataset",
        "--source",
        "native",
        "--source",
        "claude",
        "--tag",
        "rust",
        "--model",
        "sonnet",
        "--min-turns",
        "2",
        "--only-verified",
        "--out",
        "/tmp/dataset.jsonl",
        "--dataset-card",
        "/tmp/README.md",
        "--dry-run",
    ])
    .expect("export dataset parses");
    let Some(Command::Export {
        command: ExportCommand::Dataset(args),
    }) = cli.command
    else {
        panic!("expected `export dataset`");
    };
    assert_eq!(args.sources, vec!["native", "claude"]);
    assert_eq!(args.tags, vec!["rust"]);
    assert_eq!(args.model.as_deref(), Some("sonnet"));
    assert_eq!(args.min_turns, 2);
    assert!(args.only_verified);
    assert!(args.dry_run);
}

#[test]
fn gents_shell_parses_its_home() {
    let cli = Cli::try_parse_from(["gents", "shell", "--home", "/tmp/gents-shell-dev"])
        .expect("shell should parse");
    let Some(Command::Shell(args)) = cli.command else {
        panic!("expected `shell`");
    };
    assert_eq!(args.home, Some(PathBuf::from("/tmp/gents-shell-dev")));
    assert!(
        Cli::try_parse_from(["gents", "shell", "--codex-remote", "ws://127.0.0.1:39292/"]).is_err()
    );
}

#[test]
fn blank_agent_is_refused() {
    for arguments in [
        &["gents", "--agent", ""][..],
        &["gents", "--agent", "  "][..],
    ] {
        assert!(Cli::try_parse_from(arguments).is_err(), "{arguments:?}");
    }
}

#[test]
fn init_parses_repeatable_and_comma_delimited_vera_rpc_urls() {
    let repeated = parse_init(&[
        "--document-acp",
        "vera",
        "--vera-rpc-url",
        "HTTP://MINISFORUM-1:9845/",
        "--vera-rpc-url",
        "http://minisforum-2:9845",
        "--vera-cluster-trust",
        "/tmp/trust.json",
    ]);
    assert_eq!(
        repeated.vera_rpc_urls,
        vec![
            "http://minisforum-1:9845".to_owned(),
            "http://minisforum-2:9845".to_owned(),
        ]
    );
    assert_eq!(
        repeated.vera_cluster_trust,
        Some(PathBuf::from("/tmp/trust.json"))
    );

    let comma = parse_init(&[
        "--document-acp",
        "vera",
        "--vera-rpc-url",
        "http://minisforum-1:9845,http://minisforum-2:9845,http://workstation-1:9845,http://workstation-2:9845",
        "--vera-anchor",
        "/tmp/anchor.json",
    ]);
    assert_eq!(
        comma.vera_rpc_urls,
        vec![
            "http://minisforum-1:9845".to_owned(),
            "http://minisforum-2:9845".to_owned(),
            "http://workstation-1:9845".to_owned(),
            "http://workstation-2:9845".to_owned(),
        ]
    );
    assert_eq!(comma.vera_anchor, Some(PathBuf::from("/tmp/anchor.json")));

    // Standalone --vera-anchor is accepted so followers can inherit rpc_urls from an ExternalHost anchor.
    let anchor_only = parse_init(&[
        "--document-acp",
        "vera",
        "--vera-anchor",
        "/tmp/anchor.json",
    ]);
    assert!(anchor_only.vera_rpc_urls.is_empty());
    assert_eq!(
        anchor_only.vera_anchor,
        Some(PathBuf::from("/tmp/anchor.json"))
    );
}

#[test]
fn init_rejects_invalid_or_conflicting_external_vera_flags() {
    for invalid in [
        // Invalid URL scheme or format.
        &["gents", "init", "--vera-rpc-url", "ftp://minisforum-1:9845"][..],
        &["gents", "init", "--vera-rpc-url", "ws://minisforum-1:9845"][..],
        &["gents", "init", "--vera-rpc-url", "not-a-url"][..],
        &[
            "gents",
            "init",
            "--vera-rpc-url",
            "http://minisforum-1:9845?token=secret",
        ][..],
        // Mutually exclusive with --shared and --identity-only.
        &[
            "gents",
            "init",
            "--vera-rpc-url",
            "http://minisforum-1:9845",
            "--shared",
        ][..],
        &[
            "gents",
            "init",
            "--vera-rpc-url",
            "http://minisforum-1:9845",
            "--identity-only",
        ][..],
        // --vera-cluster-trust requires --vera-rpc-url and conflicts with --vera-anchor / --create-transport-group.
        &["gents", "init", "--vera-cluster-trust", "/tmp/trust.json"][..],
        &[
            "gents",
            "init",
            "--vera-rpc-url",
            "http://minisforum-1:9845",
            "--vera-cluster-trust",
            "/tmp/trust.json",
            "--vera-anchor",
            "/tmp/anchor.json",
        ][..],
        &[
            "gents",
            "init",
            "--vera-rpc-url",
            "http://minisforum-1:9845",
            "--vera-cluster-trust",
            "/tmp/trust.json",
            "--create-transport-group",
        ][..],
        &[
            "gents",
            "init",
            "--vera-anchor",
            "/tmp/anchor.json",
            "--identity-only",
        ][..],
    ] {
        assert!(
            Cli::try_parse_from(invalid).is_err(),
            "expected CLI rejection for {invalid:?}"
        );
    }
}

#[test]
fn agent_set_request_workers_must_be_in_the_valid_range() {
    let parse = |workers: &str| {
        Cli::try_parse_from([
            "gents",
            "config",
            "agent",
            "set",
            "--graphql",
            "http://127.0.0.1:1",
            "--node-did",
            "did:key:node",
            "--inference-profile-id",
            "profile",
            "--request-workers",
            workers,
        ])
    };
    assert!(parse("1").is_ok());
    assert!(parse("256").is_ok());
    assert!(parse("0").is_err());
    assert!(parse("257").is_err());
}

#[test]
fn agent_set_wait_cap_accepts_zero_and_stops_at_the_level_workers() {
    let parse = |cap: &str| {
        Cli::try_parse_from([
            "gents",
            "config",
            "agent",
            "set",
            "--graphql",
            "http://127.0.0.1:1",
            "--node-did",
            "did:key:node",
            "--inference-profile-id",
            "profile",
            "--wait-cap",
            cap,
        ])
    };
    assert!(parse("0").is_ok());
    assert!(parse("256").is_ok());
    assert!(parse("257").is_err());
    assert!(parse("-1").is_err());
}

#[test]
fn agent_set_clears_a_wait_cap_it_cannot_otherwise_unset() {
    let parse = |extra: &[&str]| {
        let mut argv = vec![
            "gents",
            "config",
            "agent",
            "set",
            "--graphql",
            "http://127.0.0.1:1",
            "--node-did",
            "did:key:node",
            "--inference-profile-id",
            "profile",
        ];
        argv.extend_from_slice(extra);
        Cli::try_parse_from(argv)
    };
    let cap_of = |extra: &[&str]| match parse(extra).expect("the command parses").command {
        Some(Command::Config {
            command:
                ConfigCommand::Agent {
                    command: AgentCommand::Set(args),
                },
        }) => (args.wait_cap, args.clear_wait_cap),
        _ => panic!("expected `config agent set`"),
    };
    assert_eq!(
        cap_of(&["--clear-wait-cap"]),
        (None, true),
        "clearing takes the dynamic default back without a number"
    );
    assert_eq!(
        cap_of(&[]),
        (None, false),
        "an omitted flag keeps the value"
    );
    assert!(
        parse(&["--wait-cap", "1", "--clear-wait-cap"]).is_err(),
        "one command either sets the cap or clears it"
    );
}

#[test]
fn root_max_turns_requires_print_and_rejects_zero() {
    assert!(
        Cli::try_parse_from(["gents", "--max-turns", "5"]).is_err(),
        "root --max-turns must require --print so interactive shell runs never drop it silently"
    );
    assert!(
        Cli::try_parse_from(["gents", "-p", "hello", "--max-turns", "0"]).is_err(),
        "root --max-turns 0 must be refused at parse time"
    );
    let cli = Cli::try_parse_from(["gents", "-p", "hello", "--max-turns", "5"])
        .expect("print with positive --max-turns parses");
    assert_eq!(cli.print.as_deref(), Some("hello"));
    assert_eq!(cli.max_turns, Some(5));
}

#[test]
fn p2p_network_register_uses_network_id_flag_and_rejects_blank() {
    let register_network_id = |extra: &[&str]| {
        let mut argv = vec!["gents", "runtime", "p2p", "network", "register"];
        argv.extend_from_slice(extra);
        let cli = Cli::try_parse_from(argv).expect("p2p network register should parse");
        match cli.command {
            Some(Command::Runtime {
                command:
                    RuntimeCommand::P2p {
                        command:
                            P2pCommand::Network {
                                command: P2pNetworkCommand::Register(args),
                            },
                    },
            }) => args.network_id,
            _ => panic!("expected `runtime p2p network register`"),
        }
    };

    assert_eq!(register_network_id(&[]), None);
    assert_eq!(
        register_network_id(&["--network-id", " lab "]).as_deref(),
        Some("lab")
    );

    let legacy = Cli::try_parse_from([
        "gents",
        "runtime",
        "p2p",
        "network",
        "register",
        "--network",
        "lab",
    ])
    .err()
    .expect("legacy --network flag must be rejected");
    assert_eq!(legacy.kind(), ErrorKind::UnknownArgument);

    for blank in ["", "   "] {
        let err = Cli::try_parse_from([
            "gents",
            "runtime",
            "p2p",
            "network",
            "register",
            "--network-id",
            blank,
        ])
        .err()
        .expect("blank network id must be rejected");
        assert_eq!(err.kind(), ErrorKind::ValueValidation, "{blank:?}");
        assert!(
            err.to_string().contains("network id cannot be blank"),
            "{err}"
        );
    }
}

#[test]
fn root_version_flags_display_package_version() {
    for flag in ["--version", "-V"] {
        let error = Cli::try_parse_from(["gents", flag])
            .err()
            .unwrap_or_else(|| panic!("{flag} should stop with DisplayVersion"));
        assert_eq!(error.kind(), ErrorKind::DisplayVersion, "{flag}");
        assert!(
            error.to_string().contains(env!("CARGO_PKG_VERSION")),
            "{flag}: {error}"
        );
    }
}

#[test]
fn config_skill_subcommands_accept_home_without_graphql_or_node_did() {
    for argv in [
        &["gents", "config", "skill", "list", "--home", "/tmp/h"][..],
        &[
            "gents",
            "config",
            "skill",
            "show",
            "--home",
            "/tmp/h",
            "--skill-id",
            "research",
        ][..],
        &[
            "gents",
            "config",
            "skill",
            "add",
            "--home",
            "/tmp/h",
            "--skill-id",
            "research",
            "--instructions",
            "cite sources",
        ][..],
        &[
            "gents",
            "config",
            "skill",
            "rm",
            "--home",
            "/tmp/h",
            "--skill-id",
            "research",
        ][..],
        &[
            "gents",
            "config",
            "skill",
            "enable",
            "--home",
            "/tmp/h",
            "--skill-id",
            "research",
        ][..],
        &[
            "gents",
            "config",
            "skill",
            "disable",
            "--home",
            "/tmp/h",
            "--skill-id",
            "research",
        ][..],
        &[
            "gents",
            "config",
            "skill",
            "import",
            "--home",
            "/tmp/h",
            "/tmp/skills",
        ][..],
        &[
            "gents", "config", "skill", "export", "--home", "/tmp/h", "/tmp/out",
        ][..],
    ] {
        Cli::try_parse_from(argv).unwrap_or_else(|err| panic!("failed to parse {argv:?}: {err}"));
    }
}

#[test]
fn workspace_root_rm_accepts_path_id_and_positional() {
    let by_path = Cli::try_parse_from([
        "gents",
        "config",
        "workspace-root",
        "rm",
        "--path",
        "/tmp/repo",
    ])
    .expect("--path parses");
    assert!(matches!(
        by_path.command,
        Some(Command::Config {
            command: ConfigCommand::WorkspaceRoot {
                command: WorkspaceRootCommand::Rm(args)
            }
        }) if args.path == Some(PathBuf::from("/tmp/repo"))
    ));
    Cli::try_parse_from(["gents", "config", "workspace-root", "rm", "--id", "bae-123"])
        .expect("--id parses");
    Cli::try_parse_from(["gents", "config", "workspace-root", "rm", "/tmp/repo"])
        .expect("positional parses");
    assert!(
        Cli::try_parse_from([
            "gents",
            "config",
            "workspace-root",
            "rm",
            "--path",
            "/tmp/repo",
            "--id",
            "bae-123",
        ])
        .is_err(),
        "--path and --id must conflict"
    );
}

#[test]
fn runtime_client_access_commands_parse() {
    for argv in [
        &[
            "gents",
            "runtime",
            "client-access",
            "list",
            "--home",
            "/tmp/h",
            "--output",
            "json",
        ][..],
        &[
            "gents",
            "runtime",
            "client-access",
            "approve",
            "req-1",
            "--home",
            "/tmp/h",
            "--output",
            "json",
        ][..],
        &[
            "gents",
            "runtime",
            "client-access",
            "deny",
            "req-1",
            "--home",
            "/tmp/h",
        ][..],
        &[
            "gents",
            "runtime",
            "client-access",
            "revoke",
            "did:key:z6MkDevice",
            "--home",
            "/tmp/h",
        ][..],
    ] {
        Cli::try_parse_from(argv).unwrap_or_else(|err| panic!("failed to parse {argv:?}: {err}"));
    }
}

#[test]
fn a_run_folder_is_absolute_exists_and_needs_a_printed_message() {
    let root = tempfile::tempdir().expect("temporary folder");
    let folder = root.path().join("work");
    std::fs::create_dir(&folder).expect("create the run folder");
    let file = root.path().join("file");
    std::fs::write(&file, "").expect("create a file");
    let parse = |args: &[&std::ffi::OsStr]| Cli::try_parse_from(args).map(|cli| cli.cwd);
    let print = |cwd: &std::path::Path| {
        parse(&[
            "gents".as_ref(),
            "-p".as_ref(),
            "hi".as_ref(),
            "--cwd".as_ref(),
            cwd.as_ref(),
        ])
    };

    let expected = std::fs::canonicalize(&folder).expect("canonical run folder");
    assert_eq!(
        print(&folder.join("../work")).expect("--cwd parses"),
        expected.to_str().map(str::to_owned)
    );
    assert!(print(&root.path().join("missing")).is_err());
    assert!(print(&file).is_err());
    assert!(parse(&["gents".as_ref(), "--cwd".as_ref(), folder.as_ref()]).is_err());
    assert_eq!(parse(&["gents".as_ref()]).expect("no options parse"), None);
}
