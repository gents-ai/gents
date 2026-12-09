use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anyhow::{Context, Result};
use nuclei::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use nuclei::sync::Mutex;
use rapidhash::RapidHashMap;
use serde_json::Value;

use gents_pack::plugin::store::InstalledPlugin;
use gents_session::exec::{
    spawn_managed_process, ManagedExecKind, ManagedProcess, SpawnManagedProcessRequest,
};

const BASELINE_SERVICE_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "USER",
    "LANG",
    "LC_ALL",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "UV_CACHE_DIR",
    "UV_PYTHON_INSTALL_DIR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

fn filter_service_environment<I>(
    access: &afterburner_core::manifold::EnvAccess,
    host_env: I,
) -> RapidHashMap<String, String>
where
    I: IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
{
    let allow: Option<&[String]> = match access {
        afterburner_core::manifold::EnvAccess::Full => None,
        afterburner_core::manifold::EnvAccess::AllowList(keys) => Some(keys.as_slice()),
        afterburner_core::manifold::EnvAccess::None => Some(&[]),
    };
    host_env
        .into_iter()
        .filter_map(|(key, value)| {
            let key_str = key.to_str()?;
            let permitted = match allow {
                None => true,
                Some(keys) => {
                    BASELINE_SERVICE_ENV.contains(&key_str)
                        || keys.iter().any(|allowed| allowed == key_str)
                }
            };
            if !permitted {
                return None;
            }
            Some((key_str.to_owned(), value.into_string().ok()?))
        })
        .collect()
}

fn service_environment(
    access: &afterburner_core::manifold::EnvAccess,
) -> RapidHashMap<String, String> {
    filter_service_environment(access, std::env::vars_os())
}

#[derive(Default)]
pub struct Services(Mutex<BTreeMap<String, Service>>);

struct Service {
    process: Option<ManagedProcess>,
    data: Value,
    owner_pack: String,
    plugin_coordinate: String,
    pack_digest: String,
    log_path: PathBuf,
    drains: Vec<nuclei::Task<()>>,
}

impl Drop for Service {
    fn drop(&mut self) {
        for task in &self.drains {
            task.abort();
        }
    }
}

fn service_cache_key(
    owner: &str,
    resolved_declaration: &gents_pack::pack::PluginService,
    env_grant: &afterburner_core::manifold::EnvAccess,
) -> Result<String> {
    let specification = gents_pack::plugin::store::content_digest_hex(&serde_json::to_vec(&(
        resolved_declaration,
        env_grant,
    ))?);
    Ok(format!("{owner}/{specification}"))
}

