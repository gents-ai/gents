use std::path::PathBuf;
use std::time::Instant;

use afterburner::afb_run::{run_afb_bytes, AfbRunOutcome, AfbRunRequest};
use afterburner::wasi::embedder_vm::NanMode;
use afterburner_core::manifold::{EnvAccess, FsAccess, ListenAccess, NetAccess};
use anyhow::{Context, Result};

use crate::pack::{BindAccess, PackPlugin};
use gents_protocol::plugin::{
    MAX_DECLARED_MEMORY_MIB, MAX_DECLARED_OUTPUT_MIB, MAX_DECLARED_ROUNDS,
    MAX_DECLARED_WALL_CLOCK_SECS,
};

const DEFAULT_MAX_OUTPUT_BYTES: usize = 1024 * 1024;

/// Host-serviced request rounds one plugin invocation may take when its pack
/// declares no `max_rounds`.
pub const DEFAULT_MAX_ROUNDS: u32 = 64;

/// Afterburner's compiled WASI stdout pipe has this capacity; its limit must
/// stay aligned with the largest accepted plugin result.
const STDOUT_CAPTURE_PIPE_BYTES: usize = MAX_DECLARED_OUTPUT_MIB as usize * 1024 * 1024;

/// An overflowing WASI write can trap before the capture is exactly full. A
/// near-full capture is only a heuristic for classifying the trap as bad output:
/// the guest may have trapped for a different reason.
const STDOUT_CAPTURE_TRAP_MARGIN_BYTES: usize = 64 * 1024;

/// Bounds guest diagnostics retained in a plugin result.
const MAX_STDERR_BYTES: usize = 64 * 1024;

/// Per-invocation defaults can be raised by a pack's plugin declarations within
/// the host ceilings; they do not grant filesystem or network authority.
#[derive(Debug, Clone, Copy)]
pub struct PluginBudget {
    /// Per-VM execution limit. An embedded JS invocation has its own meter;
    /// Afterburner does not expose the fuel it consumed, so a run under a
    /// finite limit reports the whole limit as used (`script_engine`). The
    /// wall-clock limit bounds the whole plugin call across host imports.
    pub fuel: Option<u64>,
    pub memory_bytes: u64,
    pub wall_clock: std::time::Duration,
    pub max_output_bytes: usize,
    /// Host-serviced request rounds one invocation may take; a pack
    /// declaration raises it up to `MAX_DECLARED_ROUNDS`.
    pub max_rounds: u32,
}

impl PluginBudget {
    pub fn for_artifact(afb: &afterburner_afb::Afb) -> Self {
        let default = Self::default();
        match afterburner::afb_run::startup_floor(afb) {
            Some(floor) => Self {
                memory_bytes: default.memory_bytes.max(floor.memory_bytes),
                fuel: default
                    .fuel
                    .map(|ceiling| floor.fuel.saturating_add(ceiling)),
                wall_clock: default.wall_clock.max(INTERPRETER_BOOT_ALLOWANCE),
                ..default
            },
            None => default,
        }
    }

    pub fn for_plugin(afb: &afterburner_afb::Afb, plugin: &PackPlugin) -> Self {
        let budget = Self::for_artifact(afb);
        match &plugin.limits {
            Some(limits) => budget.with_declared_limits(limits),
            None => budget,
        }
    }

    fn with_declared_limits(mut self, limits: &crate::pack::PluginLimits) -> Self {
        self.memory_bytes = self
            .memory_bytes
            .max(u64::from(limits.memory_mib.unwrap_or(0)) * 1024 * 1024)
            .min(u64::from(MAX_DECLARED_MEMORY_MIB) * 1024 * 1024);
        self.wall_clock = self
            .wall_clock
            .max(std::time::Duration::from_secs(u64::from(
                limits.wall_clock_secs.unwrap_or(0),
            )))
            .min(std::time::Duration::from_secs(u64::from(
                MAX_DECLARED_WALL_CLOCK_SECS,
            )));
        self.max_output_bytes = self
            .max_output_bytes
            .max(
                limits
                    .max_output_mib
                    .unwrap_or(0)
                    .min(MAX_DECLARED_OUTPUT_MIB) as usize
                    * 1024
                    * 1024,
            )
            .min(MAX_DECLARED_OUTPUT_MIB as usize * 1024 * 1024);
        self.max_rounds = self
            .max_rounds
            .max(limits.max_rounds.unwrap_or(0))
            .min(MAX_DECLARED_ROUNDS);
        self
    }
}

