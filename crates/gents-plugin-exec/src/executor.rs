use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use gents_protocol::plugin::{
    PluginEnvironmentGrant, PluginExecutionAuthority, PluginExecutionLimits,
    PluginExecutionReceipt, PluginExecutionVerdict, PluginFilesystemGrant, PluginFilesystemScope,
    PluginHttpGrant,
};

use super::actor_calls;
use super::data::{self, DataCaller};
use super::job_calls::{self, JobRoundHost};
use super::model_calls;
use super::rounds::{self, HostCalls};
use gents_documents::plugin_allowed as allowed;
use gents_loop::tool::ToolCallEnvelope;
use gents_pack::plugin::http_calls;
use gents_pack::plugin::model_binding::{ModelResolver, ModelRouteError};
use gents_pack::plugin::store::{self, InstalledPlugin};
use gents_pack::plugin::{BoundDir, Manifold, PluginBudget, PluginOutcome, PluginRunner};
use gents_session::plugin_approval as approval;

const ADMITTED_BYTES_BUDGET: u64 = 512 * 1024 * 1024;

struct Admitted {
    granted: Option<Manifold>,
    declaration: gents_pack::pack::PackPlugin,
    install_variables: std::collections::BTreeMap<String, String>,
    runner: Arc<PluginRunner>,
    budget: PluginBudget,
    bytes: u64,
}

/// What one plugin call is granted beyond its input: the folder bound to
/// it, a dispatcher for the calling agent's tools, data and job calls, and
/// the actor it runs as.
#[derive(Default)]
struct CallGrants {
    bound: Option<BoundDir>,
    tools: Option<super::tool_calls::Session>,
    data: Option<DataCaller>,
    jobs: Option<Arc<dyn JobRoundHost>>,
    actor: Option<identity::Did>,
}

/// How a model tool call reaches a plugin: the tool's working root, the root
/// the calling agent's file-writing tools write (Lean `ownFolderGrant`'s
/// `ownFolder`), whether the plugin is granted `tool_calls`, and the envelope
/// of the call.
#[derive(Clone, Copy)]
pub struct ToolInvocation<'a> {
    pub tool_root: Option<&'a Path>,
    pub own_folder: Option<&'a Path>,
    pub tool_calls: bool,
    pub context: &'a ToolCallEnvelope,
}

pub struct BindContext<'a> {
    pub workdir: Option<&'a Path>,
    /// The root the calling agent's file-writing tools write (Lean
    /// `ownFolderGrant`'s `ownFolder`).
    pub own_folder: Option<&'a Path>,
    pub session_id: Option<&'a str>,
    pub interactive: bool,
}

impl BindContext<'_> {
    pub fn headless(workdir: Option<&Path>) -> BindContext<'_> {
        BindContext {
            workdir,
            own_folder: None,
            session_id: None,
            interactive: false,
        }
    }
}

fn not_allowed(
    resolved: &allowed::Resolved,
    access: gents_protocol::operations::pack::BindAccess,
    granted: Option<gents_protocol::operations::pack::BindAccess>,
    write_fields: &[&str],
    context: &BindContext<'_>,
) -> String {
    let flag = match access {
        gents_protocol::operations::pack::BindAccess::Read => "",
        gents_protocol::operations::pack::BindAccess::ReadWrite => " --access read_write",
    };
    let asked = if context.interactive {
        "the operator declined it; "
    } else {
        ""
    };
    let allow = format!(
        "allow it with `gents config pack plugin dirs add {}{flag}`",
        resolved.folder().display()
    );
    let fields = write_fields
        .iter()
        .map(|field| format!("{field:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    match granted {
        Some(gents_protocol::operations::pack::BindAccess::Read) if !write_fields.is_empty() => format!(
            "{} is allowed read-only and this call writes because it sets {fields} ({asked}{allow}, or call again without {fields} to only read)",
            resolved.target.display(),
        ),
        Some(gents_protocol::operations::pack::BindAccess::Read) => format!(
            "{} is allowed read-only and this plugin writes on every call ({asked}{allow})",
            resolved.target.display(),
        ),
        _ => format!(
            "{} is outside the folders this call may {} ({asked}{allow})",
            resolved.target.display(),
            access.as_str().replace('_', " and "),
        ),
    }
}

#[derive(Debug, Clone)]
pub struct PluginCall {
    pub coordinate: String,
    pub digest: String,
    pub outcome: PluginOutcome,
    pub binding_note: Option<String>,
    pub receipt: PluginExecutionReceipt,
}

/// Why a plugin call failed.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// The call failed before it ran.
    #[error(fmt = gents_protocol::error_chain::held)]
    Refused(#[from] anyhow::Error),
    /// The call ran and failed; `receipt` records the attempt.
    #[error("executing plugin {}", .receipt.coordinate)]
    Attempt {
        source: anyhow::Error,
        receipt: Box<PluginExecutionReceipt>,
    },
}

impl RunError {
    /// Whether the call failed because the plugin store was busy publishing.
    pub fn publication_busy(&self) -> bool {
        let (Self::Refused(error) | Self::Attempt { source: error, .. }) = self;
        store::PublishedPluginReadError::error_chain_is_busy(error.as_ref())
    }

    /// A refusal is unwrapped rather than boxed, so a caller that asks the
    /// erased error for the type raised before the call ran still finds it.
    pub fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::Refused(error) => error,
            attempt @ Self::Attempt { .. } => attempt.into(),
        }
    }
}

/// Why a plugin coordinate did not resolve to its published record. A busy
/// store is a transient publication state, never an absent plugin.
#[derive(Debug, thiserror::Error)]
pub enum PluginResolutionError {
    #[error("invalid plugin coordinate {coordinate}")]
    Coordinate {
        coordinate: String,
        #[source]
        source: gents_protocol::error_chain::PassedThrough,
    },
    #[error("plugin {coordinate} is not installed: this runtime has no plugin directory")]
    NoHome { coordinate: String },
    #[error("resolving plugin {coordinate}")]
    Busy {
        coordinate: String,
        #[source]
        source: store::PublishedPluginReadError,
    },
    #[error("plugin {coordinate} is not installed")]
    NotInstalled {
        coordinate: String,
        #[source]
        source: store::PublishedPluginReadError,
    },
    #[error(
        "plugin {coordinate} is installed as {installed}, not the pinned {pinned}; reinstall it or update the pin"
    )]
    PinMismatch {
        coordinate: String,
        installed: String,
        pinned: String,
    },
}

