use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::args::ServiceNetworkArgs;
use crate::native_service::{CommandRunner, NativeServiceManager};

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
    pub p2p_bind_addr: Option<IpAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p2p_port: Option<u16>,
    /// Hubs as `<peer id>@<ip:port>`, at most [`MAX_P2P_HUBS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub p2p_hubs: Vec<String>,
    /// UDP addresses peers reach the node at that are on none of its
    /// interfaces, as in front of a NAT.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub p2p_public_addrs: Vec<SocketAddr>,
    /// The address the account's other devices reach this device's shared
    /// home at instead of the one it listens on, as through a forwarded
    /// port. It is set by editing the file or with `gents runtime server
    /// --reach-me-at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reach_me_at: Option<SocketAddr>,
}

/// The most hubs a node names.
pub const MAX_P2P_HUBS: usize = 4;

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
        let stored: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(&bytes)
            .with_context(|| format!("decoding network settings {}", path.display()))?;
        refuse_removed_keys(&path, &stored)?;
        let settings: Self = serde_json::from_value(serde_json::Value::Object(stored))
            .with_context(|| format!("decoding network settings {}", path.display()))?;
        settings
            .validate()
            .with_context(|| format!("network settings {}", path.display()))?;
        Ok(settings)
    }

    /// Writes the settings, or removes the file when none remain. Returns
    /// whether the persisted settings changed.
    pub fn persist(&self, home: &Path) -> Result<bool> {
        self.validate()?;
        if *self == Self::read(home)? {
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
    pub fn validate(&self) -> Result<()> {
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
        validate_p2p_hubs(&self.p2p_hubs)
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
            p2p_bind_addr: args.p2p_bind_addr.or(base.p2p_bind_addr),
            p2p_port: args.p2p_port.or(base.p2p_port),
            p2p_hubs: if args.p2p_hubs.is_empty() {
                base.p2p_hubs
            } else {
                args.p2p_hubs.clone()
            },
            p2p_public_addrs: if args.p2p_public_addrs.is_empty() {
                base.p2p_public_addrs
            } else {
                args.p2p_public_addrs.clone()
            },
            reach_me_at: base.reach_me_at,
        }
    }

    pub fn summary(&self) -> String {
        let http = SocketAddr::new(
            self.http_addr.unwrap_or(DEFAULT_HTTP_ADDR),
            self.http_port.unwrap_or(crate::state::DEFAULT_HTTP_PORT),
        );
        let p2p_addr = self.p2p_bind_addr.unwrap_or(DEFAULT_HTTP_ADDR);
        let p2p = match self.p2p_port.filter(|port| *port != 0) {
            Some(port) => SocketAddr::new(p2p_addr, port).to_string(),
            None => match p2p_addr {
                IpAddr::V4(addr) => format!("{addr}:random"),
                IpAddr::V6(addr) => format!("[{addr}]:random"),
            },
        };
        let hubs = if self.p2p_hubs.is_empty() {
            "none".to_string()
        } else {
            self.p2p_hubs.join(",")
        };
        let public = if self.p2p_public_addrs.is_empty() {
            "none".to_string()
        } else {
            self.p2p_public_addrs
                .iter()
                .map(SocketAddr::to_string)
                .collect::<Vec<_>>()
                .join(",")
        };
        format!(
            "network: http={http} p2p={p2p} p2p_public_addrs={public} p2p_hubs={hubs} (configured; applies at the next start)"
        )
    }
}

pub const DEFAULT_HTTP_ADDR: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// A hub is named by a peer id and the UDP address it is reached at, in the
/// transport's address grammar.
pub fn validate_p2p_hubs(hubs: &[String]) -> Result<()> {
    if hubs.len() > MAX_P2P_HUBS {
        bail!(
            "a node names at most {MAX_P2P_HUBS} P2P hubs, not {}",
            hubs.len()
        );
    }
    for hub in hubs {
        let named = gents::defra_node::defra_pinc::parse_public_peer_addr(hub)
            .is_ok_and(|(_, direct)| !direct.is_empty());
        if !named {
            bail!("P2P hub {hub:?} must be PEER_ID@IP:PORT");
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
    let settings = NetworkSettings::read(home)?.apply(network);
    settings.validate()?;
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

    const TAILNET: &[&str] = &[
        "--http-addr",
        "100.64.0.7",
        "--http-port",
        "9393",
        "--p2p-bind-addr",
        "0.0.0.0",
        "--p2p-port",
        "4455",
        "--p2p-hub",
        HUB,
        "--p2p-public-addr",
        "203.0.113.7:4455",
    ];

    const HUB: &str =
        "1dd587be0123456789abcdef0123456789abcdef0123456789abcdef01234567@192.0.2.10:4455";

    fn tailnet_settings() -> NetworkSettings {
        NetworkSettings {
            http_addr: Some("100.64.0.7".parse().unwrap()),
            http_port: Some(9393),
            http_port_picked: false,
            p2p_bind_addr: Some("0.0.0.0".parse().unwrap()),
            p2p_port: Some(4455),
            p2p_hubs: vec![HUB.to_string()],
            p2p_public_addrs: vec!["203.0.113.7:4455".parse().unwrap()],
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
            format!("{{\n  \"http_addr\": \"100.64.0.7\",\n  \"http_port\": 9393,\n  \"p2p_bind_addr\": \"0.0.0.0\",\n  \"p2p_port\": 4455,\n  \"p2p_hubs\": [\n    \"{HUB}\"\n  ],\n  \"p2p_public_addrs\": [\n    \"203.0.113.7:4455\"\n  ]\n}}\n")
        );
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
    fn malformed_or_too_many_hubs_are_refused() {
        for hub in [
            "no-address",
            "@192.0.2.1:1",
            "abc@not-an-address",
            "abc@192.0.2.1:1",
            "1dd587be0123456789abcdef0123456789abcdef0123456789abcdef01234567",
        ] {
            assert!(
                NetworkSettings::default()
                    .apply(&install_network(&["--p2p-hub", hub]))
                    .validate()
                    .is_err(),
                "{hub}"
            );
        }
        let five: Vec<&str> = std::iter::repeat_n(["--p2p-hub", HUB], 5)
            .flatten()
            .collect();
        assert!(NetworkSettings::default()
            .apply(&install_network(&five))
            .validate()
            .is_err());
    }

    #[test]
    fn summary_reports_effective_values() {
        assert_eq!(
            NetworkSettings::default().summary(),
            "network: http=127.0.0.1:9191 p2p=127.0.0.1:random p2p_public_addrs=none p2p_hubs=none (configured; applies at the next start)"
        );
        assert_eq!(
            tailnet_settings().summary(),
            format!("network: http=100.64.0.7:9393 p2p=0.0.0.0:4455 p2p_public_addrs=203.0.113.7:4455 p2p_hubs={HUB} (configured; applies at the next start)")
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
}