/// Interpreted artifacts with a startup floor need an allowance beyond the
/// ordinary call budget to instantiate before guest code can run.
const INTERPRETER_BOOT_ALLOWANCE: std::time::Duration = std::time::Duration::from_secs(60);

impl Default for PluginBudget {
    fn default() -> Self {
        Self {
            fuel: None,
            memory_bytes: 64 * 1024 * 1024,
            wall_clock: std::time::Duration::from_secs(5),
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            max_rounds: DEFAULT_MAX_ROUNDS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginVerdict {
    Success,
    Refused,
    OutOfFuel,
    OutOfMemory,
    Timeout,
    BadOutput,
    Failed,
}

#[derive(Debug, thiserror::Error)]
#[error("plugin {plugin:?} trapped: {message}")]
pub struct GuestTrap {
    plugin: String,
    message: String,
}

impl GuestTrap {
    /// Whether a guest trap is the source of `error` or of any of its causes.
    pub fn in_chain(error: &anyhow::Error) -> bool {
        error.chain().any(|cause| cause.is::<Self>())
    }

    /// Whether `error` was raised as a guest trap, possibly under context.
    pub fn raised_by(error: &anyhow::Error) -> bool {
        error.is::<Self>()
    }
}

#[derive(Debug, Clone)]
pub struct PluginOutcome {
    pub verdict: PluginVerdict,
    pub output: serde_json::Value,
    pub diagnostics: String,
    pub fuel_used: u64,
    pub wall_ms: u64,
}

impl PluginOutcome {
    /// The plugin's output, or an error naming the budget or fault that stopped it.
    pub fn into_output(self, coordinate: &str) -> Result<serde_json::Value> {
        match self.verdict {
            PluginVerdict::Success => Ok(self.output),
            PluginVerdict::Refused => {
                anyhow::bail!(
                    "{coordinate} was refused before it ran: {}",
                    self.diagnostics
                )
            }
            PluginVerdict::OutOfFuel => {
                anyhow::bail!(
                    "{coordinate} ran out of its fuel budget: {}",
                    self.diagnostics
                )
            }
            PluginVerdict::OutOfMemory => {
                anyhow::bail!(
                    "{coordinate} exceeded its memory budget: {}",
                    self.diagnostics
                )
            }
            PluginVerdict::Timeout => {
                anyhow::bail!(
                    "{coordinate} exceeded its wall-clock budget: {}",
                    self.diagnostics
                )
            }
            PluginVerdict::BadOutput => anyhow::bail!(
                "{coordinate} did not return a single JSON value: {}",
                self.diagnostics
            ),
            PluginVerdict::Failed => anyhow::bail!("{coordinate} failed: {}", self.diagnostics),
        }
    }

    pub fn failure_summary(&self, coordinate: &str) -> Option<String> {
        Some(match self.verdict {
            PluginVerdict::Success => return None,
            PluginVerdict::Failed => format!("plugin {coordinate} failed: {}", self.diagnostics),
            PluginVerdict::Timeout => {
                format!("plugin {coordinate} timed out: {}", self.diagnostics)
            }
            PluginVerdict::OutOfFuel => {
                format!("plugin {coordinate} ran out of fuel: {}", self.diagnostics)
            }
            PluginVerdict::OutOfMemory => format!(
                "plugin {coordinate} exceeded memory limit: {}",
                self.diagnostics
            ),
            PluginVerdict::Refused => {
                format!("plugin {coordinate} was refused: {}", self.diagnostics)
            }
            PluginVerdict::BadOutput => format!(
                "plugin {coordinate} did not return a result: {}",
                self.diagnostics
            ),
        })
    }
}

pub struct PluginRunner {
    afb_bytes: Vec<u8>,
    /// The bundle of an artifact targeting
    /// [`script_engine::EMBEDDED_JS_RUNTIME_TARGET`], compiled at admission
    /// and held compiled for as long as the runner lives.
    embedded_js: Option<script_engine::ScriptLease>,
    plugin: PackPlugin,
    pub manifold: Manifold,
}

impl std::fmt::Debug for PluginRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginRunner")
            .field("plugin", &self.plugin.name)
            .finish()
    }
}

impl PluginRunner {
    const CEILING: Manifold = Manifold::sealed();