impl PluginResolutionError {
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Busy { .. })
    }

    /// The home has no published store: never bootstrapped, removed, or
    /// replaced since it was read.
    pub fn store_absent(&self) -> Option<store::StoreAbsent> {
        match self {
            Self::NotInstalled {
                source: store::PublishedPluginReadError::Absent(absent),
                ..
            } => Some(*absent),
            _ => None,
        }
    }

    /// Presentation-safe refusal message for a permanent plugin resolution
    /// error whose fix belongs to the user/operator (currently pin mismatch),
    /// prefixed with [`gents_protocol::node_readiness::TOOL_SURFACE_UNAVAILABLE_PREFIX`]
    /// so clients still recognize `ToolSurfaceUnavailable`.
    pub fn public_refusal_message_in(error: &(dyn std::error::Error + 'static)) -> Option<String> {
        gents_protocol::error_chain::find_source::<Self>(error).and_then(|resolution| {
            match resolution {
                Self::PinMismatch { .. } => Some(format!(
                    "{}: {resolution}",
                    gents_protocol::node_readiness::TOOL_SURFACE_UNAVAILABLE_PREFIX
                )),
                _ => None,
            }
        })
    }
}

fn json_digest(value: &serde_json::Value) -> String {
    let canonical = gents_session::workspace::canonical_json_string(value)
        .expect("JSON value has a canonical encoding");
    gents_protocol::digest::sha256_digest(canonical.as_bytes())
}

pub fn initial_receipt(
    record: &InstalledPlugin,
    input: &serde_json::Value,
) -> PluginExecutionReceipt {
    PluginExecutionReceipt {
        coordinate: format!("{}/{}", record.namespace, record.name),
        artifact_digest: record.digest.clone(),
        input_digest: json_digest(input),
        output_digest: None,
        authority: None,
        limits: None,
        verdict: PluginExecutionVerdict::AdmissionRefused,
    }
}

fn authority(
    manifold: &Manifold,
    bound_field: Option<&str>,
    model: bool,
    http: Option<&http_calls::Session>,
    tools: bool,
) -> PluginExecutionAuthority {
    use afterburner_core::manifold::{EnvAccess, FsAccess, NetAccess};
    let scope = |roots: &[PathBuf]| match bound_field {
        Some(field) => PluginFilesystemScope::BoundInput {
            field: field.to_owned(),
        },
        None => PluginFilesystemScope::Installed {
            roots: roots.len() as u64,
        },
    };
    PluginExecutionAuthority {
        filesystem: match &manifold.fs {
            FsAccess::None => PluginFilesystemGrant::None,
            FsAccess::ReadOnly(roots) => PluginFilesystemGrant::ReadOnly(scope(roots)),
            FsAccess::ReadWrite(roots) => PluginFilesystemGrant::ReadWrite(scope(roots)),
        },
        environment: match &manifold.env {
            EnvAccess::None => PluginEnvironmentGrant::None,
            EnvAccess::AllowList(keys) => PluginEnvironmentGrant::AllowList(keys.clone()),
            EnvAccess::Full => PluginEnvironmentGrant::Full,
        },
        host_http: match &manifold.net {
            _ if http.is_none() => None,
            NetAccess::None => None,
            NetAccess::OutboundHttp(hosts) | NetAccess::OutboundFull(hosts) => {
                Some(PluginHttpGrant {
                    hosts: hosts.clone(),
                    timeout_ms: http.map(http_calls::Session::request_timeout_ms),
                })
            }
        },
        host_model: model,
        host_tools: tools,
    }
}

fn receipt_verdict(verdict: gents_pack::plugin::PluginVerdict) -> PluginExecutionVerdict {
    use gents_pack::plugin::PluginVerdict as V;
    match verdict {
        V::Success => PluginExecutionVerdict::Success,
        V::Refused => PluginExecutionVerdict::Refused,
        V::OutOfFuel => PluginExecutionVerdict::OutOfFuel,
        V::OutOfMemory => PluginExecutionVerdict::OutOfMemory,
        V::Timeout => PluginExecutionVerdict::Timeout,
        V::BadOutput => PluginExecutionVerdict::BadOutput,
        V::Failed => PluginExecutionVerdict::Failed,
    }
}

#[derive(Default)]
struct AdmittedCache {
    entries: rapidhash::RapidHashMap<String, Arc<Admitted>>,
    bytes: u64,
}

pub struct PluginExecutor {
    home: Option<PathBuf>,
    store: Option<store::StoreReadPin>,
    models: Option<Arc<dyn ModelResolver>>,
    model_usage: Arc<gents_inference::usage_observation::UsageCache>,
    edge: Option<edge::Edge>,
    actor_calls: Option<Arc<gents_pack::actor::PackActorCallRouter>>,
    admitted: std::sync::Mutex<AdmittedCache>,
    services: super::service::Services,
    release: gents_pack::plugin::allowed::ReleaseDigests,
    clock: Arc<dyn Fn() -> std::time::Instant + Send + Sync>,
}

impl std::fmt::Debug for PluginExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginExecutor")
            .field("home", &self.home)
            .finish()
    }
}

impl Default for PluginExecutor {
    fn default() -> Self {
        Self::new(None)
    }
}

impl PluginExecutor {
    pub fn call_sealed_artifact(
        artifact: &[u8],
        input: &serde_json::Value,
        budget: PluginBudget,
    ) -> Result<PluginOutcome> {
        Self::sealed_artifact_runner(artifact)?.call(input, &budget)
    }

    pub fn validate_sealed_artifact(artifact: &[u8]) -> Result<()> {
        Self::sealed_artifact_runner(artifact).map(|_| ())
    }

    fn sealed_artifact_runner(artifact: &[u8]) -> Result<PluginRunner> {
        static DECLARATION: std::sync::LazyLock<gents_pack::pack::PackPlugin> =
            std::sync::LazyLock::new(|| {
                serde_json::from_value(serde_json::json!({
                    "name": "callback-planner", "description": "Callback ActionPlan",
                    "language": "rust", "artifact": "plugins/callback.afb",
                    "input_schema": {"type":"object"}
                }))
                .expect("the sealed callback declaration is a valid PackPlugin")
            });
        PluginRunner::compile_within(artifact, &DECLARATION, &Manifold::sealed())
    }

