use std::path::Path;

use clap::Parser as _;
use gents_service::args::{P2pTransportArg, ServiceAction, ServiceNetworkArgs};
use gents_service::network_settings::{NetworkSettings, DEFAULT_HTTP_ADDR};

use crate::cli::{Cli, Command, RuntimeCommand};
use gents_host::args::ServeArgs;

fn install_network(argv: &[&str]) -> ServiceNetworkArgs {
    let mut full = vec!["gents", "runtime", "service", "install"];
    full.extend_from_slice(argv);
    match Cli::try_parse_from(full)
        .expect("service install parses")
        .command
    {
        Some(Command::Runtime {
            command: RuntimeCommand::Service { command },
        }) => match command.into_parts().2 {
            ServiceAction::Install { network, .. } => network,
            _ => panic!("expected install"),
        },
        _ => panic!("expected service"),
    }
}

fn serve_args(argv: &[&str]) -> ServeArgs {
    let mut full = vec!["gents", "server"];
    full.extend_from_slice(argv);
    match Cli::try_parse_from(full).expect("server parses").command {
        Some(Command::Server(args)) => args,
        _ => panic!("expected server"),
    }
}

const SAMPLE_HUB: &str =
    "abababababababababababababababababababababababababababababababab@100.64.0.1:4433";

const TAILNET: &[&str] = &[
    "--http-addr",
    "100.64.0.7",
    "--http-port",
    "9393",
    "--p2p-transport",
    "none",
    "--p2p-bind-addr",
    "0.0.0.0",
    "--p2p-port",
    "4455",
    "--p2p-public-addr",
    "203.0.113.7:4455",
    "--p2p-hub",
    SAMPLE_HUB,
];

fn tailnet_settings() -> NetworkSettings {
    NetworkSettings {
        http_addr: Some("100.64.0.7".parse().unwrap()),
        http_port: Some(9393),
        http_port_picked: false,
        p2p_transport: Some(P2pTransportArg::None),
        p2p_bind_addr: Some("0.0.0.0".parse().unwrap()),
        p2p_port: Some(4455),
        p2p_public_addrs: vec!["203.0.113.7:4455".parse().unwrap()],
        p2p_hubs: vec![SAMPLE_HUB.to_string()],
        reach_me_at: None,
    }
}

#[test]
fn service_install_parses_every_network_flag() {
    let network = install_network(TAILNET);
    assert_eq!(
        NetworkSettings::default().apply(&network),
        tailnet_settings()
    );
    assert!(!network.reset_network);
    assert!(install_network(&["--reset-network"]).reset_network);
}

#[test]
fn server_network_flags_default_to_unset_so_persisted_settings_can_fill_them() {
    let _unset = gents_store::test_support::EnvVarGuard::unset("GENTS_P2P_TRANSPORT");
    let args = serve_args(&[]);
    assert_eq!(args.http_addr, None);
    assert_eq!(args.http_port, None);
    assert_eq!(args.p2p_transport, None);
    assert_eq!(args.p2p_bind_addr, None);
    assert_eq!(args.p2p_port, None);
    assert!(args.p2p_public_addrs.is_empty());
    assert!(args.p2p_hubs.is_empty());
}

#[test]
fn explicit_server_flags_win_over_persisted_settings() {
    let _unset = gents_store::test_support::EnvVarGuard::unset("GENTS_P2P_TRANSPORT");
    let settings = tailnet_settings();
    let mut args = serve_args(&["--http-addr", "127.0.0.1", "--p2p-port", "5000"]);
    let resolved_transport = args.resolve_p2p_transport(&settings, None);
    args.fill_unset_network(&settings);
    assert_eq!(args.http_addr, Some(DEFAULT_HTTP_ADDR));
    assert_eq!(args.http_port, Some(9393));
    assert_eq!(resolved_transport, P2pTransportArg::None);
    assert_eq!(args.p2p_bind_addr, Some("0.0.0.0".parse().unwrap()));
    assert_eq!(args.p2p_port, Some(5000));
    assert_eq!(
        args.p2p_public_addrs,
        vec!["203.0.113.7:4455".parse().unwrap()]
    );
    assert_eq!(args.p2p_hubs, vec![SAMPLE_HUB.to_string()]);

    let override_hub =
        "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd@100.64.0.2:4433";
    let mut overridden = serve_args(&[
        "--p2p-transport",
        "pinc",
        "--p2p-public-addr",
        "198.51.100.8:4455",
        "--p2p-hub",
        override_hub,
    ]);
    let overridden_transport = overridden.resolve_p2p_transport(&settings, None);
    overridden.fill_unset_network(&settings);
    assert_eq!(overridden_transport, P2pTransportArg::Pinc);
    assert_eq!(
        overridden.p2p_public_addrs,
        vec!["198.51.100.8:4455".parse().unwrap()]
    );
    assert_eq!(overridden.p2p_hubs, vec![override_hub.to_string()]);
}

#[test]
fn install_accepts_an_explicit_environment_file() {
    let cli = Cli::try_parse_from([
        "gents",
        "runtime",
        "service",
        "install",
        "--environment-file",
        "operator.json",
    ])
    .unwrap();
    let Some(Command::Runtime {
        command: RuntimeCommand::Service { command },
    }) = cli.command
    else {
        panic!("service command");
    };
    let ServiceAction::Install {
        environment_file, ..
    } = command.into_parts().2
    else {
        panic!("service install");
    };
    assert_eq!(
        environment_file.as_deref(),
        Some(Path::new("operator.json"))
    );
}

#[test]
fn server_keychain_dialog_prevention_is_opt_in() {
    for (arguments, expected) in [
        (vec!["gents", "server"], false),
        (vec!["gents", "server", "--no-keychain-prompts"], true),
    ] {
        let cli = Cli::try_parse_from(arguments).unwrap();
        let Some(Command::Server(args)) = cli.command else {
            panic!("expected server command");
        };
        assert_eq!(args.no_keychain_prompts, expected);
        assert!(!args.keychain_startup_approval);
    }
    assert!(
        Cli::try_parse_from(["gents", "prepare-runtime", "--keychain-startup-approval"]).is_err()
    );
}