    pub fn compile(afb_bytes: &[u8], plugin: &PackPlugin) -> Result<Self> {
        Self::compile_within(afb_bytes, plugin, &Self::CEILING)
    }

    pub fn compile_within(
        afb_bytes: &[u8],
        plugin: &PackPlugin,
        ceiling: &Manifold,
    ) -> Result<Self> {
        Self::compile_within_with_variables(
            afb_bytes,
            plugin,
            &std::collections::BTreeMap::new(),
            ceiling,
        )
    }

    pub fn compile_within_with_variables(
        afb_bytes: &[u8],
        plugin: &PackPlugin,
        variables: &std::collections::BTreeMap<String, String>,
        ceiling: &Manifold,
    ) -> Result<Self> {
        let afb = afterburner_afb::Afb::from_bytes(afb_bytes).map_err(|error| {
            anyhow::anyhow!(
                "plugin {:?}'s artifact is not a readable .afb: {error}",
                plugin.name
            )
        })?;
        let embedded_js = if script_engine::is_embedded_js(&afb) {
            anyhow::ensure!(
                plugin.host_imports.is_empty(),
                "plugin {:?} uses the embedded JS runtime and cannot declare WASM host_imports",
                plugin.name
            );
            Some(
                script_engine::embedded_js_source(&afb)
                    .with_context(|| format!("loading embedded JS bundle for {:?}", plugin.name))?,
            )
        } else {
            None
        };
        let declared = authority::resolved_manifold(plugin, variables)?;
        let manifold = narrow_manifold(&declared, ceiling);
        if let Some(reason) = unbounded_dispatch_reason(&afb, &manifold) {
            anyhow::bail!(
                "plugin {:?} cannot be admitted: this artifact would run without every declared \
                 bound enforced ({reason})",
                plugin.name
            );
        }
        if let Some(binding) = &plugin.bind_dir {
            let supported = supported_bounds_for(&afb);
            let reads = binding.access == BindAccess::Read || !binding.write_fields.is_empty();
            let writes = binding.access == BindAccess::ReadWrite;
            for (needed, enforced, kind) in [
                (reads, supported.manifold_fs_ro, "read-only"),
                (writes, supported.manifold_fs_rw, "read-write"),
            ] {
                anyhow::ensure!(
                    !needed || enforced,
                    "plugin {:?} declares bind_dir, but its dispatch path cannot enforce a \
                     {kind} filesystem grant, so a caller-bound directory would not actually be \
                     contained",
                    plugin.name
                );
            }
        }

        let embedded_js = embedded_js
            .map(|script| script_engine::ScriptLease::acquire(script, &plugin.name))
            .transpose()
            .with_context(|| format!("admitting the embedded JS bundle of {:?}", plugin.name))?;

        Ok(Self {
            afb_bytes: afb_bytes.to_vec(),
            embedded_js,
            plugin: plugin.clone(),
            manifold,
        })
    }

    pub fn call(
        &self,
        arguments: &serde_json::Value,
        budget: &PluginBudget,
    ) -> Result<PluginOutcome> {
        self.call_with_manifold(arguments, budget, self.manifold.clone())
    }