    pub fn new(home: Option<PathBuf>) -> Self {
        if let Some(home) = &home {
            allowed::protect(home);
        }
        Self {
            store: home.as_deref().map(store::StoreReadPin::capture),
            home,
            models: None,
            model_usage: Arc::default(),
            edge: gents_protocol::graphql::process_edge().ok(),
            actor_calls: None,
            admitted: std::sync::Mutex::new(AdmittedCache::default()),
            services: super::service::Services::default(),
            release: gents_pack::plugin::allowed::ReleaseDigests::embedded(),
            clock: Arc::new(std::time::Instant::now),
        }
    }

    pub fn with_edge(mut self, edge: edge::Edge) -> Self {
        self.edge = Some(edge);
        self
    }

    pub fn begin_service_shutdown(&self) {
        self.services.begin_shutdown();
    }

    pub async fn shutdown_services(&self) -> usize {
        self.services.shutdown().await
    }

    pub async fn recycle_services(&self, plugin_coordinate: Option<&str>) -> usize {
        self.services.recycle(plugin_coordinate).await
    }

    pub async fn reconcile_services(
        &self,
        installed: &[InstalledPlugin],
        observed_before_seq: u64,
    ) -> usize {
        self.services
            .reconcile_installed(installed, observed_before_seq)
            .await
    }

    pub fn has_tracked_services(&self) -> bool {
        self.services.has_tracked()
    }

    pub fn service_seq(&self) -> u64 {
        self.services.current_seq()
    }

