use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::args::{P2pTransportArg, ServiceNetworkArgs};
use crate::native_service::{CommandRunner, NativeServiceManager};

/// Resolve effective P2P transport in strict precedence order
/// (`Proofs/Clients/P2pTransportConfig.lean`, `P2pTransportConfig.resolve`):
/// CLI flag > `GENTS_P2P_TRANSPORT` env > `network.json` > recorded `runtime.json` > default (`pinc`).
pub fn resolve_p2p_transport(
    cli: Option<P2pTransportArg>,
    env: Option<P2pTransportArg>,
    network_settings: Option<P2pTransportArg>,
    recorded_runtime: Option<P2pTransportArg>,
) -> P2pTransportArg {
    cli.or(env)
        .or(network_settings)
        .or(recorded_runtime)
        .unwrap_or(P2pTransportArg::Pinc)
}

/// Listen settings `gents runtime server` applies for each flag it is not given. The
/// native service definition stays `gents server --home <HOME> --system-log`, so the
/// desktop's own installs and updates of that definition keep these.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_addr: Option<IpAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_port: Option<u16>,
    /// Gents picked `http_port` because the port before it was taken; a person did not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub http_port_picked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p2p_transport: Option<P2pTransportArg>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p2p_bind_addr: Option<IpAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p2p_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub p2p_public_addrs: Vec<SocketAddr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub p2p_hubs: Vec<String>,
    /// The address the account's other devices reach this device's shared
    /// home at instead of the one it listens on, as through a forwarded
    /// port. It is set by editing the file or with `gents runtime server
    /// --reach-me-at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reach_me_at: Option<SocketAddr>,
}

/// Settings the transport before pinc had. Pinc has no relay or discovery
/// service, so a file naming them describes a node this release cannot run.
const REMOVED_KEYS: [&str; 2] = ["p2p_relay_mode", "p2p_discovery"];

pub fn network_settings_path(home: &Path) -> PathBuf {
    home.join(gents_store::local::home::NETWORK_CONFIG_FILE_NAME)
}