    pub fn call_bound(
        &self,
        arguments: &serde_json::Value,
        budget: &PluginBudget,
        bound: &BoundDir,
    ) -> Result<PluginOutcome> {
        let (arguments, manifold) = self.prepare_bound(arguments, bound)?;
        self.call_with_manifold(&arguments, budget, manifold)
    }

    pub fn prepare_bound(
        &self,
        arguments: &serde_json::Value,
        bound: &BoundDir,
    ) -> Result<(serde_json::Value, Manifold)> {
        let bind_dir = self.plugin.bind_dir.as_ref().with_context(|| {
            format!(
                "plugin {:?} does not declare bind_dir; it cannot be bound to a directory",
                self.plugin.name
            )
        })?;
        let access = bind_dir.call_access(arguments);
        anyhow::ensure!(
            bound.access() >= access,
            "plugin {:?} needs {} access for this call, but {} is only allowed {}",
            self.plugin.name,
            access.as_str(),
            bound.path().display(),
            bound.access().as_str()
        );
        bound.recheck()?;
        let canonical = bound.target().to_str().with_context(|| {
            format!("bound path {} is not valid UTF-8", bound.target().display())
        })?;
        let mut arguments = if arguments.is_null() {
            serde_json::Value::Object(serde_json::Map::new())
        } else {
            arguments.clone()
        };
        let object = arguments.as_object_mut().with_context(|| {
            format!(
                "plugin {:?} arguments must be a JSON object to bind {:?}",
                self.plugin.name, bind_dir.input_field
            )
        })?;
        object.insert(
            bind_dir.input_field.clone(),
            serde_json::Value::String(canonical.to_owned()),
        );
        if let Some(field) = &bind_dir.original_field {
            let original = bound.original().to_str().with_context(|| {
                format!(
                    "bound path {} is not valid UTF-8",
                    bound.original().display()
                )
            })?;
            object.insert(
                field.clone(),
                serde_json::Value::String(original.to_owned()),
            );
        }
        let roots = vec![bound.path().to_path_buf()];
        let manifold = Manifold {
            fs: match access {
                BindAccess::Read => FsAccess::ReadOnly(roots),
                BindAccess::ReadWrite => FsAccess::ReadWrite(roots),
            },
            ..self.manifold.clone()
        };
        Ok((arguments, manifold))
    }

    fn call_with_manifold(
        &self,
        arguments: &serde_json::Value,
        budget: &PluginBudget,
        manifold: Manifold,
    ) -> Result<PluginOutcome> {
        self.call_with_host(arguments, budget, manifold, None)
    }