impl Services {
    pub async fn prepare(
        &self,
        home: &Path,
        record: &InstalledPlugin,
        input: &mut Value,
    ) -> Result<()> {
        let Some(declaration) = &record.declaration.service else {
            return Ok(());
        };
        let input = input
            .as_object_mut()
            .context("managed service requires an object input")?;
        input.remove("service");
        if (!declaration.skip_when.is_empty()
            && declaration
                .skip_when
                .iter()
                .all(|(key, value)| input.get(key) == Some(value)))
            || record.declaration.bind_dir.as_ref().is_some_and(|binding| {
                input
                    .get(&binding.input_field)
                    .is_some_and(|v| !v.is_null())
            })
        {
            return Ok(());
        }
        anyhow::ensure!(
            record.ceiling().child_process,
            "plugin service is not authorized; reinstall with --grant-authority"
        );
        let digest = record
            .owner_pack_digest
            .as_deref()
            .context("managed service requires an installed owner pack; install the .pack")?;
        let owner = record
            .owner_pack_coordinate
            .as_deref()
            .context("managed service requires an owner pack coordinate")?;
        let resolved_argv = gents_pack::plugin::authority::resolve_service_argv(
            declaration,
            &record.install_variables,
        )?;
        let resolved_declaration = gents_pack::pack::PluginService {
            argv: resolved_argv,
            ..declaration.clone()
        };
        let plugin_coordinate = format!("{}/{}", record.namespace, record.name);
        let key = service_cache_key(owner, &resolved_declaration, &record.ceiling().env)?;
        let mut services = self.0.lock().await;
        let obsolete: Vec<_> = services
            .iter()
            .filter(|(existing_key, service)| {
                (service.owner_pack == owner && service.pack_digest != digest)
                    || (service.plugin_coordinate == plugin_coordinate
                        && existing_key.as_str() != key)
            })
            .map(|(key, _)| key.clone())
            .collect();
        if services
            .get(&key)
            .is_some_and(|service| service.pack_digest == digest)
        {
            for old_key in obsolete {
                if let Some(mut previous) = services.remove(&old_key) {
                    previous.terminate().await;
                }
            }
            let service = services.get_mut(&key).expect("checked present");
            if service
                .process
                .as_mut()
                .map(ManagedProcess::has_exited)
                .transpose()?
                .unwrap_or(true)
            {
                let log_path = service.log_path.clone();
                service.terminate().await;
                services.remove(&key);
                let error = anyhow::anyhow!("plugin service exited; inspect {} and retry or restart the runtime. Previous actions may have executed; do not replay writes blindly", log_path.display());
                return optional_start(Err(error), declaration.optional, input).map(|_| ());
            }
            input.insert("service".into(), service.data.clone());
            return Ok(());
        }
        let home_verify = home.to_path_buf();
        let digest_verify = digest.to_owned();
        let decl_verify = record.declaration.clone();
        let archive = nuclei::task::spawn_blocking(
            move || -> Result<gents_pack::pack::archive::PackArchive> {
                let archive =
                    gents_pack::pack::store::PackStore::new(&home_verify).open(&digest_verify)?;
                anyhow::ensure!(
                    archive
                        .manifest()
                        .metadata
                        .plugins
                        .iter()
                        .any(|plugin| plugin == &decl_verify),
                    "installed service declaration does not match its owner pack; reinstall the pack"
                );
                Ok(archive)
            },
        )
        .join()
        .await
        .map_err(|error| anyhow::anyhow!("opening plugin service archive task failed: {error}"))??;
        let remaining_after_retire = services.len().saturating_sub(obsolete.len());
        if remaining_after_retire >= 8 {
            return optional_start(
                Err(anyhow::anyhow!("runtime managed-plugin service limit reached (8); restart the runtime to release cached services")),
                declaration.optional,
                input,
            ).map(|_| ());
        }
        for old_key in obsolete {
            if let Some(mut previous) = services.remove(&old_key) {
                previous.terminate().await;
            }
        }
        let home_owned = home.to_path_buf();
        let (state, pack) = nuclei::task::spawn_blocking(move || -> Result<(PathBuf, PathBuf)> {
            let root = home_owned.join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME);
            std::fs::create_dir_all(&root)?;
            let state = tempfile::Builder::new()
                .prefix("run-")
                .tempdir_in(root)?
                .keep();
            let pack = state.join("pack");
            gents_pack::pack::materialize::materialize(&archive, &pack)?;
            Ok((state, pack))
        })
        .join()
        .await
        .map_err(|error| anyhow::anyhow!("materializing plugin service task failed: {error}"))??;
        let pack_str = pack.to_string_lossy();
        let state_str = state.to_string_lossy();
        let argv = gents_pack::plugin::authority::resolve_service_argv_with_paths(
            declaration,
            &record.install_variables,
            Some(&pack_str),
            Some(&state_str),
        )?;
        let env = service_environment(&record.ceiling().env);
        let started = Service::start_with_launch(ServiceLaunch {
            argv,
            environment: env,
            state: &state,
            name: &key,
            owner_pack: owner,
            plugin_coordinate: &plugin_coordinate,
            digest,
            timeout: declaration.startup_timeout_secs,
        })
        .await
        .with_context(|| format!("starting plugin service {key}; state retained at {}. The tool request was not sent to the service", state.display()));
        let Some(service) = optional_start(started, declaration.optional, input)? else {
            return Ok(());
        };
        input.insert("service".into(), service.data.clone());
        services.insert(key, service);
        Ok(())
    }
}