    pub async fn sweep_stale_service_dirs(&self) -> usize {
        match self.home.as_deref() {
            Some(home) => self.services.sweep_stale_run_dirs(home).await,
            None => 0,
        }
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn with_clock_for_test(
        mut self,
        clock: Arc<dyn Fn() -> std::time::Instant + Send + Sync>,
    ) -> Self {
        self.clock = clock;
        self
    }

    /// Replaces the core pack digests of this build, which decide whose
    /// plugins write their agent's own folder.
    pub fn with_release(mut self, release: gents_pack::plugin::allowed::ReleaseDigests) -> Self {
        self.release = release;
        self
    }

    /// Lean `pluginScope`: what a call of `record` may bind.
    pub(crate) fn bind_scope(
        &self,
        approval: Option<&approval::workspace::Context>,
        home: &Path,
        record: &InstalledPlugin,
        context: &BindContext<'_>,
        user_home: Option<&Path>,
    ) -> Result<allowed::Scope> {
        let release = self.release.is_release(record);
        Ok(
            approval::workspace::allowed_scope(approval, home, context.workdir, user_home)?
                .with_own_folder(home, user_home, release, context.own_folder),
        )
    }

    pub fn home(&self) -> Option<&std::path::Path> {
        self.home.as_deref()
    }

    /// The store identity this executor pinned when it was created.
    pub fn store_pin(&self) -> Option<&store::StoreReadPin> {
        self.store.as_ref()
    }

    pub fn with_model_usage(
        mut self,
        usage: Arc<gents_inference::usage_observation::UsageCache>,
    ) -> Self {
        self.model_usage = usage;
        self
    }

    pub fn with_models(mut self, models: Arc<dyn ModelResolver>) -> Self {
        self.models = Some(models);
        self
    }

    pub fn with_actor_calls(mut self, router: Arc<gents_pack::actor::PackActorCallRouter>) -> Self {
        self.actor_calls = Some(router);
        self
    }

    async fn model_session(
        &self,
        record: &InstalledPlugin,
        actor: Option<&identity::Did>,
    ) -> Result<(Option<model_calls::Session>, Option<String>)> {
        let (Some(slot), Some(binding)) = (&record.declaration.model_slot, &record.model_binding)
        else {
            return Ok((None, None));
        };
        let coordinate = format!("{}/{}", record.namespace, record.name);
        let resolver = self.models.as_ref().with_context(|| {
            format!("plugin {coordinate} has its model slot {slot:?} bound, but this runtime cannot reach inference")
        })?;
        let resolved = resolver.resolve(binding, actor).await;
        match resolved {
            Ok(endpoint) => Ok((
                Some(model_calls::Session::with_usage(
                    endpoint,
                    self.model_usage.clone(),
                )?),
                None,
            )),
            Err(error) if ModelRouteError::is_runtime_only(error.as_ref()) => {
                anyhow::bail!(
                    "plugin {coordinate} is bound to profile {:?}, whose native model is runtime-only. `gents config pack plugin run` cannot use it over GraphQL; invoke the plugin as an agent tool on the serving runtime instead",
                    binding.profile_id
                );
            }
            Err(_) => {
                // Not logged: the error may name an endpoint or a key variable.
                tracing::warn!(
                    plugin = %coordinate,
                    profile_id = %binding.profile_id,
                    "a plugin's model binding is unusable; it runs without a model"
                );
                Ok((
                    None,
                    Some(format!(
                        "plugin {coordinate} ran without a model: its slot {slot:?} is bound to profile {:?}, which cannot be used; bind it to another profile with `gents config pack plugin bind`, or unbind it with `gents config pack plugin unbind`",
                        binding.profile_id
                    )),
                ))
            }
        }
    }

    pub async fn bind_input(
        &self,
        record: &InstalledPlugin,
        input: &serde_json::Value,
        context: &BindContext<'_>,
        call: &ToolCallEnvelope,
    ) -> Result<Option<BoundDir>, String> {
        let Some(binding) = &record.declaration.bind_dir else {
            return Ok(None);
        };
        let plugin = format!("{}/{}", record.namespace, record.name);
        let field = &binding.input_field;
        let requested = match input.get(field) {
            None | Some(serde_json::Value::Null) => return Ok(None),
            Some(serde_json::Value::String(path)) if path.trim().is_empty() => return Ok(None),
            Some(serde_json::Value::String(path)) => path,
            Some(_) => return Err(format!("plugin {plugin} needs {field:?} as a path string")),
        };
        let refuse = |reason: String| format!("plugin {plugin} cannot read {field:?}: {reason}");
        let home = self
            .home
            .as_deref()
            .ok_or_else(|| refuse("this runtime has no home".to_owned()))?;
        let user_home = allowed::user_home();
        let requested_owned = requested.to_owned();
        let workdir_owned = context.workdir.map(Path::to_path_buf);
        let user_home_owned = user_home.clone();
        let home_owned = home.to_path_buf();
        let resolved =
            nuclei::task::spawn_blocking(move || -> Result<allowed::Resolved, String> {
                let resolved = allowed::resolve(
                    &requested_owned,
                    workdir_owned.as_deref(),
                    user_home_owned.as_deref(),
                    &home_owned,
                )?;
                if resolved.is_dir {
                    allowed::ensure_mount_safe(&resolved.target)
                        .map_err(|error| format!("{error:#}"))?;
                } else if allowed::is_protected(&resolved.target)
                    .map_err(|error| format!("{error:#}"))?
                {
                    return Err("Runtime permission files cannot be shared with a plugin.".into());
                }
                Ok(resolved)
            })
            .join()
            .await
            .map_err(|error| refuse(format!("path resolution task failed: {error}")))?
            .map_err(refuse)?;
        let host_context = gents_tools::runtime_context::host(call);
        let unrestricted_run = host_context.unrestricted_run;
        let approval_context = host_context.approval;
        let approval_context = approval_context.as_ref();
        let scope = self
            .bind_scope(
                approval_context,
                home,
                record,
                context,
                user_home.as_deref(),
            )
            .map_err(|error| refuse(format!("{error:#}")))?;
        let access = binding.call_access(input);
        let granted = scope.granted(&resolved.target);
        let covered = granted.is_some_and(|granted| granted >= access);
        let route = approval::workspace::binding_route(
            approval_context,
            home,
            || {
                Ok(approval::workspace::BindingAction::Plugin {
                    plugin: plugin.clone(),
                    artifact_digest: record.digest.clone(),
                    input_digest: json_digest(input),
                    path: resolved.target.clone(),
                    is_dir: resolved.is_dir,
                    access,
                })
            },
            covered || approval::workspace::within_workspace(approval_context, &resolved.target),
            || Ok(input.clone()),
        )
        .map_err(|error| refuse(format!("{error:#}")))?;
        let mut consent = None;
        if !unrestricted_run && (route.is_some() || !covered) {
            let allowed = match route {
                Some(decision) => {
                    let binding = decision.binding.clone();
                    let consent_context = decision.context().clone();
                    let allowed = gents_tools::plugin::approval::workspace::consent_binding(
                        call,
                        home,
                        decision,
                        context.interactive,
                        context.session_id.map(str::to_owned),
                    )
                    .await
                    .map_err(|error| refuse(format!("{error:#}")))?;
                    consent = Some(approval::workspace::action_consent(
                        &consent_context,
                        home,
                        binding,
                    ));
                    allowed
                }
                None => match approval::consent(context.interactive) {
                    approval::Consent::Deny => false,
                    approval::Consent::Ask => {
                        let session_id = context.session_id.map(str::to_owned);
                        let request =
                            approval::Request::new(&plugin, &resolved, access, session_id)
                                .for_tool_call(gents_tools::runtime_context::tool_call_doc_id(
                                    call,
                                ));
                        approval::ask(approval_context, home, &request, approval::WAIT)
                            .await
                            .map_err(|error| refuse(format!("{error:#}")))?
                    }
                },
            };
            if !allowed {
                return Err(refuse(not_allowed(
                    &resolved,
                    access,
                    granted,
                    &binding.write_fields_set(input),
                    context,
                )));
            }
        }
        let folder_allowed = self
            .bind_scope(
                approval_context,
                home,
                record,
                context,
                user_home.as_deref(),
            )
            .map_err(|error| refuse(format!("{error:#}")))?
            .granted(resolved.folder())
            .is_some();
        nuclei::task::spawn_blocking(move || {
            gents_pack::plugin::allowed::bind(&resolved, access, folder_allowed)
        })
        .join()
        .await
        .map_err(|error| refuse(format!("path binding task failed: {error}")))?
        .map(|bound| {
            bound.with_consent(consent.map(|consent| {
                Arc::new(gents_tools::plugin::approval::workspace::ActionConsent(
                    consent,
                )) as Arc<dyn gents_pack::plugin::InvocationConsent>
            }))
        })
        .map(Some)
        .map_err(refuse)
    }

    pub async fn call_data_bound(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        invocation: ToolInvocation<'_>,
    ) -> Result<PluginCall> {
        self.call_data_bound_for(record, input, invocation, None)
            .await
    }

    /// [`Self::call_data_bound`] offering `data_calls.query` as `data` when
    /// the plugin declares data.
    pub async fn call_data_bound_for(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        invocation: ToolInvocation<'_>,
        data: Option<DataCaller>,
    ) -> Result<PluginCall> {
        self.call_data_bound_jobs(record, input, invocation, data, None)
            .await
    }

    /// [`Self::call_data_bound_for`] also offering `job_calls` as `jobs` when
    /// the plugin declares `job`: the first call of a job tool.
    pub async fn call_data_bound_jobs(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        invocation: ToolInvocation<'_>,
        data: Option<DataCaller>,
        jobs: Option<Arc<dyn JobRoundHost>>,
    ) -> Result<PluginCall> {
        self.call_data_bound_jobs_as(record, input, invocation, data, jobs, None)
            .await
            .map_err(RunError::into_anyhow)
    }

    async fn call_data_bound_jobs_as(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        invocation: ToolInvocation<'_>,
        data: Option<DataCaller>,
        jobs: Option<Arc<dyn JobRoundHost>>,
        actor: Option<identity::Did>,
    ) -> Result<PluginCall, RunError> {
        let ToolInvocation {
            tool_root,
            own_folder,
            tool_calls,
            context: call,
        } = invocation;
        let session = gents_tools::runtime_context::tool_runtime_context(call);
        let workdir = session
            .as_ref()
            .and_then(|context| context.workspace_cwd.clone())
            .or_else(|| tool_root.map(Path::to_path_buf));
        // A session workspace overlay moves where the agent's file tools
        // write; a configured root it replaced is not the agent's own folder.
        let overlay = session
            .as_ref()
            .and_then(|context| context.workspace_root.as_deref())
            .map(|root| root.canonicalize().ok());
        let own_folder = own_folder.filter(|own| match &overlay {
            None => true,
            Some(root) => root
                .as_ref()
                .is_some_and(|root| own.canonicalize().is_ok_and(|own| own == *root)),
        });
        let session_id = session.and_then(|context| context.session_id);
        let record = &self
            .resolve(
                &format!("{}/{}", record.namespace, record.name),
                Some(&record.digest),
            )
            .map_err(anyhow::Error::from)?;
        let context = BindContext {
            workdir: workdir.as_deref(),
            own_folder,
            session_id: session_id.as_deref(),
            interactive: gents_tools::runtime_context::host(call).interactive,
        };
        let bound = self
            .bind_input(record, &input, &context, call)
            .await
            .map_err(anyhow::Error::msg)?;
        self.run(
            record,
            input,
            CallGrants {
                bound,
                tools: super::tool_calls::Session::for_call(tool_calls, call),
                data,
                jobs,
                actor,
            },
            call,
        )
        .await
    }

    pub async fn call_data_bound_with_receipt(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        invocation: ToolInvocation<'_>,
    ) -> (Result<PluginCall>, PluginExecutionReceipt) {
        self.call_data_bound_with_receipt_for(record, input, invocation, None)
            .await
    }

    /// [`Self::call_data_bound_with_receipt`] offering `data_calls.query` as
    /// `data` when the plugin declares data.
    pub async fn call_data_bound_with_receipt_for(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        invocation: ToolInvocation<'_>,
        data: Option<DataCaller>,
    ) -> (Result<PluginCall>, PluginExecutionReceipt) {
        self.call_data_bound_with_receipt_as(record, input, invocation, data, None)
            .await
    }

    pub(crate) async fn call_data_bound_with_receipt_as(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        invocation: ToolInvocation<'_>,
        data: Option<DataCaller>,
        actor: Option<identity::Did>,
    ) -> (Result<PluginCall>, PluginExecutionReceipt) {
        let refused = initial_receipt(record, &input);
        let result = self
            .call_data_bound_jobs_as(record, input, invocation, data, None, actor)
            .await;
        let receipt = receipt_of(&result, refused);
        (result.map_err(RunError::into_anyhow), receipt)
    }

    /// [`Self::call_data_bound_jobs`] with the receipt of the attempt.
    pub async fn call_data_bound_jobs_with_receipt(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        invocation: ToolInvocation<'_>,
        data: Option<DataCaller>,
        jobs: Option<Arc<dyn JobRoundHost>>,
    ) -> (Result<PluginCall>, PluginExecutionReceipt) {
        let refused = initial_receipt(record, &input);
        let result = self
            .call_data_bound_jobs_as(record, input, invocation, data, jobs, None)
            .await;
        let receipt = receipt_of(&result, refused);
        (result.map_err(RunError::into_anyhow), receipt)
    }

    /// One job step of `record`, with the receipt of the attempt. A step
    /// never gets a tool dispatcher (Lean `job_step_has_no_dispatcher`), and
    /// is offered `data_calls` and `job_calls` when the plugin declares them.
    pub async fn call_job_step_with_receipt(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        data: Option<DataCaller>,
        jobs: Arc<dyn JobRoundHost>,
        context: &ToolCallEnvelope,
    ) -> (Result<PluginCall, RunError>, PluginExecutionReceipt) {
        let refused = initial_receipt(record, &input);
        let result = self
            .run(
                record,
                input,
                CallGrants {
                    data,
                    jobs: Some(jobs),
                    ..CallGrants::default()
                },
                context,
            )
            .await;
        let receipt = receipt_of(&result, refused);
        (result, receipt)
    }

    /// Every plugin record in this runtime's plugin home.
    pub fn installed(&self) -> Result<Vec<InstalledPlugin>> {
        store::list_records(
            self.home
                .as_deref()
                .context("this runtime has no plugin home")?,
        )
    }

    /// The record of `coordinate` as the plugin home holds it, staged or not.
    pub fn installed_record(&self, coordinate: &str) -> Result<InstalledPlugin> {
        let (namespace, name) = gents_documents::plugin_coordinate::parse_coordinate(coordinate)?;
        store::read_record(
            self.home
                .as_deref()
                .context("this runtime has no plugin home")?,
            namespace,
            name,
        )
    }

    /// A published record read through the store identity this executor
    /// pinned when it was built: a home removed or replaced since reads as
    /// absent, never as the new home at the same path.
    pub fn read_published(
        &self,
        namespace: &str,
        name: &str,
    ) -> std::result::Result<(InstalledPlugin, store::StoreGuard), store::PublishedPluginReadError>
    {
        match &self.store {
            Some(pin) => store::read_pinned_record(pin, namespace, name),
            None => Err(store::StoreAbsent::Missing.into()),
        }
    }

    pub fn resolve(
        &self,
        coordinate: &str,
        pinned: Option<&str>,
    ) -> std::result::Result<InstalledPlugin, PluginResolutionError> {
        let coordinate = coordinate.to_owned();
        let (namespace, name) =
            match gents_documents::plugin_coordinate::parse_coordinate(&coordinate) {
                Ok(parts) => parts,
                Err(source) => {
                    return Err(PluginResolutionError::Coordinate {
                        coordinate,
                        source: gents_protocol::error_chain::PassedThrough::new(source),
                    })
                }
            };
        if self.home.is_none() {
            return Err(PluginResolutionError::NoHome { coordinate });
        }
        let record = match self.read_published(namespace, name) {
            Ok((record, _store)) => record,
            Err(source) if source.is_busy() => {
                return Err(PluginResolutionError::Busy { coordinate, source })
            }
            Err(source) => return Err(PluginResolutionError::NotInstalled { coordinate, source }),
        };
        match pinned {
            Some(pinned) if record.digest != pinned => Err(PluginResolutionError::PinMismatch {
                coordinate,
                installed: record.digest,
                pinned: pinned.to_owned(),
            }),
            _ => Ok(record),
        }
    }

    // Dropping this future does not stop an admitted call; its plugin wall-clock budget remains authoritative.
    pub async fn call(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        context: &ToolCallEnvelope,
    ) -> Result<PluginCall> {
        self.run(record, input, CallGrants::default(), context)
            .await
            .map_err(RunError::into_anyhow)
    }

    /// [`Self::call`] offering `data_calls.query` as `caller` when the plugin
    /// declares data.
    pub async fn call_with_data(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        caller: DataCaller,
        context: &ToolCallEnvelope,
    ) -> Result<PluginCall> {
        self.run(
            record,
            input,
            CallGrants {
                data: Some(caller),
                ..CallGrants::default()
            },
            context,
        )
        .await
        .map_err(RunError::into_anyhow)
    }

    /// [`Self::call`] offering `job_calls` as `caller` when the plugin
    /// declares `job` and the invocation is offered the service.
    pub async fn call_with_jobs(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        caller: Arc<dyn JobRoundHost>,
        context: &ToolCallEnvelope,
    ) -> Result<PluginCall> {
        self.run(
            record,
            input,
            CallGrants {
                jobs: Some(caller),
                ..CallGrants::default()
            },
            context,
        )
        .await
        .map_err(RunError::into_anyhow)
    }

    pub async fn call_bound(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        bound: BoundDir,
        context: &ToolCallEnvelope,
    ) -> Result<PluginCall> {
        self.run(
            record,
            input,
            CallGrants {
                bound: Some(bound),
                ..CallGrants::default()
            },
            context,
        )
        .await
        .map_err(RunError::into_anyhow)
    }

    /// [`Self::call`] granting `bound` and offering `data_calls.query` as
    /// `data`, each when given (a callback invocation).
    pub async fn call_bound_data(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        bound: Option<BoundDir>,
        data: Option<DataCaller>,
        context: &ToolCallEnvelope,
    ) -> Result<PluginCall> {
        self.run(
            record,
            input,
            CallGrants {
                bound,
                data,
                ..CallGrants::default()
            },
            context,
        )
        .await
        .map_err(RunError::into_anyhow)
    }

    pub async fn call_bound_data_as(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        bound: Option<BoundDir>,
        data: Option<DataCaller>,
        actor: Option<identity::Did>,
        context: &ToolCallEnvelope,
    ) -> Result<PluginCall> {
        self.run(
            record,
            input,
            CallGrants {
                bound,
                data,
                actor,
                ..CallGrants::default()
            },
            context,
        )
        .await
        .map_err(RunError::into_anyhow)
    }

    async fn run(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        grants: CallGrants,
        context: &ToolCallEnvelope,
    ) -> Result<PluginCall, RunError> {
        let CallGrants {
            bound,
            tools,
            data,
            jobs,
            actor,
        } = grants;
        let mut receipt = initial_receipt(record, &input);
        let result: Result<PluginCall> = async {
            let coordinate = receipt.coordinate.clone();
            let current = self.resolve(&coordinate, Some(&record.digest))?;
            anyhow::ensure!(
                bound.is_none() || current == *record,
                "plugin {coordinate} was reinstalled while this call was being authorized; call again"
            );
            let record = &current;
            if let Some(bound) = &bound {
                bound.validate_invocation(&coordinate, &record.digest, &json_digest(&input))?;
            }
            let admitted = self.admit_async(record).await?;
            let budget = if record.declaration.imports_host_call() {
                super::host_calls::budget_for_invocation(context, admitted.budget)
            } else { admitted.budget };
            let mut input = input.clone();
            let _service_lease = if record.declaration.service.is_some() {
                if let Some(object) = input.as_object_mut() { object.remove("service"); }
                if bound.is_none() {
                    self.services.prepare_checked(
                        self.home.as_deref().context("service requires a runtime home")?,
                        record,
                        self.store_pin(),
                        Some(context),
                        &mut input,
                    ).await?
                } else {
                    None
                }
            } else {
                None
            };
            let data_actor = data.as_ref().map(DataCaller::model_actor).transpose()?;
            if let (Some(actor), Some(data_actor)) = (actor.as_ref(), data_actor.as_ref()) {
                anyhow::ensure!(actor == data_actor, "plugin caller differs from data actor");
            }
            let caller_did = actor.as_ref().or(data_actor.as_ref());
            let (model, binding_note) = self.model_session(record, caller_did).await?;
            let mut tools = tools;
            if let Some(tools_session) = tools.as_mut() {
                tools_session.set_preserve_writes(record.data_grant().is_some());
                if let Some(lease) = _service_lease.as_ref() {
                    tools_session.attach_service_lease(lease);
                }
            }
            let mut calls = HostCalls {
                model,
                http: http_calls::Session::for_grant(&coordinate, &admitted.runner.manifold)?,
                tools,
                data: data::Session::for_call(record.declaration.data.as_ref(), data),
                jobs: job_calls::Session::for_call(record.declaration.job.0, &coordinate, jobs),
                actors: actor_calls::Session::for_call(
                    self.actor_calls.clone(),
                    &record.namespace,
                    record.owner_pack_coordinate.as_deref(),
                    &record.declaration.actor_calls,
                    caller_did.map(identity::Did::as_str),
                ),
            };
            let input = if record.declaration.imports_host_call() {
                super::host_calls::prepare_input(input, &mut calls.tools)?
            } else { input };
            let first_input = if calls.is_empty() {
                input.clone()
            } else {
                calls.prepare_input(input.clone())?
            };
            let (effective_input, manifold) = match bound.as_ref() {
                Some(bound) => admitted.runner.prepare_bound(&first_input, bound)?,
                None => (first_input.clone(), admitted.runner.manifold.clone()),
            };
            receipt.input_digest = json_digest(&effective_input);
            receipt.limits = Some(PluginExecutionLimits {
                fuel: budget.fuel,
                memory_bytes: budget.memory_bytes,
                wall_ms: budget.wall_clock.as_millis().try_into().unwrap_or(u64::MAX),
                max_output_bytes: budget.max_output_bytes as u64,
            });
            let bound_field = bound
                .as_ref()
                .and(record.declaration.bind_dir.as_ref())
                .map(|binding| binding.input_field.as_str());
            receipt.authority = Some(authority(
                &manifold,
                bound_field,
                calls.model.is_some(),
                calls.http.as_ref(),
                calls.tools.is_some(),
            ));
            if let Some(home) = self.home.as_deref() {
                if let Some(bound) = &bound {
                    let bound_path = bound.path().to_path_buf();
                    let home_owned = home.to_path_buf();
                    nuclei::task::spawn_blocking(move || {
                        allowed::reject_gents_home(
                            &bound_path,
                            &home_owned,
                            &bound_path.display().to_string(),
                        )
                        .map_err(anyhow::Error::msg)
                    })
                    .join()
                    .await
                    .map_err(|error| anyhow::anyhow!("plugin filesystem check task failed: {error}"))??;
                } else if !matches!(
                    admitted.runner.manifold.fs,
                    afterburner_core::manifold::FsAccess::None
                ) {
                    let manifold_check = admitted.runner.manifold.clone();
                    let home_owned = home.to_path_buf();
                    nuclei::task::spawn_blocking(move || {
                        gents_pack::plugin::check_fs_roots_outside_home(
                            &manifold_check,
                            &home_owned,
                        )
                    })
                    .join()
                    .await
                    .map_err(|error| anyhow::anyhow!("plugin filesystem check task failed: {error}"))??;
                }
            }
            receipt.verdict = PluginExecutionVerdict::ExecutionError;
            let outcome = drive_with_calls(
                &coordinate,
                admitted.runner.clone(),
                bound,
                calls,
                input,
                DriveTiming {
                    budget,
                    declared_wall_clock: admitted.budget.wall_clock,
                    clock: &self.clock,
                    edge: self.edge.as_ref(),
                },
            )
            .await
            .inspect_err(|error| {
                if gents_pack::plugin::GuestTrap::raised_by(error) {
                    receipt.verdict = PluginExecutionVerdict::Failed;
                }
            })?;
            receipt.verdict = receipt_verdict(outcome.verdict);
            if outcome.verdict == gents_pack::plugin::PluginVerdict::Success {
                receipt.output_digest = Some(json_digest(&outcome.output));
            }
            Ok(PluginCall {
                coordinate,
                digest: record.digest.clone(),
                outcome,
                binding_note,
                receipt: receipt.clone(),
            })
        }.await;
        result.map_err(|source| RunError::Attempt {
            source,
            receipt: Box::new(receipt),
        })
    }

    async fn admit_async(&self, record: &InstalledPlugin) -> Result<Arc<Admitted>> {
        record.check_interface()?;
        if let Some(admitted) = self.cached_admission(record) {
            return Ok(admitted);
        }
        let home = self
            .home
            .as_deref()
            .context("this runtime has no plugin directory")?
            .to_path_buf();
        let record_owned = record.clone();
        let admitted =
            nuclei::task::spawn_blocking(move || Self::compile_admitted(&home, &record_owned))
                .join()
                .await
                .map_err(|error| anyhow::anyhow!("plugin admission task failed: {error}"))??;
        self.cache_admitted(record.digest.clone(), admitted.clone());
        Ok(admitted)
    }

    fn compile_admitted(home: &Path, record: &InstalledPlugin) -> Result<Arc<Admitted>> {
        let digest_hex = record.digest.strip_prefix("sha256:").with_context(|| {
            format!("installed plugin digest {:?} is not sha256", record.digest)
        })?;
        let bytes = store::read_bytes(home, digest_hex)?;
        anyhow::ensure!(
            store::content_digest_hex(&bytes) == digest_hex,
            "installed plugin {}/{} bytes do not match their digest {}; reinstall it",
            record.namespace,
            record.name,
            record.digest
        );
        let afb = afterburner_afb::Afb::from_bytes(&bytes).map_err(|error| {
            anyhow::anyhow!(
                "installed plugin {}/{} is not a readable .afb: {error}",
                record.namespace,
                record.name
            )
        })?;
        anyhow::ensure!(
            gents_pack::plugin::authority::limits_consented(
                record.declaration.limits.as_ref(),
                None,
                record.granted.is_some()
            ),
            "plugin resource limits have no recorded consent; reinstall with --grant-authority"
        );
        let budget = PluginBudget::for_plugin(&afb, &record.declaration);
        let runner = PluginRunner::compile_within_with_variables(
            &bytes,
            &record.declaration,
            &record.install_variables,
            &record.ceiling(),
        )?;
        Ok(Arc::new(Admitted {
            granted: record.granted.clone(),
            declaration: record.declaration.clone(),
            install_variables: record.install_variables.clone(),
            runner: Arc::new(runner),
            budget,
            bytes: bytes.len() as u64,
        }))
    }

    fn cache_admitted(&self, digest: String, admitted: Arc<Admitted>) {
        let mut cache = self
            .admitted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next_bytes = cache.bytes.saturating_add(admitted.bytes);
        if next_bytes > ADMITTED_BYTES_BUDGET {
            cache.entries.clear();
            cache.bytes = 0;
        }
        let added = admitted.bytes;
        if let Some(previous) = cache.entries.insert(digest, admitted) {
            cache.bytes = cache.bytes.saturating_sub(previous.bytes);
        }
        cache.bytes = cache.bytes.saturating_add(added);
    }

    fn cached_admission(&self, record: &InstalledPlugin) -> Option<Arc<Admitted>> {
        let cache = self
            .admitted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache
            .entries
            .get(&record.digest)
            .filter(|admitted| {
                admitted.granted == record.granted
                    && admitted.declaration == record.declaration
                    && admitted.install_variables == record.install_variables
            })
            .cloned()
    }

    #[cfg(test)]
    pub(crate) fn cached_admission_matches(&self, record: &InstalledPlugin) -> bool {
        self.cached_admission(record).is_some()
    }

    #[cfg(test)]
    pub(crate) fn admitted_len(&self) -> usize {
        self.admitted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .len()
    }
}

#[async_trait::async_trait]
impl gents_tools::plugin_host::PluginHost for PluginExecutor {
    fn home(&self) -> Option<&Path> {
        PluginExecutor::home(self)
    }