    pub fn call_with_host(
        &self,
        arguments: &serde_json::Value,
        budget: &PluginBudget,
        manifold: Manifold,
        host: Option<host_bridge::Bridge>,
    ) -> Result<PluginOutcome> {
        debug_assert!(
            matches!(manifold.listen, ListenAccess::None),
            "a granted manifold must never carry a listen capability"
        );
        let manifold = Manifold {
            net: NetAccess::None,
            ..manifold
        };

        anyhow::ensure!(
            fs_access_servable(&manifold.fs),
            "plugin filesystem grant must name at least one concrete root or be None"
        );
        let roots = match &manifold.fs {
            FsAccess::None => &[][..],
            FsAccess::ReadOnly(roots) | FsAccess::ReadWrite(roots) => roots.as_slice(),
        };
        for root in roots {
            if root.is_dir() {
                allowed::ensure_mount_safe(root)?;
            } else {
                anyhow::ensure!(
                    !allowed::is_protected(root)?,
                    "Runtime permission files cannot be shared with a plugin."
                );
            }
        }

        if let Some(script) = &self.embedded_js {
            anyhow::ensure!(
                matches!(manifold.fs, FsAccess::None) && matches!(manifold.env, EnvAccess::None),
                "embedded JS plugin {:?} cannot run with filesystem or environment grants",
                self.plugin.name
            );
            return Ok(script.run(arguments, budget));
        }

        let stdin =
            serde_json::to_vec(arguments).context("encoding plugin arguments as canonical JSON")?;
        let request = plugin_run_request(stdin, manifold, budget);

        let started = Instant::now();
        let session = (!self.plugin.host_imports.is_empty()).then(|| {
            std::sync::Arc::new(std::sync::Mutex::new(host_imports::ImportSession {
                script: host_imports::script_of(arguments),
                plugin: self.plugin.name.clone(),
                budget: *budget,
                started,
                stored: Vec::new(),
                failure: None,
                host,
                refill_fuel: None,
            }))
        });
        let output = match &session {
            None => run_afb_bytes(&self.afb_bytes, request).map_err(anyhow::Error::from),
            Some(session) => {
                let afb = afterburner_afb::Afb::from_bytes(&self.afb_bytes).map_err(|error| {
                    anyhow::anyhow!(
                        "plugin {:?}'s artifact is not a readable .afb: {error}",
                        self.plugin.name
                    )
                })?;
                host_imports::run_with_imports(
                    &afb,
                    request,
                    session.clone(),
                    self.plugin.imports_run_script(),
                    self.plugin.imports_host_call(),
                )
            }
        }
        .with_context(|| format!("plugin {:?} failed to start", self.plugin.name))?;
        let wall_ms = elapsed_ms(started);

        match output.outcome {
            AfbRunOutcome::OutOfFuel => Ok(PluginOutcome {
                verdict: PluginVerdict::OutOfFuel,
                output: serde_json::Value::Null,
                diagnostics: match budget.fuel {
                    Some(_) => "the plugin exhausted its fuel budget".to_owned(),
                    None => "the plugin ran out of fuel".to_owned(),
                },
                fuel_used: output.fuel_used,
                wall_ms,
            }),
            AfbRunOutcome::OutOfMemory => Ok(PluginOutcome {
                verdict: PluginVerdict::OutOfMemory,
                output: serde_json::Value::Null,
                diagnostics: "the plugin exceeded its memory budget".to_owned(),
                fuel_used: output.fuel_used,
                wall_ms,
            }),
            AfbRunOutcome::Timeout => Ok(PluginOutcome {
                verdict: PluginVerdict::Timeout,
                output: serde_json::Value::Null,
                diagnostics: format!(
                    "the plugin did not answer within its {}ms wall-clock budget and was stopped",
                    budget.wall_clock.as_millis()
                ),
                fuel_used: output.fuel_used,
                wall_ms,
            }),
            AfbRunOutcome::Trapped(message) => {
                if output.stdout.len() + STDOUT_CAPTURE_TRAP_MARGIN_BYTES
                    >= STDOUT_CAPTURE_PIPE_BYTES
                {
                    Ok(PluginOutcome {
                        verdict: PluginVerdict::BadOutput,
                        output: serde_json::Value::Null,
                        diagnostics: format!(
                            "plugin output filled the host's {} MiB stdout capture buffer \
                             before finishing; its result did not fit (guest trap: {message})",
                            STDOUT_CAPTURE_PIPE_BYTES / (1024 * 1024)
                        ),
                        fuel_used: output.fuel_used,
                        wall_ms,
                    })
                } else {
                    Err(GuestTrap {
                        plugin: self.plugin.name.clone(),
                        message,
                    }
                    .into())
                }
            }
            AfbRunOutcome::Exited(code) => Ok(host_imports::outcome_with_import_failure(
                outcome_from_exit(code, output, wall_ms, budget.max_output_bytes),
                code,
                session.as_deref(),
            )),
        }
    }