impl NetworkSettings {
    pub fn read(home: &Path) -> Result<Self> {
        let path = network_settings_path(home);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default())
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("reading network settings {}", path.display()))
            }
        };
        let settings: Self = match serde_json::from_slice(&bytes) {
            Ok(settings) => settings,
            Err(error) => {
                if let Ok(stored) = serde_json::from_slice(&bytes) {
                    refuse_removed_keys(&path, &stored)?;
                }
                return Err(error)
                    .with_context(|| format!("decoding network settings {}", path.display()));
            }
        };
        settings
            .validate_persisted()
            .with_context(|| format!("network settings {}", path.display()))?;
        Ok(settings)
    }

    /// Writes the settings, or removes the file when none remain. Returns
    /// whether the persisted settings changed.
    pub fn persist(&self, home: &Path) -> Result<bool> {
        let prior = Self::read(home)?;
        self.validate_change(&prior)?;
        if *self == prior {
            return Ok(false);
        }
        let path = network_settings_path(home);
        if *self == Self::default() {
            std::fs::remove_file(&path)
                .with_context(|| format!("removing network settings {}", path.display()))?;
        } else {
            let mut contents =
                serde_json::to_vec_pretty(self).context("encoding network settings")?;
            contents.push(b'\n');
            crate::native_service::atomic_write(&path, &contents)
                .with_context(|| format!("writing network settings {}", path.display()))?;
        }
        Ok(true)
    }

    /// The public identity/enrollment surface also binds one interface rather
    /// than every interface; operator views require the owning DID bearer.
    #[cfg(feature = "p2p")]
    pub fn validate(&self) -> Result<()> {
        self.validate_local_fields()?;
        validate_p2p_hubs(&self.p2p_hubs)
    }

    fn validate_local_fields(&self) -> Result<()> {
        if let Some(addr) = self.http_addr {
            validate_http_bind(addr)?;
        }
        if self.http_port == Some(0) {
            bail!("HTTP port 0 is not supported; choose an explicit non-zero port");
        }
        if self.http_port_picked && self.http_port.is_none() {
            bail!("http_port_picked is set but no http_port is recorded");
        }
        if let Some(address) = self.reach_me_at {
            validate_reach_me_at(address)?;
        }
        if self.p2p_hubs.len() > MAX_P2P_HUBS {
            bail!(
                "at most {MAX_P2P_HUBS} P2P hubs are supported, got {}",
                self.p2p_hubs.len()
            );
        }
        Ok(())
    }

    fn validate_persisted(&self) -> Result<()> {
        #[cfg(feature = "p2p")]
        {
            self.validate()
        }
        #[cfg(not(feature = "p2p"))]
        {
            self.validate_local_fields()
        }
    }

    pub(crate) fn validate_change(&self, prior: &Self) -> Result<()> {
        #[cfg(feature = "p2p")]
        {
            let _ = prior;
            self.validate()
        }
        #[cfg(not(feature = "p2p"))]
        {
            self.validate_local_fields()?;
            if !self.p2p_hubs.is_empty() && self.p2p_hubs != prior.p2p_hubs {
                bail!("configuring P2P hubs requires the P2P-enabled runtime CLI");
            }
            Ok(())
        }
    }

    pub fn apply(&self, args: &ServiceNetworkArgs) -> Self {
        let base = if args.reset_network {
            Self::default()
        } else {
            self.clone()
        };
        Self {
            http_addr: args.http_addr.or(base.http_addr),
            http_port: args.http_port.or(base.http_port),
            http_port_picked: args.http_port.is_none() && base.http_port_picked,
            p2p_transport: args.p2p_transport.or(base.p2p_transport),
            p2p_bind_addr: args.p2p_bind_addr.or(base.p2p_bind_addr),
            p2p_port: args.p2p_port.or(base.p2p_port),
            p2p_public_addrs: args
                .p2p_public_addrs
                .clone()
                .unwrap_or(base.p2p_public_addrs),
            p2p_hubs: args.p2p_hubs.clone().unwrap_or(base.p2p_hubs),
            reach_me_at: base.reach_me_at,
        }
    }

    pub fn summary(&self) -> String {
        let http = SocketAddr::new(
            self.http_addr.unwrap_or(DEFAULT_HTTP_ADDR),
            self.http_port.unwrap_or(crate::state::DEFAULT_HTTP_PORT),
        );
        let transport = self.p2p_transport.unwrap_or(P2pTransportArg::Pinc).as_str();
        let p2p_addr = self.p2p_bind_addr.unwrap_or(DEFAULT_HTTP_ADDR);
        let p2p = match self.p2p_port.filter(|port| *port != 0) {
            Some(port) => SocketAddr::new(p2p_addr, port).to_string(),
            None => match p2p_addr {
                IpAddr::V4(addr) => format!("{addr}:random"),
                IpAddr::V6(addr) => format!("[{addr}]:random"),
            },
        };
        let public_addrs = if self.p2p_public_addrs.is_empty() {
            "none".to_string()
        } else {
            self.p2p_public_addrs
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
        };
        let hubs = if self.p2p_hubs.is_empty() {
            "none".to_string()
        } else {
            self.p2p_hubs.join(",")
        };
        format!(
            "network: http={http} p2p_transport={transport} p2p={p2p} p2p_public_addrs={public_addrs} p2p_hubs={hubs} (configured; applies at the next start)"
        )
    }
}

pub const DEFAULT_HTTP_ADDR: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
pub const MAX_P2P_HUBS: usize = 4;

#[cfg(feature = "p2p")]
pub fn validate_p2p_hubs(hubs: &[String]) -> Result<()> {
    if hubs.len() > MAX_P2P_HUBS {
        bail!(
            "at most {MAX_P2P_HUBS} P2P hubs are supported, got {}",
            hubs.len()
        );
    }
    for hub in hubs {
        let (_peer_id, direct) = defra_node::defra_pinc::parse_public_peer_addr(hub)
            .with_context(|| format!("invalid P2P hub address {hub:?}"))?;
        if direct.is_empty() {
            bail!(
                "P2P hub address {hub:?} must include at least one direct socket address (<peer_id>@<ip:port>)"
            );
        }
    }
    Ok(())
}