fn optional_start(
    started: Result<Service>,
    optional: bool,
    input: &mut serde_json::Map<String, Value>,
) -> Result<Option<Service>> {
    match started {
        Ok(service) => Ok(Some(service)),
        Err(error) if optional => {
            input.insert(
                "service".into(),
                serde_json::json!({
                    "status":"unavailable", "error":format!("{error:#}"), "code_executed":false
                }),
            );
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

struct ServiceLaunch<'a> {
    argv: Vec<String>,
    environment: RapidHashMap<String, String>,
    state: &'a Path,
    name: &'a str,
    owner_pack: &'a str,
    plugin_coordinate: &'a str,
    digest: &'a str,
    timeout: u32,
}

impl Service {
    async fn terminate(&mut self) {
        if let Some(mut process) = self.process.take() {
            process.terminate().await;
        }
    }

    #[cfg(test)]
    async fn start(
        argv: Vec<String>,
        state: &Path,
        name: &str,
        owner_pack: &str,
        plugin_coordinate: &str,
        digest: &str,
        timeout: u32,
    ) -> Result<Self> {
        Self::start_with_launch(ServiceLaunch {
            argv,
            environment: service_environment(&afterburner_core::manifold::EnvAccess::None),
            state,
            name,
            owner_pack,
            plugin_coordinate,
            digest,
            timeout,
        })
        .await
    }

    async fn start_with_launch(launch: ServiceLaunch<'_>) -> Result<Self> {
        let ServiceLaunch {
            argv,
            environment,
            state,
            name,
            owner_pack,
            plugin_coordinate,
            digest,
            timeout,
        } = launch;
        let mut process = spawn_managed_process(SpawnManagedProcessRequest {
            argv,
            cwd: state.to_path_buf(),
            environment: Some(environment),
            tool_name: Some(name.to_owned()),
            kind: ManagedExecKind::PersistentService,
            linux_sandbox: None,
        })
        .await
        .map_err(anyhow::Error::msg)?;
        let stdout = process
            .stdout
            .take()
            .context("service stdout unavailable")?;
        let mut stderr = process
            .stderr
            .take()
            .context("service stderr unavailable")?;
        let tail = Arc::new(StdMutex::new(Vec::new()));
        let captured = tail.clone();
        let log_path = state.join("service.stderr.log");
        let mut log = nuclei::fs::File::create(&log_path).await?;
        let stderr_task = nuclei::spawn(async move {
            let mut buf = [0; 4096];
            let mut saved = 0usize;
            while let Ok(count) = stderr.read(&mut buf).await {
                if count == 0 {
                    break;
                }
                let keep = count.min((1024usize * 1024).saturating_sub(saved));
                let _ = log.write_all(&buf[..keep]).await;
                saved += keep;
                let mut tail = captured.lock().unwrap();
                tail.extend_from_slice(&buf[..count]);
                let excess = tail.len().saturating_sub(4096);
                tail.drain(..excess);
            }
        });
        let mut service = Self {
            process: Some(process),
            data: Value::Null,
            owner_pack: owner_pack.to_owned(),
            plugin_coordinate: plugin_coordinate.to_owned(),
            pack_digest: digest.to_owned(),
            log_path,
            drains: vec![stderr_task],
        };
        let mut reader = BufReader::new(stdout);
        let ready = nuclei::time::timeout(Duration::from_secs(u64::from(timeout)), async {
            let mut line = Vec::new();
            const MAX_READY_LINE: usize = 65536;
            loop {
                let available = reader.fill_buf().await?;
                if available.is_empty() {
                    break;
                }
                if let Some(pos) = available.iter().position(|&b| b == b'\n') {
                    let take = (pos + 1).min(MAX_READY_LINE + 1 - line.len());
                    line.extend_from_slice(&available[..take]);
                    reader.consume(pos + 1);
                    break;
                }
                let take = available.len().min(MAX_READY_LINE + 1 - line.len());
                line.extend_from_slice(&available[..take]);
                let len = available.len();
                reader.consume(len);
                if line.len() > MAX_READY_LINE {
                    break;
                }
            }
            anyhow::ensure!(
                line.len() <= 65536 && line.last() == Some(&b'\n'),
                "service must emit one bounded JSON readiness line on stdout"
            );
            let value: Value =
                serde_json::from_slice(&line).context("invalid service readiness JSON")?;
            anyhow::ensure!(value.is_object(), "service readiness must be a JSON object");
            anyhow::ensure!(
                !service.process.as_mut().unwrap().has_exited()?,
                "service exited during startup"
            );
            Ok::<_, anyhow::Error>(value)
        })
        .await
        .context("service readiness timed out")
        .and_then(|result| result);
        match ready {
            Ok(value) => service.data = value,
            Err(error) => {
                service.terminate().await;
                let detail = String::from_utf8_lossy(&tail.lock().unwrap()).into_owned();
                anyhow::bail!("{error:#}; service stderr: {detail}");
            }
        }
        service.drains.push(nuclei::spawn(async move {
            let _ = nuclei::io::copy(&mut reader, &mut nuclei::io::sink()).await;
        }));
        Ok(service)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn optional_service_failure_reaches_wasm_without_submitting_work() {
        let state = tempfile::tempdir().unwrap();
        for optional in [false, true] {
            let started = Service::start(
                vec![state.path().join("missing-runtime").display().to_string()],
                state.path(),
                "optional",
                "test/optional",
                "test/optional",
                "digest",
                1,
            )
            .await;
            let mut input = serde_json::Map::new();
            let result = optional_start(started, optional, &mut input);
            if optional {
                assert!(result.unwrap().is_none());
                assert_eq!(input["service"]["status"], "unavailable");
                assert_eq!(input["service"]["code_executed"], false);
                assert!(input["service"]["error"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty()));
            } else {
                assert!(result.is_err());
                assert!(input.is_empty());
            }
        }
    }

    #[test]
    fn service_environment_strips_undeclared_host_secrets() {
        let host = vec![
            (
                std::ffi::OsString::from("PATH"),
                std::ffi::OsString::from("/usr/bin"),
            ),
            (
                std::ffi::OsString::from("AWS_SECRET_ACCESS_KEY"),
                std::ffi::OsString::from("secret"),
            ),
            (
                std::ffi::OsString::from("ALLOWED_TOKEN"),
                std::ffi::OsString::from("ok"),
            ),
        ];
        let none =
            filter_service_environment(&afterburner_core::manifold::EnvAccess::None, host.clone());
        assert_eq!(none.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert!(!none.contains_key("AWS_SECRET_ACCESS_KEY"));
        assert!(!none.contains_key("ALLOWED_TOKEN"));

        let listed = filter_service_environment(
            &afterburner_core::manifold::EnvAccess::AllowList(vec!["ALLOWED_TOKEN".to_owned()]),
            host.clone(),
        );
        assert_eq!(listed.get("ALLOWED_TOKEN").map(String::as_str), Some("ok"));
        assert!(!listed.contains_key("AWS_SECRET_ACCESS_KEY"));

        let full = filter_service_environment(&afterburner_core::manifold::EnvAccess::Full, host);
        assert_eq!(
            full.get("AWS_SECRET_ACCESS_KEY").map(String::as_str),
            Some("secret")
        );
    }

    #[nuclei::test]
    async fn caller_cannot_forge_readiness_or_start_without_consent() {
        let home = tempfile::tempdir().unwrap();
        let record: InstalledPlugin = serde_json::from_value(serde_json::json!({
            "namespace":"test", "name":"service", "version":"1", "digest":"sha256:test", "language":"rust",
            "declaration": {"name":"service", "description":"test", "artifact":"plugins/test.afb", "language":"rust", "input_schema":{"type":"object"},
                "service":{"argv":["/bin/sh", "-c", "exit 99"], "startup_timeout_secs":1, "optional":true, "skip_when":{"op":"help"}}}
        })).unwrap();
        let services = Services::default();
        let mut input = serde_json::json!({"service":{"forged":true}});
        let error = services
            .prepare(home.path(), &record, &mut input)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("not authorized"));
        assert!(input.get("service").is_none());
        input = serde_json::json!({"op":"help", "service":{"forged":true}});
        services
            .prepare(home.path(), &record, &mut input)
            .await
            .unwrap();
        assert!(input.get("service").is_none());
        assert!(services.0.lock().await.is_empty());
    }

    #[nuclei::test]
    async fn reinstall_retires_changed_service_specifications_only_for_its_owner() {
        let home = tempfile::tempdir().unwrap();
        let mut record: InstalledPlugin = serde_json::from_value(serde_json::json!({
            "namespace":"test", "name":"service", "version":"2", "digest":"sha256:test", "language":"rust",
            "owner_pack_coordinate":"test/web", "owner_pack_digest":"new-digest",
            "declaration":{"name":"service", "description":"test", "artifact":"plugins/test.afb", "language":"rust", "input_schema":{"type":"object"},
                "service":{"argv":["changed-command"], "startup_timeout_secs":2}}
        })).unwrap();
        let mut granted = gents_pack::plugin::Manifold::sealed();
        granted.child_process = true;
        record.granted = Some(granted);
        let current_key = service_cache_key(
            "test/web",
            record.declaration.service.as_ref().unwrap(),
            &record.ceiling().env,
        )
        .unwrap();
        let services = Services::default();
        let mut old_pid = 0;
        for (key, owner_pack, plugin_coordinate, digest) in [
            (
                "test/web/old-spec",
                "test/web",
                "test/service",
                "old-digest",
            ),
            (
                current_key.as_str(),
                "test/web",
                "test/service",
                "new-digest",
            ),
            (
                "test/other/old-spec",
                "test/other",
                "test/other_service",
                "old-digest",
            ),
        ] {
            let service = Service::start(
                vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf '{\"pid\":%s}\\n' $$; exec sleep 60".into(),
                ],
                home.path(),
                key,
                owner_pack,
                plugin_coordinate,
                digest,
                2,
            )
            .await
            .unwrap();
            if key == "test/web/old-spec" {
                old_pid = service.data["pid"].as_i64().unwrap() as i32;
            }
            services.0.lock().await.insert(key.into(), service);
        }
        let mut input = serde_json::json!({});
        services
            .prepare(home.path(), &record, &mut input)
            .await
            .unwrap();
        assert!(input["service"]["pid"].is_number());
        let mut entries = services.0.lock().await;
        assert_eq!(entries.len(), 2);
        assert!(!entries
            .get_mut("test/other/old-spec")
            .unwrap()
            .process
            .as_mut()
            .unwrap()
            .has_exited()
            .unwrap());
        assert_ne!(unsafe { libc::kill(old_pid, 0) }, 0);
    }

    #[nuclei::test]
    async fn readiness_and_drop_own_the_process_group() {
        use gents_session::exec::ownership::{ProcessIdentity, ProcessObservation};

        let dir = tempfile::tempdir().unwrap();
        let mut service = Service::start(
            vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '{\"pid\":%s}\\n' $$; exec sleep 60".into(),
            ],
            dir.path(),
            "test",
            "test/owner",
            "test/service",
            "digest",
            2,
        )
        .await
        .unwrap();
        let pid = service.data["pid"].as_i64().unwrap() as i32;
        assert!(!service.process.as_mut().unwrap().has_exited().unwrap());
        let identity = ProcessIdentity::of_live(pid).expect("live service process");
        drop(service);
        assert_eq!(
            identity
                .await_signalled_group_exit(Duration::from_secs(2))
                .await,
            ProcessObservation::Exited,
            "managed service survived owner drop"
        );
    }

    #[nuclei::test]
    async fn exited_service_keeps_identity_until_cleanup_and_then_stays_retired() {
        use gents_session::exec::ownership::{ProcessIdentity, ProcessObservation};

        let dir = tempfile::tempdir().unwrap();
        let mut service = Service::start(
            vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '{\"pid\":%s}\\n' $$; exec sleep 60".into(),
            ],
            dir.path(),
            "identity",
            "test/owner",
            "test/service",
            "digest",
            2,
        )
        .await
        .unwrap();
        let pid = service.data["pid"].as_i64().unwrap() as i32;
        let identity = ProcessIdentity::of_live(pid).expect("live service process");
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        assert_ne!(
            identity.await_leader_exit(Duration::from_secs(2)).await,
            ProcessObservation::Running
        );
        assert!(service.process.as_mut().unwrap().has_exited().unwrap());
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            },
            0
        );
        assert_eq!(unsafe { info.si_pid() }, pid);
        service.terminate().await;
        assert!(service.process.is_none());
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0);
        service.terminate().await;
        assert!(service.process.is_none());
    }

    #[nuclei::test]
    async fn invalid_readiness_kills_term_resistant_descendants() {
        let dir = tempfile::tempdir().unwrap();
        let result = Service::start(
            vec![
                "/bin/sh".into(),
                "-c".into(),
                r#"/bin/sh -c 'trap "" TERM; echo $$ > descendant; exec sleep 60' &
while [ ! -s descendant ]; do sleep 0.01; done
echo invalid-json
wait"#
                    .into(),
            ],
            dir.path(),
            "descendants",
            "test/owner",
            "test/service",
            "digest",
            2,
        )
        .await;
        assert!(result.is_err());
        let pid: i32 = std::fs::read_to_string(dir.path().join("descendant"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_stopped(pid).await;
    }

    async fn assert_stopped(pid: i32) {
        use gents_session::exec::ownership::{ProcessIdentity, ProcessObservation};

        if let Some(identity) = ProcessIdentity::of_live(pid) {
            assert_ne!(
                identity.await_leader_exit(Duration::from_secs(3)).await,
                ProcessObservation::Running,
                "TERM-resistant descendant survived cleanup"
            );
        }
    }

    #[nuclei::test]
    async fn cancelled_cached_retirement_kills_descendants_without_restarting() {
        use gents_session::exec::ownership::{ProcessIdentity, ProcessObservation};

        let home = tempfile::tempdir().unwrap();
        let mut record: InstalledPlugin = serde_json::from_value(serde_json::json!({
            "namespace":"test", "name":"service", "version":"1", "digest":"sha256:test", "language":"rust",
            "owner_pack_coordinate":"test/cancel", "owner_pack_digest":"digest",
            "declaration":{"name":"service", "description":"test", "artifact":"plugin.afb", "language":"rust", "input_schema":{"type":"object"},
                "service":{"argv":["must-not-restart"], "startup_timeout_secs":1, "optional":true}}
        })).unwrap();
        let mut granted = gents_pack::plugin::Manifold::sealed();
        granted.child_process = true;
        record.granted = Some(granted);
        let key = service_cache_key(
            "test/cancel",
            record.declaration.service.as_ref().unwrap(),
            &record.ceiling().env,
        )
        .unwrap();
        let mut service = Service::start(
            vec![
                "/bin/sh".into(),
                "-c".into(),
                r#"/bin/sh -c 'trap "" TERM; echo $$ > descendant; exec sleep 60' &
while [ ! -s descendant ]; do sleep 0.01; done
printf '{"pid":%s}\n' $$
wait"#
                    .into(),
            ],
            home.path(),
            "cancel",
            "test/cancel",
            "test/service",
            "digest",
            2,
        )
        .await
        .unwrap();
        let pid = service.data["pid"].as_i64().unwrap() as i32;
        let identity = ProcessIdentity::of_live(pid).expect("live service process");
        let descendant: i32 = std::fs::read_to_string(home.path().join("descendant"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        assert_ne!(
            identity.await_leader_exit(Duration::from_secs(2)).await,
            ProcessObservation::Running
        );
        assert!(service.process.as_mut().unwrap().has_exited().unwrap());
        let services = Services::default();
        services.0.lock().await.insert(key.clone(), service);
        assert!(nuclei::time::timeout(
            Duration::from_millis(20),
            services.prepare(home.path(), &record, &mut serde_json::json!({}))
        )
        .await
        .is_err());
        assert!(services.0.lock().await[&key].process.is_none());
        assert_stopped(descendant).await;
        let mut input = serde_json::json!({});
        services
            .prepare(home.path(), &record, &mut input)
            .await
            .unwrap();
        assert_eq!(input["service"]["status"], "unavailable");
        assert!(input["service"]["error"]
            .as_str()
            .unwrap()
            .contains("service exited"));
        assert!(!home
            .path()
            .join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME)
            .exists());
    }

    #[nuclei::test]
    async fn capacity_failure_is_optional_but_archive_mismatch_is_not() {
        let home = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir(source.path().join("plugins")).unwrap();
        let mut granted = gents_pack::plugin::Manifold::sealed();
        granted.child_process = true;
        std::fs::write(source.path().join("README.md"), "# Capacity fixture").unwrap();
        let services = Services::default();
        for index in 0..8 {
            let service = Service::start(
                vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "echo '{}'; exec sleep 60".into(),
                ],
                home.path(),
                "capacity",
                "other/pack",
                &format!("other/service_{index}"),
                "other",
                2,
            )
            .await
            .unwrap();
            services
                .0
                .lock()
                .await
                .insert(format!("other/{index}"), service);
        }
        std::fs::write(
            source.path().join("plugins/plugin.afb"),
            gents_pack::plugin::test_fixtures::build_plugin_afb(
                gents_pack::plugin::test_fixtures::ECHO_WAT,
            ),
        )
        .unwrap();
        for optional in [false, true] {
            let declaration = serde_json::json!({
                "name":"service", "description":"test", "artifact":"plugins/plugin.afb", "language":"rust",
                "input_schema":{"type":"object"}, "manifold":granted,
                "service":{"argv":["missing-runtime"],"startup_timeout_secs":1,"optional":optional}
            });
            let manifest = serde_json::json!({
                "manifest_version":1,"namespace":"test","name":"capacity","version":"1.0.0",
                "description":"test","authors":["test"],"tags":[],
                "assets":["README.md","plugins/plugin.afb"],"plugins":[declaration]
            });
            std::fs::write(
                source.path().join("manifest.json"),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();
            let (bytes, _) = gents_pack::pack::archive::pack_dir(source.path()).unwrap();
            let stored = gents_pack::pack::store::PackStore::new(home.path())
                .import(bytes.as_slice(), None)
                .unwrap();
            let mut record: InstalledPlugin = serde_json::from_value(serde_json::json!({
                "namespace":"test", "name":"service", "version":"1", "digest":"sha256:test", "language":"rust",
                "owner_pack_coordinate":"test/capacity", "owner_pack_digest":stored.header.digest,
                "declaration":declaration, "granted":granted
            })).unwrap();
            let mut input = serde_json::json!({});
            let result = services.prepare(home.path(), &record, &mut input).await;
            if optional {
                result.unwrap();
                assert_eq!(input["service"]["status"], "unavailable");
                assert_eq!(input["service"]["code_executed"], false);
                assert!(input["service"]["error"]
                    .as_str()
                    .unwrap()
                    .contains("limit reached"));
            } else {
                assert!(result.unwrap_err().to_string().contains("limit reached"));
            }
            record.declaration.service.as_mut().unwrap().argv = vec!["tampered".into()];
            assert!(services
                .prepare(home.path(), &record, &mut serde_json::json!({}))
                .await
                .unwrap_err()
                .to_string()
                .contains("does not match"));
        }
        assert!(!home
            .path()
            .join(gents_store::local::home::PLUGIN_SERVICES_DIR_NAME)
            .exists());
    }

    #[nuclei::test]
    async fn invalid_readiness_and_timeout_are_failures() {
        let dir = tempfile::tempdir().unwrap();
        for command in ["echo not-json; exec sleep 60", "exec sleep 60"] {
            assert!(Service::start(
                vec!["/bin/sh".into(), "-c".into(), command.into()],
                dir.path(),
                "test",
                "test/owner",
                "test/service",
                "digest",
                1
            )
            .await
            .is_err());
        }
    }

    #[nuclei::test]
    async fn reconfiguring_install_variables_within_one_archive_replaces_the_running_service() {
        let home = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir(source.path().join("plugins")).unwrap();
        std::fs::write(source.path().join("README.md"), "# Configurable service").unwrap();
        std::fs::write(
            source.path().join("plugins/plugin.afb"),
            gents_pack::plugin::test_fixtures::build_plugin_afb(
                gents_pack::plugin::test_fixtures::ECHO_WAT,
            ),
        )
        .unwrap();
        let declaration = serde_json::json!({
            "name": "browser_exec",
            "description": "test",
            "artifact": "plugins/plugin.afb",
            "language": "rust",
            "input_schema": {"type": "object"},
            "manifold": {
                "fs": "None",
                "net": {"OutboundHttp": ["http://127.0.0.1:${GENTS_BROWSER_WORKER_PORT:-18765}"]},
                "env": "None",
                "crypto": false,
                "child_process": true
            },
            "service": {
                "argv": [
                    "/bin/sh",
                    "-c",
                    "printf '{\"endpoint\":\"http://127.0.0.1:%s\",\"pid\":%s}\\n' \"$1\" $$$$; exec sleep 60",
                    "--",
                    "${GENTS_BROWSER_WORKER_PORT:-18765}"
                ],
                "startup_timeout_secs": 2
            }
        });
        let manifest = serde_json::json!({
            "manifest_version": 1,
            "namespace": "test",
            "name": "web",
            "version": "1.0.0",
            "description": "test",
            "authors": ["test"],
            "tags": [],
            "assets": ["README.md", "plugins/plugin.afb"],
            "plugins": [declaration]
        });
        std::fs::write(
            source.path().join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let (bytes, _) = gents_pack::pack::archive::pack_dir(source.path()).unwrap();
        let stored = gents_pack::pack::store::PackStore::new(home.path())
            .import(bytes.as_slice(), None)
            .unwrap();
        let make_record = |port: Option<&str>| {
            let mut record: InstalledPlugin = serde_json::from_value(serde_json::json!({
                "namespace": "test",
                "name": "browser_exec",
                "version": "1.0.0",
                "digest": "sha256:test",
                "language": "rust",
                "owner_pack_coordinate": "test/web",
                "owner_pack_digest": stored.header.digest,
                "declaration": declaration,
            }))
            .unwrap();
            if let Some(port) = port {
                record
                    .install_variables
                    .insert("GENTS_BROWSER_WORKER_PORT".into(), port.into());
            }
            record.granted = Some(
                gents_pack::plugin::authority::resolved_manifold(
                    &record.declaration,
                    &record.install_variables,
                )
                .unwrap(),
            );
            record
        };

        let services = Services::default();

        let default_record = make_record(None);
        let mut input = serde_json::json!({});
        services
            .prepare(home.path(), &default_record, &mut input)
            .await
            .unwrap();
        assert_eq!(input["service"]["endpoint"], "http://127.0.0.1:18765");
        let default_pid = input["service"]["pid"].as_i64().unwrap() as i32;

        let mut tampered = make_record(Some("19442"));
        tampered.declaration.service.as_mut().unwrap().argv = vec!["tampered".into()];
        assert!(services
            .prepare(home.path(), &tampered, &mut serde_json::json!({}))
            .await
            .unwrap_err()
            .to_string()
            .contains("does not match"));
        assert_eq!(unsafe { libc::kill(default_pid, 0) }, 0);

        for index in 0..7 {
            let filler = Service::start(
                vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "echo '{}'; exec sleep 60".into(),
                ],
                home.path(),
                "filler",
                "other/pack",
                &format!("other/service_{index}"),
                "other",
                2,
            )
            .await
            .unwrap();
            services
                .0
                .lock()
                .await
                .insert(format!("other/{index}"), filler);
        }
        assert_eq!(services.0.lock().await.len(), 8);

        let custom_record = make_record(Some("19442"));
        let mut input = serde_json::json!({});
        services
            .prepare(home.path(), &custom_record, &mut input)
            .await
            .unwrap();
        assert_eq!(input["service"]["endpoint"], "http://127.0.0.1:19442");
        let custom_pid = input["service"]["pid"].as_i64().unwrap() as i32;
        assert_ne!(custom_pid, default_pid);
        assert_ne!(unsafe { libc::kill(default_pid, 0) }, 0);
        assert_eq!(services.0.lock().await.len(), 8);
    }

    #[nuclei::test]
    async fn pack_upgrade_with_unchanged_service_specification_replaces_running_service() {
        let home = tempfile::tempdir().unwrap();
        let declaration = serde_json::json!({
            "name": "browser_exec",
            "description": "test",
            "artifact": "plugins/plugin.afb",
            "language": "rust",
            "input_schema": {"type": "object"},
            "manifold": {
                "fs": "None",
                "net": {"OutboundHttp": ["http://127.0.0.1:${GENTS_BROWSER_WORKER_PORT:-18765}"]},
                "env": "None",
                "crypto": false,
                "child_process": true
            },
            "service": {
                "argv": [
                    "/bin/sh",
                    "-c",
                    "printf '{\"endpoint\":\"http://127.0.0.1:%s\",\"pid\":%s}\\n' \"$1\" $$$$; exec sleep 60",
                    "--",
                    "${GENTS_BROWSER_WORKER_PORT:-18765}"
                ],
                "startup_timeout_secs": 2
            }
        });
        let import_version = |version: &str| {
            let source = tempfile::tempdir().unwrap();
            std::fs::create_dir(source.path().join("plugins")).unwrap();
            std::fs::write(source.path().join("README.md"), format!("# v{version}")).unwrap();
            std::fs::write(
                source.path().join("plugins/plugin.afb"),
                gents_pack::plugin::test_fixtures::build_plugin_afb(
                    gents_pack::plugin::test_fixtures::ECHO_WAT,
                ),
            )
            .unwrap();
            let manifest = serde_json::json!({
                "manifest_version": 1,
                "namespace": "test",
                "name": "web",
                "version": version,
                "description": "test",
                "authors": ["test"],
                "tags": [],
                "assets": ["README.md", "plugins/plugin.afb"],
                "plugins": [declaration]
            });
            std::fs::write(
                source.path().join("manifest.json"),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();
            let (bytes, _) = gents_pack::pack::archive::pack_dir(source.path()).unwrap();
            let stored = gents_pack::pack::store::PackStore::new(home.path())
                .import(bytes.as_slice(), None)
                .unwrap();
            let mut record: InstalledPlugin = serde_json::from_value(serde_json::json!({
                "namespace": "test",
                "name": "browser_exec",
                "version": version,
                "digest": "sha256:test",
                "language": "rust",
                "owner_pack_coordinate": "test/web",
                "owner_pack_digest": stored.header.digest,
                "declaration": declaration,
            }))
            .unwrap();
            record.granted = Some(
                gents_pack::plugin::authority::resolved_manifold(
                    &record.declaration,
                    &record.install_variables,
                )
                .unwrap(),
            );
            (stored.header.digest, record)
        };

        let (digest_v1, record_v1) = import_version("1.0.0");
        let (digest_v2, record_v2) = import_version("2.0.0");
        assert_ne!(digest_v1, digest_v2);

        let services = Services::default();
        let mut input = serde_json::json!({});
        services
            .prepare(home.path(), &record_v1, &mut input)
            .await
            .unwrap();
        let v1_pid = input["service"]["pid"].as_i64().unwrap() as i32;

        let mut input = serde_json::json!({});
        services
            .prepare(home.path(), &record_v2, &mut input)
            .await
            .unwrap();
        let v2_pid = input["service"]["pid"].as_i64().unwrap() as i32;
        assert_ne!(v2_pid, v1_pid);
        assert_ne!(unsafe { libc::kill(v1_pid, 0) }, 0);
        let entries = services.0.lock().await;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries.values().next().unwrap().pack_digest, digest_v2);
    }
}