    pub fn definition(&self) -> &PackPlugin {
        &self.plugin
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn artifact_digest(&self) -> String {
        gents_protocol::digest::sha256_digest(&self.afb_bytes)
    }
}

fn plugin_run_request(stdin: Vec<u8>, manifold: Manifold, budget: &PluginBudget) -> AfbRunRequest {
    AfbRunRequest {
        stdin,
        manifold,
        fuel: Some(budget.fuel.unwrap_or(u64::MAX)),
        memory_bytes: Some(budget.memory_bytes),
        timeout: Some(budget.wall_clock),
        nan_mode: PLUGIN_NAN_MODE,
        ..Default::default()
    }
}

/// Native NaN arithmetic is an external observation: payload bits can differ across hosts.
const PLUGIN_NAN_MODE: NanMode = NanMode::Native;

fn supported_bounds_for(afb: &afterburner_afb::Afb) -> afterburner::afb_run::SupportedBounds {
    if script_engine::is_embedded_js(afb) {
        afterburner::afb_run::SupportedBounds {
            stdin: true,
            fuel: true,
            memory_bytes: true,
            timeout: true,
            manifold_fs_ro: false,
            manifold_fs_rw: false,
            manifold_env: false,
        }
    } else {
        afterburner::afb_run::bounds_for(afb)
    }
}

/// Lean owner: `Pack.EmbeddedScript.FsGrant`.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Deserialize))]
#[cfg_attr(test, serde(rename_all = "snake_case"))]
pub(crate) enum FsGrant {
    None,
    ReadOnly,
    ReadWrite,
}

fn fs_grant(fs: &FsAccess) -> FsGrant {
    match fs {
        FsAccess::ReadOnly(roots) if !roots.is_empty() => FsGrant::ReadOnly,
        FsAccess::ReadWrite(roots) if !roots.is_empty() => FsGrant::ReadWrite,
        _ => FsGrant::None,
    }
}

fn unbounded_dispatch_reason(afb: &afterburner_afb::Afb, granted: &Manifold) -> Option<String> {
    let supported = supported_bounds_for(afb);
    let mut missing: Vec<String> = Vec::new();

    if !supported.stdin {
        missing.push("the arguments on stdin".to_owned());
    }
    if !supported.fuel {
        missing.push("the fuel ceiling".to_owned());
    }
    if !supported.memory_bytes {
        missing.push("the memory ceiling".to_owned());
    }
    if !supported.timeout {
        missing.push("the wall-clock budget".to_owned());
    }

    match fs_grant(&granted.fs) {
        FsGrant::ReadOnly if !supported.manifold_fs_ro => {
            missing.push("the read-only filesystem grant".to_owned())
        }
        FsGrant::ReadWrite if !supported.manifold_fs_rw => {
            missing.push("the read-write filesystem grant".to_owned())
        }
        _ => {}
    }
    if !matches!(granted.env, EnvAccess::None) && !supported.manifold_env {
        missing.push("the environment grant".to_owned());
    }
    if let Err(why) = http_calls::net_grant(&granted.net) {
        missing.push(format!("the network grant ({why})"));
    }

    if missing.is_empty() {
        return None;
    }
    Some(format!("{} would not be enforced", missing.join(", ")))
}

fn outcome_from_exit(
    code: i32,
    output: afterburner::afb_run::AfbRunOutput,
    wall_ms: u64,
    max_output_bytes: usize,
) -> PluginOutcome {
    let mut notes = Vec::new();
    let stderr = bound(&output.stderr, MAX_STDERR_BYTES, "stderr", &mut notes);
    let diagnostics_base = String::from_utf8_lossy(stderr).into_owned();
    if code != 0 {
        notes.push(format!("plugin exited with code {code}"));
        return PluginOutcome {
            verdict: PluginVerdict::Failed,
            output: serde_json::Value::Null,
            diagnostics: append_notes(diagnostics_base, &notes),
            fuel_used: output.fuel_used,
            wall_ms,
        };
    }

    if output.stdout.len() > max_output_bytes {
        notes.push(format!(
            "plugin output exceeded {max_output_bytes} bytes ({} bytes produced); declare \
             limits.max_output_mib to raise it, up to the host ceiling",
            output.stdout.len()
        ));
        return PluginOutcome {
            verdict: PluginVerdict::BadOutput,
            output: serde_json::Value::Null,
            diagnostics: append_notes(diagnostics_base, &notes),
            fuel_used: output.fuel_used,
            wall_ms,
        };
    }

    match serde_json::from_slice::<serde_json::Value>(&output.stdout) {
        Ok(value) => PluginOutcome {
            verdict: PluginVerdict::Success,
            output: value,
            diagnostics: append_notes(diagnostics_base, &notes),
            fuel_used: output.fuel_used,
            wall_ms,
        },
        Err(error) => {
            notes.push(format!("stdout is not a single JSON value: {error}"));
            PluginOutcome {
                verdict: PluginVerdict::BadOutput,
                output: serde_json::Value::Null,
                diagnostics: append_notes(diagnostics_base, &notes),
                fuel_used: output.fuel_used,
                wall_ms,
            }
        }
    }
}

fn bound<'a>(bytes: &'a [u8], max: usize, label: &str, notes: &mut Vec<String>) -> &'a [u8] {
    if bytes.len() > max {
        notes.push(format!(
            "{label} truncated to {max} of {} bytes",
            bytes.len()
        ));
        &bytes[..max]
    } else {
        bytes
    }
}