fn refuse_removed_keys(
    path: &Path,
    stored: &serde_json::Map<String, serde_json::Value>,
) -> Result<()> {
    let named: Vec<String> = REMOVED_KEYS
        .into_iter()
        .filter_map(|key| stored.get(key).map(|value| format!("{key} = {value}")))
        .collect();
    if named.is_empty() {
        return Ok(());
    }
    bail!(
        "network settings {} name {}, which no longer exist: the P2P transport has no relay or discovery service. Remove {} from the file and start again; to relay through a hub, name it with --p2p-hub PEER_ID@IP:PORT",
        path.display(),
        named.join(" and "),
        if named.len() == 1 { "it" } else { "them" },
    )
}

/// Another device dials the address, so it names a host and a port.
pub fn validate_reach_me_at(address: SocketAddr) -> Result<()> {
    if address.port() == 0 || address.ip().is_unspecified() {
        bail!(
            "your other devices cannot reach this device at {address}; name the address and port they dial"
        );
    }
    Ok(())
}

/// Installs the definition before persisting settings so a refused install
/// leaves the home untouched.
pub fn install_service<R>(
    manager: &NativeServiceManager<R>,
    home: &Path,
    network: &ServiceNetworkArgs,
    environment: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<NetworkSettings>
where
    R: CommandRunner,
{
    let prior = NetworkSettings::read(home)?;
    let settings = prior.apply(network);
    settings.validate_change(&prior)?;
    match environment {
        Some(environment) => manager.install_with_environment(environment)?,
        None => manager.install()?,
    }
    if settings.persist(home)? && manager.status()?.running {
        tracing::warn!(
            home = %home.display(),
            "network settings changed while the service is running; run `gents runtime service restart --home {}` to apply them",
            home.display()
        );
    }
    Ok(settings)
}

/// Persisted settings and explicit server flags have the same listener boundary.
pub fn validate_http_bind(addr: IpAddr) -> Result<()> {
    if addr.is_unspecified() {
        bail!("refusing to bind the service HTTP listener on unspecified address {addr}; bind loopback or a specific interface, such as this host's tailnet address, instead");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use clap::Parser as _;

    use super::*;
    use crate::native_service::{
        NativeServiceConfig, NativeServicePlatform, SERVICE_LABEL, SYSTEMD_UNIT,
    };
    use crate::test_support::StoppedSupervisor;

    fn service_config(root: &Path) -> NativeServiceConfig {
        let home = root.join("node-home");
        fs::create_dir_all(&home).unwrap();
        let executable = root.join("gents");
        #[cfg(unix)]
        gents_store::test_support::write_executable_script(&executable, "fixture").unwrap();
        #[cfg(not(unix))]
        fs::write(&executable, b"fixture").unwrap();
        NativeServiceConfig {
            home: fs::canonicalize(&home).unwrap(),
            executable: fs::canonicalize(&executable).unwrap(),
            user_home: root.to_path_buf(),
            service_config_dir: root.join("service-definitions"),
            search_path: None,
            associated_bundle_id: None,
            stderr_path: None,
        }
    }

    #[derive(clap::Parser)]
    struct InstallFlags {
        #[command(flatten)]
        network: ServiceNetworkArgs,
    }

    fn install_network(argv: &[&str]) -> ServiceNetworkArgs {
        let mut full = vec!["install"];
        full.extend_from_slice(argv);
        InstallFlags::try_parse_from(full)
            .expect("service install network flags parse")
            .network
    }

    const SAMPLE_HUB_ID: &str = "abababababababababababababababababababababababababababababababab";
    const SAMPLE_HUB: &str =
        "abababababababababababababababababababababababababababababababab@100.64.0.1:4433";

    const TAILNET: &[&str] = &[
        "--http-addr",
        "100.64.0.7",
        "--http-port",
        "9393",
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
            p2p_transport: None,
            p2p_bind_addr: Some("0.0.0.0".parse().unwrap()),
            p2p_port: Some(4455),
            p2p_public_addrs: vec!["203.0.113.7:4455".parse().unwrap()],
            p2p_hubs: vec![SAMPLE_HUB.to_string()],
            reach_me_at: None,
        }
    }

    #[test]
    fn later_installs_merge_and_reset_clears_the_file() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        assert!(NetworkSettings::default()
            .apply(&install_network(TAILNET))
            .persist(home)
            .unwrap());
        let merged = NetworkSettings::read(home)
            .unwrap()
            .apply(&install_network(&["--http-port", "9494"]));
        assert_eq!(merged.http_port, Some(9494));
        assert_eq!(merged.http_addr, tailnet_settings().http_addr);
        assert_eq!(merged.p2p_public_addrs, tailnet_settings().p2p_public_addrs);
        assert_eq!(merged.p2p_hubs, tailnet_settings().p2p_hubs);
        assert!(!tailnet_settings().persist(home).unwrap(), "unchanged");

        let reset = NetworkSettings::read(home)
            .unwrap()
            .apply(&install_network(&["--reset-network"]));
        assert_eq!(reset, NetworkSettings::default());
        assert!(reset.persist(home).unwrap());
        assert!(!network_settings_path(home).exists());
    }

    #[test]
    fn persisted_file_is_stable_json() {
        let temp = tempfile::tempdir().unwrap();
        tailnet_settings().persist(temp.path()).unwrap();
        assert_eq!(
            fs::read_to_string(network_settings_path(temp.path())).unwrap(),
            format!(
                "{{\n  \"http_addr\": \"100.64.0.7\",\n  \"http_port\": 9393,\n  \"p2p_bind_addr\": \"0.0.0.0\",\n  \"p2p_port\": 4455,\n  \"p2p_public_addrs\": [\n    \"203.0.113.7:4455\"\n  ],\n  \"p2p_hubs\": [\n    \"{SAMPLE_HUB}\"\n  ]\n}}\n"
            )
        );
    }

    #[test]
    fn relay_and_discovery_modes_are_refused_and_left_in_place() {
        let temp = tempfile::tempdir().unwrap();
        let path = network_settings_path(temp.path());
        for (stored, named) in [
            (
                r#"{"p2p_port":4455,"p2p_relay_mode":"default"}"#,
                r#"p2p_relay_mode = "default", which"#,
            ),
            (
                r#"{"p2p_discovery":"n0"}"#,
                r#"p2p_discovery = "n0", which"#,
            ),
            (
                r#"{"p2p_relay_mode":"disabled","p2p_discovery":"disabled"}"#,
                r#"p2p_relay_mode = "disabled" and p2p_discovery = "disabled", which"#,
            ),
        ] {
            fs::write(&path, stored).unwrap();
            let error = format!("{:#}", NetworkSettings::read(temp.path()).unwrap_err());
            assert!(error.contains(&path.display().to_string()), "{error}");
            assert!(error.contains(named), "{error}");
            assert!(error.contains("Remove"), "{error}");
            assert!(error.contains("--p2p-hub"), "{error}");
            assert!(NetworkSettings::default()
                .apply(&install_network(&["--reset-network"]))
                .persist(temp.path())
                .is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), stored);
        }
    }

    #[test]
    fn invalid_or_excess_p2p_hubs_are_refused() {
        let bare = NetworkSettings {
            p2p_hubs: vec![SAMPLE_HUB_ID.to_string()],
            ..Default::default()
        };
        assert!(bare.validate().is_err());

        let garbage = NetworkSettings {
            p2p_hubs: vec!["not-a-hub".to_string()],
            ..Default::default()
        };
        assert!(garbage.validate().is_err());

        let too_many = NetworkSettings {
            p2p_hubs: (0..=MAX_P2P_HUBS)
                .map(|idx| format!("{SAMPLE_HUB_ID}@100.64.0.1:{}", 4433 + idx))
                .collect(),
            ..Default::default()
        };
        assert!(too_many.validate().is_err());

        let at_limit = NetworkSettings {
            p2p_hubs: (0..MAX_P2P_HUBS)
                .map(|idx| format!("{SAMPLE_HUB_ID}@100.64.0.1:{}", 4433 + idx))
                .collect(),
            ..Default::default()
        };
        assert!(at_limit.validate().is_ok());
    }

    #[test]
    fn a_stated_reach_is_kept_across_installs_and_names_a_dialable_address() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(
            network_settings_path(temp.path()),
            br#"{"reach_me_at":"203.0.113.9:7400"}"#,
        )
        .unwrap();
        let read = NetworkSettings::read(temp.path()).unwrap();
        assert_eq!(read.reach_me_at, Some("203.0.113.9:7400".parse().unwrap()));
        let installed = read.apply(&install_network(&["--http-port", "9494"]));
        assert_eq!(installed.reach_me_at, read.reach_me_at);
        assert_eq!(
            read.apply(&install_network(&["--reset-network"])),
            NetworkSettings::default()
        );
        for refused in ["0.0.0.0:7400", "[::]:7400", "203.0.113.9:0"] {
            fs::write(
                network_settings_path(temp.path()),
                format!(r#"{{"reach_me_at":"{refused}"}}"#),
            )
            .unwrap();
            let error = NetworkSettings::read(temp.path()).unwrap_err();
            assert!(
                format!("{error:#}").contains("your other devices cannot reach this device"),
                "{refused}: {error:#}"
            );
        }
    }

    #[test]
    fn unspecified_http_bind_and_port_zero_are_refused() {
        for addr in ["0.0.0.0", "::"] {
            let error = NetworkSettings::default()
                .apply(&install_network(&["--http-addr", addr]))
                .validate()
                .unwrap_err();
            assert!(error.to_string().contains("unspecified address"), "{error}");
        }
        assert!(NetworkSettings::default()
            .apply(&install_network(&["--http-port", "0"]))
            .validate()
            .is_err());

        let temp = tempfile::tempdir().unwrap();
        fs::write(
            network_settings_path(temp.path()),
            br#"{"http_addr":"0.0.0.0"}"#,
        )
        .unwrap();
        assert!(NetworkSettings::read(temp.path()).is_err());
        fs::write(network_settings_path(temp.path()), br#"{"http_bind":"x"}"#).unwrap();
        assert!(NetworkSettings::read(temp.path()).is_err());
    }

    #[test]
    fn summary_reports_effective_values() {
        assert_eq!(
            NetworkSettings::default().summary(),
            "network: http=127.0.0.1:9191 p2p_transport=pinc p2p=127.0.0.1:random p2p_public_addrs=none p2p_hubs=none (configured; applies at the next start)"
        );
        assert_eq!(
            tailnet_settings().summary(),
            format!(
                "network: http=100.64.0.7:9393 p2p_transport=pinc p2p=0.0.0.0:4455 p2p_public_addrs=203.0.113.7:4455 p2p_hubs={SAMPLE_HUB} (configured; applies at the next start)"
            )
        );
        assert_eq!(
            NetworkSettings {
                p2p_transport: Some(P2pTransportArg::None),
                ..Default::default()
            }
            .summary(),
            "network: http=127.0.0.1:9191 p2p_transport=none p2p=127.0.0.1:random p2p_public_addrs=none p2p_hubs=none (configured; applies at the next start)"
        );
    }

    fn install_on(
        platform: NativeServicePlatform,
        argv: &[&str],
    ) -> (tempfile::TempDir, NativeServiceConfig, String) {
        let temp = tempfile::tempdir().unwrap();
        let config = service_config(temp.path());
        let manager = NativeServiceManager::with_runner(
            config.clone(),
            platform,
            StoppedSupervisor::default(),
        );
        install_service(&manager, &config.home, &install_network(argv), None).unwrap();
        let definition = fs::read_to_string(config.definition_path(platform)).unwrap();
        (temp, config, definition)
    }

    #[test]
    fn launchd_definition_runs_the_home_whatever_its_network_settings() {
        let (_plain_root, config, plain) = install_on(NativeServicePlatform::Macos, &[]);
        let (_tailnet_root, tailnet_config, tailnet) =
            install_on(NativeServicePlatform::Macos, TAILNET);
        let arguments = |config: &NativeServiceConfig| {
            format!(
                "<key>ProgramArguments</key><array>\n    <string>{}</string><string>server</string><string>--home</string><string>{}</string><string>--system-log</string>\n  </array>",
                config.executable.display(),
                config.home.display()
            )
        };
        assert!(plain.contains(&arguments(&config)), "{plain}");
        assert!(tailnet.contains(&arguments(&tailnet_config)), "{tailnet}");
        assert!(tailnet.contains(&format!("<key>Label</key><string>{SERVICE_LABEL}</string>")));
        assert!(!tailnet.contains("100.64.0.7") && !tailnet.contains("--http"));
        assert_eq!(
            NetworkSettings::read(&tailnet_config.home).unwrap(),
            tailnet_settings()
        );
        assert!(!network_settings_path(&config.home).exists());
    }

    #[test]
    fn systemd_definition_runs_the_home_whatever_its_network_settings() {
        let (_plain_root, config, plain) = install_on(NativeServicePlatform::Linux, &[]);
        let (_tailnet_root, tailnet_config, tailnet) =
            install_on(NativeServicePlatform::Linux, TAILNET);
        let exec_start = |config: &NativeServiceConfig| {
            format!(
                "ExecStart=\"/usr/bin/env\" -- \"{}\" \"server\" \"--home\" \"{}\" \"--system-log\"\n",
                config.executable.display(),
                config.home.display()
            )
        };
        assert!(plain.contains(&exec_start(&config)), "{plain}");
        assert!(tailnet.contains(&exec_start(&tailnet_config)), "{tailnet}");
        assert!(tailnet_config
            .definition_path(NativeServicePlatform::Linux)
            .ends_with(SYSTEMD_UNIT));
        assert!(!tailnet.contains("100.64.0.7") && !tailnet.contains("--http"));
        assert_eq!(
            NetworkSettings::read(&tailnet_config.home).unwrap(),
            tailnet_settings()
        );
    }

    #[test]
    fn a_refused_setting_leaves_no_definition_or_settings() {
        let temp = tempfile::tempdir().unwrap();
        let config = service_config(temp.path());
        let runner = StoppedSupervisor::default();
        let manager = NativeServiceManager::with_runner(
            config.clone(),
            NativeServicePlatform::Linux,
            runner.clone(),
        );
        let error = install_service(
            &manager,
            &config.home,
            &install_network(&["--http-addr", "0.0.0.0"]),
            None,
        )
        .unwrap_err();
        assert!(error.to_string().contains("unspecified address"));
        assert!(!config
            .definition_path(NativeServicePlatform::Linux)
            .exists());
        assert!(!network_settings_path(&config.home).exists());
        assert!(runner.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn p2p_transport_persists_in_network_json_and_keeps_service_definition_valid() {
        for platform in [NativeServicePlatform::Macos, NativeServicePlatform::Linux] {
            let (_root, config, definition) = install_on(platform, &["--p2p-transport", "none"]);
            assert!(
                !definition.contains("--p2p-transport"),
                "service definition must stay fixed so native validation accepts it: {definition}"
            );
            let manager = NativeServiceManager::with_runner(
                config.clone(),
                platform,
                StoppedSupervisor::default(),
            );
            assert!(
                manager.status().is_ok(),
                "installed definition must pass native service parsing on {platform:?}"
            );
            let persisted = NetworkSettings::read(&config.home).unwrap();
            assert_eq!(persisted.p2p_transport, Some(P2pTransportArg::None));
            assert_eq!(
                fs::read_to_string(network_settings_path(&config.home)).unwrap(),
                "{\n  \"p2p_transport\": \"none\"\n}\n"
            );

            let preserved = persisted.apply(&install_network(&["--http-port", "9494"]));
            assert_eq!(preserved.p2p_transport, Some(P2pTransportArg::None));

            let switched = preserved.apply(&install_network(&["--p2p-transport", "pinc"]));
            assert_eq!(switched.p2p_transport, Some(P2pTransportArg::Pinc));

            let reset = switched.apply(&install_network(&["--reset-network"]));
            assert_eq!(reset.p2p_transport, None);
            assert_eq!(reset, NetworkSettings::default());
        }
    }

    #[test]
    fn p2p_transport_resolution_conforms_to_lean_model() {
        use gents_lean_vocab::families::p2p_transport_config_resolve;

        #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum TransportChoice {
            Unset,
            None,
            Pinc,
        }

        impl From<TransportChoice> for Option<P2pTransportArg> {
            fn from(choice: TransportChoice) -> Self {
                match choice {
                    TransportChoice::Unset => None,
                    TransportChoice::None => Some(P2pTransportArg::None),
                    TransportChoice::Pinc => Some(P2pTransportArg::Pinc),
                }
            }
        }

        p2p_transport_config_resolve::replay::<P2pTransportArg, TransportChoice>(|input| {
            resolve_p2p_transport(
                input.cli.into(),
                input.env.into(),
                input.network_settings.into(),
                input.recorded_runtime.into(),
            )
        });
    }
}