    fn store_pin(&self) -> Option<&store::StoreReadPin> {
        PluginExecutor::store_pin(self)
    }

    fn installed(&self) -> Result<Vec<InstalledPlugin>> {
        PluginExecutor::installed(self)
    }

    fn installed_record(&self, coordinate: &str) -> Result<InstalledPlugin> {
        PluginExecutor::installed_record(self, coordinate)
    }

    fn resolve(&self, coordinate: &str, pinned: Option<&str>) -> Result<InstalledPlugin> {
        PluginExecutor::resolve(self, coordinate, pinned).map_err(Into::into)
    }

    async fn run_source_case(
        &self,
        plugin: gents_pack::source::SealedPlugin<'_>,
        case: &gents_pack::source::SourceCase,
    ) -> gents_pack::source::CaseResult {
        crate::authoring_test::run_sealed_case(plugin, case).await
    }

    async fn call_outcome(
        &self,
        record: &InstalledPlugin,
        input: serde_json::Value,
        context: &ToolCallEnvelope,
    ) -> Result<PluginOutcome> {
        Ok(PluginExecutor::call(self, record, input, context)
            .await?
            .outcome)
    }

    async fn run_plugin_once(
        self: Arc<Self>,
        coordinate: &str,
        selected: &[gents_documents::PluginToolRef],
        agent: gents_tools::plugin_host::PluginRunAgent<'_>,
        input: serde_json::Value,
        context: &ToolCallEnvelope,
    ) -> Result<(serde_json::Value, Option<String>, Option<String>)> {
        super::tool::PluginTool::for_run(self, coordinate, selected)?
            .with_agent_data(agent.node, agent.node_did, agent.agent_did)?
            .run_once(input, context)
            .await
    }