fn append_notes(base: String, notes: &[String]) -> String {
    if notes.is_empty() {
        base
    } else if base.is_empty() {
        notes.join("; ")
    } else {
        format!("{base} ({})", notes.join("; "))
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Lean `Pack.PluginGrantDeclaration.fsServable`: `ReadOnly` and `ReadWrite`
/// must carry at least one concrete root; empty vectors are refused so they can
/// never behave as wildcards.
pub fn fs_access_servable(fs: &FsAccess) -> bool {
    match fs {
        FsAccess::None => true,
        FsAccess::ReadOnly(roots) | FsAccess::ReadWrite(roots) => !roots.is_empty(),
    }
}

/// Refuses any standing `manifold.fs` root that lies inside or contains `gents_home`.
pub fn check_fs_roots_outside_home(
    manifold: &Manifold,
    gents_home: &std::path::Path,
) -> Result<()> {
    let roots = match &manifold.fs {
        FsAccess::None => return Ok(()),
        FsAccess::ReadOnly(roots) | FsAccess::ReadWrite(roots) => roots.as_slice(),
    };
    for root in roots {
        allowed::reject_gents_home(root, gents_home, &root.display().to_string())
            .map_err(anyhow::Error::msg)?;
    }
    Ok(())
}

pub(crate) fn canonical_fs_access(fs: &FsAccess) -> FsAccess {
    fn dedup_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
        let mut deduped = Vec::new();
        for root in roots {
            if !deduped.contains(root) {
                deduped.push(root.clone());
            }
        }
        deduped
    }
    if !fs_access_servable(fs) {
        return FsAccess::None;
    }
    match fs {
        FsAccess::None => FsAccess::None,
        FsAccess::ReadOnly(roots) => FsAccess::ReadOnly(dedup_roots(roots)),
        FsAccess::ReadWrite(roots) => FsAccess::ReadWrite(dedup_roots(roots)),
    }
}

pub(crate) fn narrow_manifold(declared: &Manifold, ceiling: &Manifold) -> Manifold {
    fn narrower_hosts(a: &Option<Vec<String>>, b: &Option<Vec<String>>) -> Option<Vec<String>> {
        match (a, b) {
            (None, other) | (other, None) => other.clone(),
            (Some(a), Some(b)) => {
                let mut merged: Vec<String> =
                    a.iter().filter(|host| b.contains(host)).cloned().collect();
                merged.sort();
                merged.dedup();
                Some(merged)
            }
        }
    }

    fn intersect_roots(a: &[PathBuf], b: &[PathBuf]) -> Vec<PathBuf> {
        let mut merged = Vec::new();
        for root in a {
            if b.contains(root) && !merged.contains(root) {
                merged.push(root.clone());
            }
        }
        merged
    }

    Manifold {
        fs: match (&declared.fs, &ceiling.fs) {
            (FsAccess::None, _) | (_, FsAccess::None) => FsAccess::None,
            (FsAccess::ReadOnly(a), FsAccess::ReadOnly(b))
            | (FsAccess::ReadOnly(a), FsAccess::ReadWrite(b))
            | (FsAccess::ReadWrite(a), FsAccess::ReadOnly(b)) => {
                let merged = intersect_roots(a, b);
                if merged.is_empty() {
                    FsAccess::None
                } else {
                    FsAccess::ReadOnly(merged)
                }
            }
            (FsAccess::ReadWrite(a), FsAccess::ReadWrite(b)) => {
                let merged = intersect_roots(a, b);
                if merged.is_empty() {
                    FsAccess::None
                } else {
                    FsAccess::ReadWrite(merged)
                }
            }
        },
        net: match (&declared.net, &ceiling.net) {
            (NetAccess::None, _) | (_, NetAccess::None) => NetAccess::None,
            (NetAccess::OutboundHttp(a), NetAccess::OutboundHttp(b)) => {
                NetAccess::OutboundHttp(narrower_hosts(a, b))
            }
            (NetAccess::OutboundHttp(a), NetAccess::OutboundFull(b))
            | (NetAccess::OutboundFull(a), NetAccess::OutboundHttp(b)) => {
                NetAccess::OutboundHttp(narrower_hosts(a, b))
            }
            (NetAccess::OutboundFull(a), NetAccess::OutboundFull(b)) => {
                NetAccess::OutboundFull(narrower_hosts(a, b))
            }
        },
        env: match (&declared.env, &ceiling.env) {
            (EnvAccess::None, _) | (_, EnvAccess::None) => EnvAccess::None,
            (EnvAccess::Full, EnvAccess::Full) => EnvAccess::Full,
            (EnvAccess::Full, EnvAccess::AllowList(keys))
            | (EnvAccess::AllowList(keys), EnvAccess::Full) => EnvAccess::AllowList(keys.clone()),
            (EnvAccess::AllowList(a), EnvAccess::AllowList(b)) => {
                let mut merged: Vec<String> =
                    a.iter().filter(|key| b.contains(key)).cloned().collect();
                merged.sort();
                merged.dedup();
                EnvAccess::AllowList(merged)
            }
        },
        listen: ListenAccess::None,
        crypto: declared.crypto && ceiling.crypto,
        child_process: declared.child_process && ceiling.child_process,
        worker: false,
        allow_exit: declared.allow_exit && ceiling.allow_exit,
        http_timeout_ms: match (declared.http_timeout_ms, ceiling.http_timeout_ms) {
            (None, other) | (other, None) => other,
            (Some(a), Some(b)) => Some(a.min(b)),
        },
    }
}

pub mod allowed;
pub mod authority;
mod bound;
pub mod db_budget;
pub use bound::{BoundDir, InvocationConsent};

pub fn attempts_allowed(max_attempts: Option<u32>) -> u32 {
    max_attempts.unwrap_or(1).max(1)
}

pub fn retry_backoff(attempts: u32) -> std::time::Duration {
    std::time::Duration::from_secs(1u64 << attempts.saturating_sub(1).min(6))
        .min(std::time::Duration::from_secs(60))
}
pub mod host_bridge;
pub mod host_imports;
pub mod http_calls;
pub mod install;
pub mod js_compile;
pub mod model_binding;
#[cfg(test)]
mod profile_switch_tests;
pub mod script_engine;
pub mod store;
pub mod ux;

pub use afterburner_core::manifold::Manifold;

#[cfg(any(test, feature = "test-fixtures"))]
pub mod http_test_server;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod test_fixtures;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod tests;
