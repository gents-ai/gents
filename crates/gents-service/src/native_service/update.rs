//! Native adapters for the constrained updater. No scripts or caller-selected
//! commands are accepted; argv always invokes this package's staged helper.
use super::*;
use std::collections::BTreeMap;

impl<R> NativeServiceManager<R>
where
    R: CommandRunner,
{
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub fn installed_executable_path(&self) -> Result<PathBuf> {
        self.definition_executable(&fs::read(self.config.definition_path(self.platform))?)
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub fn definition_owned_by_home(&self) -> Result<bool> {
        let path = self.config.definition_path(self.platform);
        if !path.is_file() {
            return Ok(false);
        }
        Ok(
            normalize_absolute(&installed_home(self.platform, &fs::read(path)?)?)?
                == normalize_absolute(&self.config.home)?,
        )
    }

    /// A managed update is an explicit executable selection. Automatic desktop
    /// package refresh must not replace it with the package's possibly older
    /// build. This path observation is a negative overwrite fence, not identity
    /// or authorization; the existing native home checks still apply.
    pub fn has_managed_executable(&self) -> Result<bool> {
        let path = self.config.definition_path(self.platform);
        if !path.is_file() {
            return Ok(false);
        }
        let installed = normalize_absolute(&self.definition_executable(&fs::read(path)?)?)?;
        let root = normalize_absolute(&self.config.home)?
            .join(gents_store::local::home::SERVICE_UPDATES_DIR_NAME);
        let Ok(relative) = installed.strip_prefix(root) else {
            return Ok(false);
        };
        let mut components = relative.components();
        let valid_uuid = components
            .next()
            .and_then(|c| c.as_os_str().to_str())
            .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok());
        if !valid_uuid {
            return Ok(false);
        }
        let rest: Vec<_> = components.map(|c| c.as_os_str()).collect();
        let is_managed_bundle = matches!(
            rest.as_slice(),
            [bundle, contents, macos, exec]
                if *bundle == std::ffi::OsStr::new("gents.app")
                    && *contents == std::ffi::OsStr::new("Contents")
                    && *macos == std::ffi::OsStr::new("MacOS")
                    && exec
                        .to_str()
                        .is_some_and(crate::service_update::files::is_safe_bundle_executable_name)
        );
        Ok(rest.as_slice() == [std::ffi::OsStr::new("gents")] || is_managed_bundle)
    }

    /// Automatic desktop mutations must yield while a native handoff owns its
    /// definition. Expired operations that never acknowledged cannot retire.
    pub fn pending_update(&self) -> Result<Option<uuid::Uuid>> {
        let root = self
            .config
            .home
            .join(gents_store::local::home::SERVICE_UPDATES_DIR_NAME);
        if !root.is_dir() {
            return Ok(None);
        }
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|s| uuid::Uuid::parse_str(s).ok())
            else {
                continue;
            };
            let path = entry.path();
            if !path.join("receipt.json").is_file() {
                continue;
            }
            let receipt: serde_json::Value =
                serde_json::from_slice(&fs::read(path.join("receipt.json"))?)?;
            let phase: gents_protocol::serve_lifecycle::update::Phase =
                serde_json::from_value(receipt["phase"].clone())?;
            if matches!(
                phase,
                gents_protocol::serve_lifecycle::update::Phase::Healthy
                    | gents_protocol::serve_lifecycle::update::Phase::Failed
            ) {
                continue;
            }
            if matches!(
                phase,
                gents_protocol::serve_lifecycle::update::Phase::Staged
                    | gents_protocol::serve_lifecycle::update::Phase::Registered
            ) {
                let plan: serde_json::Value =
                    serde_json::from_slice(&fs::read(path.join("plan.json"))?)?;
                let deadline = chrono::DateTime::parse_from_rfc3339(
                    plan["accepted_deadline"]
                        .as_str()
                        .context("update acceptance deadline")?,
                )?;
                if chrono::Utc::now() >= deadline {
                    continue;
                }
            }
            return Ok(Some(id));
        }
        Ok(None)
    }

    pub fn definition_executable(&self, bytes: &[u8]) -> Result<PathBuf> {
        self.ensure_owned_definition(bytes)?;
        executable(self.platform, bytes)
    }

    pub fn definition_env_value(
        &self,
        bytes: &[u8],
        key: &str,
    ) -> Result<super::environment::DefinitionEnvValue> {
        self.ensure_owned_definition(bytes)?;
        super::environment::read_definition_env_value(self.platform, bytes, key)
    }

    pub fn restore_unstarted_definition(&self, expected: &[u8], prior: &[u8]) -> Result<()> {
        self.install_update_definition(expected, prior)
    }

    pub fn update_snapshot(&self) -> Result<(Vec<u8>, PathBuf, bool)> {
        let bytes = fs::read(self.config.definition_path(self.platform))?;
        self.ensure_owned_definition(&bytes)?;
        let executable = executable(self.platform, &bytes)?;
        let status = self.status()?;
        anyhow::ensure!(
            status.running,
            "managed update requires a running native service"
        );
        Ok((bytes, executable, status.enabled))
    }

    pub fn update_definition(
        &self,
        before: &[u8],
        replacement: Option<&BTreeMap<String, String>>,
    ) -> Result<Vec<u8>> {
        self.ensure_owned_definition(before)?;
        let mut definition = String::from_utf8(before.to_vec())?;
        match self.platform {
            NativeServicePlatform::Macos => {
                let mut value = plist::Value::from_reader_xml(before)?;
                let dict = value.as_dictionary_mut().context("service dictionary")?;
                // Preserve all installed properties, including bundle association,
                // log paths and managed environment, rather than re-rendering defaults.
                // The system-log flag is installer-owned, so a definition written
                // before it existed gains it here as a fresh install renders it.
                let args = dict
                    .get_mut("ProgramArguments")
                    .and_then(plist::Value::as_array_mut)
                    .context("service argv")?;
                args[0] = plist::Value::String(
                    self.config
                        .executable
                        .to_str()
                        .context("executable UTF-8")?
                        .to_owned(),
                );
                if !args
                    .iter()
                    .any(|arg| arg.as_string() == Some(SYSTEM_LOG_FLAG))
                {
                    args.push(plist::Value::String(SYSTEM_LOG_FLAG.to_owned()));
                }
                if let Some(replacement_env) = replacement {
                    let desktop_bundle = dict.contains_key("AssociatedBundleIdentifiers");
                    let env = dict
                        .get_mut("EnvironmentVariables")
                        .and_then(plist::Value::as_dictionary_mut)
                        .context("service environment")?;
                    env.retain(|key, _| matches!(key.as_str(), "PATH" | "HOME"));
                    if desktop_bundle && !replacement_env.contains_key(STORE_MEMORY_ENV) {
                        env.insert(
                            STORE_MEMORY_ENV.to_owned(),
                            plist::Value::String(DESKTOP_STORE_MEMORY.to_owned()),
                        );
                    }
                }
                let mut out = Vec::new();
                value.to_writer_xml(&mut out)?;
                definition = String::from_utf8(out)?;
            }
            NativeServicePlatform::Linux => {
                let old = executable(self.platform, before)?;
                let old = systemd_quote(old.to_str().context("installed executable UTF-8")?, true)?;
                let new = systemd_quote(
                    self.config
                        .executable
                        .to_str()
                        .context("executable UTF-8")?,
                    true,
                )?;
                let flag = format!(" {}", systemd_arg(SYSTEM_LOG_FLAG)?);
                definition = definition
                    .lines()
                    .map(|line| {
                        if line.starts_with("ExecStart=") {
                            let line = line.replacen(&old, &new, 1);
                            if line.ends_with(&flag) {
                                line
                            } else {
                                line + &flag
                            }
                        } else {
                            line.to_owned()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n";
            }
        }
        if let Some(replacement) = replacement {
            if self.platform == NativeServicePlatform::Linux {
                definition = environment::without_custom_directives(&definition)?;
            }
            definition = environment::apply(self.platform, definition, None, Some(replacement))?;
        }
        Ok(definition.into_bytes())
    }

    pub fn install_update_definition(&self, expected: &[u8], replacement: &[u8]) -> Result<()> {
        let _lock = self.lock_linux_definition()?;
        let path = self.config.definition_path(self.platform);
        anyhow::ensure!(
            fs::read(&path)? == expected,
            "service definition changed since update acceptance"
        );
        self.ensure_owned_definition(replacement)?;
        anyhow::ensure!(
            !self.status()?.is_active_or_transitioning(),
            "service must be unloaded before replacement"
        );
        atomic_write(&path, replacement)?;
        #[cfg(unix)]
        fs::File::open(path.parent().context("native service directory")?)?.sync_all()?;
        if self.platform == NativeServicePlatform::Linux {
            self.run_checked("systemctl", &["--user".into(), "daemon-reload".into()])?;
        }
        Ok(())
    }

    /// Remove only this operation's fixed helper registration after its terminal
    /// receipt is durable. Unloading our own job may terminate this process.
    pub fn unregister_updater(&self, directory: &Path, id: uuid::Uuid) -> Result<()> {
        let label = format!("{SERVICE_LABEL}.update-{id}");
        match self.platform {
            NativeServicePlatform::Macos => {
                let path = directory.join("updater.plist");
                if path.exists() {
                    fs::remove_file(path)?;
                }
                let target = format!("gui/{}/{label}", self.current_uid()?);
                let _ = self.run_allow_failure("launchctl", &["bootout".into(), target.into()])?;
            }
            NativeServicePlatform::Linux => {
                let unit = format!("{label}.service");
                let path = self.config.service_config_dir.join(&unit);
                if path.exists() {
                    fs::remove_file(path)?;
                }
                self.run_checked("systemctl", &["--user".into(), "daemon-reload".into()])?;
                let _ = self.run_allow_failure(
                    "systemctl",
                    &[
                        "--user".into(),
                        "stop".into(),
                        "--no-block".into(),
                        unit.into(),
                    ],
                )?;
            }
        }
        Ok(())
    }

    pub fn register_updater(&self, directory: &Path, id: uuid::Uuid) -> Result<()> {
        let label = format!("{SERVICE_LABEL}.update-{id}");
        let helper = crate::service_update::files::staged_executable_path(directory, "helper")?;
        let home = self.config.home.to_str().context("home UTF-8")?;
        match self.platform {
            NativeServicePlatform::Macos => {
                let mut dict = plist::Dictionary::new();
                dict.insert("Label".into(), label.clone().into());
                dict.insert(
                    "ProgramArguments".into(),
                    plist::Value::Array(
                        [
                            helper.to_str().context("helper UTF-8")?,
                            "service",
                            "update-run",
                            "--home",
                            home,
                            &id.to_string(),
                        ]
                        .into_iter()
                        .map(|s| plist::Value::String(s.to_owned()))
                        .collect(),
                    ),
                );
                dict.insert("RunAtLoad".into(), true.into());
                let mut keep = plist::Dictionary::new();
                keep.insert("SuccessfulExit".into(), false.into());
                dict.insert("KeepAlive".into(), plist::Value::Dictionary(keep));
                dict.insert("ThrottleInterval".into(), 5u64.into());
                dict.insert(
                    "StandardErrorPath".into(),
                    directory
                        .join("helper.log")
                        .to_str()
                        .context("log UTF-8")?
                        .into(),
                );
                let path = directory.join("updater.plist");
                let mut bytes = Vec::new();
                plist::Value::Dictionary(dict).to_writer_xml(&mut bytes)?;
                atomic_write(&path, &bytes)?;
                let domain = format!("gui/{}", self.current_uid()?);
                let target = format!("{domain}/{label}");
                let current =
                    self.run_allow_failure("launchctl", &["print".into(), target.clone().into()])?;
                ensure_launchd_result(&current, LaunchdOperation::Inspect)?;
                if !current.success {
                    self.run_checked(
                        "launchctl",
                        &["bootstrap".into(), domain.into(), path.into_os_string()],
                    )?;
                } else if !launchd_is_running(&current.stdout) {
                    self.run_checked("launchctl", &["kickstart".into(), target.into()])?;
                }
            }
            NativeServicePlatform::Linux => {
                let unit = format!("{label}.service");
                let quote = |s: &str| systemd_quote(s, true);
                let definition = format!("[Unit]\nDescription=Gents managed runtime update\nStartLimitIntervalSec=0\n[Service]\nType=exec\nExecStart={} service update-run --home {} {}\nRestart=on-failure\nRestartSec=5\nTimeoutStartSec=infinity\n", quote(helper.to_str().context("helper UTF-8")?)?, quote(home)?, id);
                atomic_write(
                    &self.config.service_config_dir.join(&unit),
                    definition.as_bytes(),
                )?;
                self.run_checked("systemctl", &["--user".into(), "daemon-reload".into()])?;
                self.run_checked("systemctl", &["--user".into(), "start".into(), unit.into()])?;
            }
        }
        Ok(())
    }
}

fn executable(platform: NativeServicePlatform, bytes: &[u8]) -> Result<PathBuf> {
    let text = std::str::from_utf8(bytes)?;
    Ok(match platform {
        NativeServicePlatform::Macos => launchd_executable(text)?,
        NativeServicePlatform::Linux => systemd_executable(text)?,
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::UpdateRunner as Runner;
    fn config(root: &Path) -> NativeServiceConfig {
        NativeServiceConfig {
            home: root.join("node"),
            executable: root.join("staged gents"),
            user_home: root.into(),
            service_config_dir: root.into(),
            search_path: Some("/bin".into()),
            associated_bundle_id: Some("ai.gents.desktop".into()),
            stderr_path: Some(root.join("stderr.log")),
        }
    }
    #[test]
    fn desktop_preserves_explicit_update_selection_and_yields_to_pending_handoffs() {
        for platform in [NativeServicePlatform::Macos, NativeServicePlatform::Linux] {
            let dir = tempfile::tempdir().unwrap();
            let mut config = config(dir.path());
            let id = uuid::Uuid::new_v4();
            let operation = config
                .home
                .join(gents_store::local::home::SERVICE_UPDATES_DIR_NAME)
                .join(id.to_string());
            fs::create_dir_all(&operation).unwrap();
            config.executable = operation.join("gents");
            let manager =
                NativeServiceManager::with_runner(config.clone(), platform, Runner::default());
            fs::write(
                config.definition_path(platform),
                render(platform, &config).unwrap(),
            )
            .unwrap();
            assert!(manager.has_managed_executable().unwrap());
            if platform == NativeServicePlatform::Macos {
                for exec_name in ["gents", "gents-runtime"] {
                    let mut bundled = config.clone();
                    bundled.executable =
                        operation.join(format!("gents.app/Contents/MacOS/{exec_name}"));
                    let bundled_manager = NativeServiceManager::with_runner(
                        bundled.clone(),
                        platform,
                        Runner::default(),
                    );
                    fs::write(
                        bundled.definition_path(platform),
                        render(platform, &bundled).unwrap(),
                    )
                    .unwrap();
                    assert!(bundled_manager.has_managed_executable().unwrap());
                }
                fs::write(
                    config.definition_path(platform),
                    render(platform, &config).unwrap(),
                )
                .unwrap();
            }
            fs::write(operation.join("receipt.json"), r#"{"phase":"accepted"}"#).unwrap();
            assert_eq!(manager.pending_update().unwrap(), Some(id));
            fs::write(operation.join("receipt.json"), r#"{"phase":"healthy"}"#).unwrap();
            assert_eq!(manager.pending_update().unwrap(), None);
            assert!(manager.has_managed_executable().unwrap());
        }
    }

    #[test]
    fn replacement_preserves_properties_and_environment_on_both_supervisors() {
        for platform in [NativeServicePlatform::Macos, NativeServicePlatform::Linux] {
            let dir = tempfile::tempdir().unwrap();
            let old = config(dir.path());
            let definition = render(platform, &old).unwrap();
            let custom = BTreeMap::from([("FLEET_HOST".into(), "laptop".into())]);
            let definition = environment::apply(platform, definition, None, Some(&custom)).unwrap();
            let mut next = old;
            next.executable = dir.path().join("next binary");
            let manager =
                NativeServiceManager::with_runner(next.clone(), platform, Runner::default());
            let result = manager
                .update_definition(definition.as_bytes(), None)
                .unwrap();
            assert_eq!(executable(platform, &result).unwrap(), next.executable);
            let text = String::from_utf8(result).unwrap();
            assert!(text.contains("FLEET_HOST"));
            assert!(text.contains("laptop"));
            assert!(text.contains("stderr.log"));
            if platform == NativeServicePlatform::Macos {
                assert!(text.contains("ai.gents.desktop"));
            }
            let result = manager
                .update_definition(definition.as_bytes(), Some(&BTreeMap::new()))
                .unwrap();
            let text = String::from_utf8(result).unwrap();
            assert!(!text.contains("FLEET_HOST"));
            assert!(text.contains(SYSTEM_LOG_FLAG));
            if platform == NativeServicePlatform::Macos {
                let plist = plist::Value::from_reader_xml(text.as_bytes()).unwrap();
                assert_eq!(
                    plist
                        .as_dictionary()
                        .and_then(|dict| dict.get("EnvironmentVariables"))
                        .and_then(plist::Value::as_dictionary)
                        .and_then(|env| env.get("HOME"))
                        .and_then(plist::Value::as_string),
                    next.user_home.to_str(),
                    "the LaunchAgent runs with the installer's HOME"
                );
            }
        }
    }
    #[test]
    fn an_update_gives_a_definition_without_the_system_log_flag_the_installed_argv() {
        for (platform, flag) in [
            (
                NativeServicePlatform::Macos,
                format!("<string>{SYSTEM_LOG_FLAG}</string>"),
            ),
            (
                NativeServicePlatform::Linux,
                format!(" \"{SYSTEM_LOG_FLAG}\""),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let old = config(dir.path());
            let current = render(platform, &old).unwrap();
            assert_eq!(current.matches(&flag).count(), 1, "{current}");
            let earlier = current.replace(&flag, "");
            let mut next = old;
            next.executable = dir.path().join("next binary");
            let fresh = render(platform, &next).unwrap();
            let manager =
                NativeServiceManager::with_runner(next.clone(), platform, Runner::default());
            for before in [&earlier, &current] {
                let result = manager.update_definition(before.as_bytes(), None).unwrap();
                let text = String::from_utf8(result).unwrap();
                assert_eq!(text.matches(&flag).count(), 1, "{text}");
                match platform {
                    NativeServicePlatform::Macos => assert_eq!(
                        launchd_arguments(&text).unwrap(),
                        launchd_arguments(&fresh).unwrap()
                    ),
                    NativeServicePlatform::Linux => assert_eq!(text, fresh),
                }
                fs::write(next.definition_path(platform), &text).unwrap();
                assert!(manager.definition_log_current().unwrap(), "{platform:?}");
                assert!(!manager.refresh_definition_file().unwrap(), "{platform:?}");
            }
        }
    }

    #[test]
    fn updater_is_a_separate_supervisor_job_with_fixed_argv() {
        for platform in [NativeServicePlatform::Macos, NativeServicePlatform::Linux] {
            let dir = tempfile::tempdir().unwrap();
            let manager =
                NativeServiceManager::with_runner(config(dir.path()), platform, Runner::default());
            let id = uuid::Uuid::new_v4();
            manager.register_updater(dir.path(), id).unwrap();
            let calls = manager.runner.calls.borrow();
            assert!(!calls
                .iter()
                .any(|(_, args)| args.iter().any(|arg| arg == "stop" || arg == "bootout")));
            let text = match platform {
                NativeServicePlatform::Macos => {
                    fs::read_to_string(dir.path().join("updater.plist")).unwrap()
                }
                NativeServicePlatform::Linux => fs::read_to_string(
                    dir.path()
                        .join(format!("{SERVICE_LABEL}.update-{id}.service")),
                )
                .unwrap(),
            };
            assert!(text.contains("update-run"));
            assert!(text.contains(&id.to_string()));
            assert!(!text.contains("/bin/sh"));
            assert!(!text.contains("PartOf="));
        }
    }

    #[test]
    fn register_updater_uses_staged_helper_app_bundle_executable() {
        let dir = tempfile::tempdir().unwrap();
        let helper_macos = dir.path().join("helper.app/Contents/MacOS");
        fs::create_dir_all(&helper_macos).unwrap();
        fs::write(
            dir.path().join("helper.app/Contents/Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleExecutable</key><string>gents</string>
</dict></plist>"#,
        )
        .unwrap();
        fs::write(helper_macos.join("gents"), b"fixture").unwrap();
        let manager = NativeServiceManager::with_runner(
            config(dir.path()),
            NativeServicePlatform::Macos,
            Runner::default(),
        );
        let id = uuid::Uuid::new_v4();
        manager.register_updater(dir.path(), id).unwrap();
        let plist = plist::Value::from_file(dir.path().join("updater.plist")).unwrap();
        let args = plist
            .as_dictionary()
            .unwrap()
            .get("ProgramArguments")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(
            args[0].as_string().unwrap(),
            helper_macos.join("gents").to_string_lossy()
        );
    }
    #[test]
    fn registration_failure_never_stops_or_replaces_the_runtime() {
        for platform in [NativeServicePlatform::Macos, NativeServicePlatform::Linux] {
            let dir = tempfile::tempdir().unwrap();
            let runner = Runner {
                fail_registration: true,
                ..Default::default()
            };
            let config = config(dir.path());
            let path = config.definition_path(platform);
            fs::write(&path, "unchanged runtime definition").unwrap();
            let manager = NativeServiceManager::with_runner(config, platform, runner);
            assert!(manager
                .register_updater(dir.path(), uuid::Uuid::new_v4())
                .is_err());
            assert_eq!(
                fs::read_to_string(path).unwrap(),
                "unchanged runtime definition"
            );
            assert!(!manager
                .runner
                .calls
                .borrow()
                .iter()
                .any(|(_, args)| args.iter().any(|arg| arg == "stop" || arg == "bootout")));
        }
    }
}