    fn application_write_tool(
        &self,
        access: gents_store::config_client::ConfigAccess,
        collections: std::collections::BTreeSet<String>,
        actor: Option<identity::Did>,
        capabilities: gents_tools::plugin_host::DbWriteCapabilities,
    ) -> Result<Box<dyn gents_loop::tool::ToolDyn>> {
        Ok(Box::new(
            crate::application_write::WriteTool::new(access, collections, actor)
                .with_capabilities(capabilities),
        ))
    }

    fn plugin_tool(
        self: Arc<Self>,
        plugin: &gents_documents::PluginToolRef,
        read_root: Option<PathBuf>,
        own_folder: Option<PathBuf>,
        node: Arc<defra_node::Node>,
        node_did: &str,
        agent_did: Option<&str>,
    ) -> Result<Box<dyn gents_loop::tool::ToolDyn>> {
        Ok(Box::new(
            super::tool::PluginTool::resolve(self, plugin, read_root)?
                .with_own_folder(own_folder)
                .with_agent_data(node, node_did, agent_did)?,
        ))
    }
}

pub async fn call_runner(
    coordinate: &str,
    runner: Arc<PluginRunner>,
    input: serde_json::Value,
    budget: PluginBudget,
    bound: Option<BoundDir>,
) -> Result<PluginOutcome> {
    drive(coordinate, runner, None, input, budget, bound, None).await
}

/// The receipt of a finished attempt: the call's own, the one its failure
/// carries, or `refused` when it failed before running.
fn receipt_of(
    result: &Result<PluginCall, RunError>,
    refused: PluginExecutionReceipt,
) -> PluginExecutionReceipt {
    match result {
        Ok(call) => call.receipt.clone(),
        Err(RunError::Attempt { receipt, .. }) => receipt.as_ref().clone(),
        Err(RunError::Refused(_)) => refused,
    }
}

async fn drive(
    coordinate: &str,
    runner: Arc<PluginRunner>,
    model: Option<model_calls::Session>,
    input: serde_json::Value,
    budget: PluginBudget,
    bound: Option<BoundDir>,
    tools: Option<super::tool_calls::Session>,
) -> Result<PluginOutcome> {
    let calls = HostCalls {
        model,
        http: http_calls::Session::for_grant(coordinate, &runner.manifold)?,
        tools,
        data: None,
        jobs: None,
        actors: None,
    };
    let declared = budget.wall_clock;
    let clock: Arc<dyn Fn() -> std::time::Instant + Send + Sync> =
        Arc::new(std::time::Instant::now);
    let edge = gents_protocol::graphql::process_edge().ok();
    drive_with_calls(
        coordinate,
        runner,
        bound,
        calls,
        input,
        DriveTiming {
            budget,
            declared_wall_clock: declared,
            clock: &clock,
            edge: edge.as_ref(),
        },
    )
    .await
}

struct DriveTiming<'a> {
    budget: PluginBudget,
    declared_wall_clock: std::time::Duration,
    clock: &'a Arc<dyn Fn() -> std::time::Instant + Send + Sync>,
    edge: Option<&'a edge::Edge>,
}

pub(crate) async fn run_plugin_blocking<F, T>(edge: Option<&edge::Edge>, operation: F) -> Result<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let resolved = edge
        .cloned()
        .or_else(|| gents_protocol::graphql::process_edge().ok());
    match resolved {
        Some(edge) => edge
            .spawn_pinned(move || async move { operation() })
            .within(std::time::Duration::MAX)
            .await
            .map_err(|error| anyhow::anyhow!("plugin worker stopped unexpectedly: {error}")),
        None => nuclei::task::spawn_blocking(operation)
            .join()
            .await
            .map_err(|error| anyhow::anyhow!("plugin worker stopped unexpectedly: {error}")),
    }
}

/// The round of an artifact: the compiled `.afb` over its bound directory.
fn artifact_round(runner: Arc<PluginRunner>, bound: Option<BoundDir>) -> rounds::Round {
    Arc::new(move |input, budget| match bound.as_ref() {
        Some(bound) => runner.call_bound(&input, &budget, bound),
        None => runner.call(&input, &budget),
    })
}

async fn drive_with_calls(
    coordinate: &str,
    runner: Arc<PluginRunner>,
    bound: Option<BoundDir>,
    calls: HostCalls,
    input: serde_json::Value,
    timing: DriveTiming<'_>,
) -> Result<PluginOutcome> {
    if runner.definition().imports_host_call() {
        return super::host_calls::run(
            runner,
            bound,
            input,
            timing.budget,
            timing.declared_wall_clock,
            calls.tools,
            timing.edge,
        )
        .await
        .map_err(Into::into);
    }
    let round = artifact_round(runner, bound);
    if calls.is_empty() {
        run_plugin_blocking(timing.edge, move || round(input, timing.budget))
            .await
            .with_context(|| format!("plugin {coordinate} stopped unexpectedly"))?
    } else {
        let clock = Arc::clone(timing.clock);
        rounds::drive_with_clock_on(timing.edge, calls, input, timing.budget, round, move || {
            clock()
        })
        .await
    }
}
