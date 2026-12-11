//! The host's JavaScript step engine: Afterburner's embedded QuickJS
//! (`Mode::Wasm`, Wasmtime plus the QuickJS plugin baked into the crate, no
//! external toolchain), sealed (no filesystem, network or environment). One
//! JSON in and one JSON out per call, under the fuel, memory, wall-clock and
//! output bounds of a plugin budget.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;

use afterburner::{Afterburner, Mode};
use afterburner_core::{AfterburnerError, FuelGauge, Manifold, ScriptId, StateStore};
use anyhow::Result;
use rapidhash::{HashMapExt, RapidHashMap};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{PluginBudget, PluginOutcome, PluginVerdict};

/// `[runtime] target` stamped on zero-compiler JS/TS `.afb` bundles that run
/// inside Afterburner's embedded QuickJS-in-WASM engine without `javy`.
pub const EMBEDDED_JS_RUNTIME_TARGET: &str = "afterburner-quickjs-wasm";

/// Archive member holding the pre-transpiled, linked CJS bundle for an
/// [`EMBEDDED_JS_RUNTIME_TARGET`] `.afb`.
pub const EMBEDDED_JS_BUNDLE_MEMBER: &str = "precompiled/quickjs/bundle.js";

/// Largest script the engine compiles.
///
/// External premise: the pinned Afterburner compiles a registered script to
/// bytecode under `FuelGauge::unlimited()`, with no memory cap and no
/// interruption (`afterburner-wasi`, `compile_to_bytecode_with_mode`), so the
/// size of the source is the only bound a caller can place on a compilation.
pub const MAX_SCRIPT_BYTES: usize = 4 * 1024 * 1024;

/// Why the engine does not hold a script ready to run.
#[derive(Debug, thiserror::Error)]
pub enum ScriptError {
    #[error("embedded JS artifact is missing {}", EMBEDDED_JS_BUNDLE_MEMBER)]
    MissingBundle,
    #[error("{} is not valid UTF-8", EMBEDDED_JS_BUNDLE_MEMBER)]
    BundleNotUtf8(#[source] std::str::Utf8Error),
    #[error(
        "the script of {plugin} is {bytes} bytes; the limit is {} MiB",
        MAX_SCRIPT_BYTES / 1024 / 1024
    )]
    TooLarge { plugin: String, bytes: usize },
    #[error("JavaScript compilation failed for {plugin}: {message}")]
    Compile { plugin: String, message: String },
    #[error("the JS step engine did not start: {0}")]
    EngineStart(String),
    #[error("registering the script of {plugin}")]
    Register {
        plugin: String,
        #[source]
        source: AfterburnerError,
    },
}

/// Returns whether `afb` targets the embedded QuickJS-in-WASM runner.
pub fn is_embedded_js(afb: &afterburner_afb::Afb) -> bool {
    afb.manifest.runtime.target.as_deref() == Some(EMBEDDED_JS_RUNTIME_TARGET)
}

/// Extracts the UTF-8 JavaScript bundle from an [`EMBEDDED_JS_RUNTIME_TARGET`] `.afb`.
pub fn embedded_js_source(afb: &afterburner_afb::Afb) -> Result<&str, ScriptError> {
    let bytes = afb
        .precompiled
        .get(EMBEDDED_JS_BUNDLE_MEMBER)
        .ok_or(ScriptError::MissingBundle)?;
    std::str::from_utf8(bytes).map_err(ScriptError::BundleNotUtf8)
}

/// Validates that `script` compiles cleanly inside the embedded QuickJS engine
/// (catches syntax errors at build time with zero external toolchain). The
/// script stays compiled only while another holder leases it.
pub fn validate(script: &str, plugin: &str) -> Result<(), ScriptError> {
    ScriptLease::acquire(script, plugin).map(drop)
}

/// Discards all `afterburner:state` writes so sealed JS plugins and workflows
/// running on the shared process engine cannot leak state across calls,
/// plugins, or sessions, nor allocate unbounded host RAM.
struct NoopStateStore;

impl StateStore for NoopStateStore {
    fn get(&self, _key: &str) -> Option<Vec<u8>> {
        None
    }

    fn set(&self, _key: &str, _value: Vec<u8>) {}

    fn delete(&self, _key: &str) {}

    fn increment_i64(&self, _key: &str, _delta: i64) -> i64 {
        0
    }
}

/// Who keeps one script compiled on the engine.
#[derive(Default)]
struct Holders {
    leases: usize,
    /// `eval` ran it: it stays compiled for the life of the process.
    pinned: bool,
}

type ScriptKey = [u8; 32];

fn key_of(script: &str) -> ScriptKey {
    Sha256::digest(script.as_bytes()).into()
}

/// The sealed JS engine and the holders of every script it has compiled, by
/// the script's digest. A script is unloaded only under the holders' lock and
/// only once it has no holder, and a holder is counted before its script is
/// registered, so no unload can fall between a holder's registration and its
/// run.
struct Engine {
    afterburner: Afterburner,
    holders: Mutex<RapidHashMap<ScriptKey, Holders>>,
}

impl Engine {
    fn holders(&self) -> MutexGuard<'_, RapidHashMap<ScriptKey, Holders>> {
        self.holders.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn register(&'static self, script: &str, plugin: &str) -> Result<Registered, ScriptError> {
        match self.afterburner.register(script) {
            Ok(id) => Ok(Registered { engine: self, id }),
            Err(AfterburnerError::CompileFailed(message)) => Err(ScriptError::Compile {
                plugin: plugin.to_owned(),
                message,
            }),
            Err(source) => Err(ScriptError::Register {
                plugin: plugin.to_owned(),
                source,
            }),
        }
    }

    /// Gives up one lease on `key`, unloading `id` when that leaves the
    /// script with no holder.
    fn release(&self, key: &ScriptKey, id: Option<&ScriptId>) {
        let mut holders = self.holders();
        let Some(held) = holders.get_mut(key) else {
            return;
        };
        held.leases = held.leases.saturating_sub(1);
        if held.leases == 0 && !held.pinned {
            holders.remove(key);
            if let Some(id) = id {
                self.afterburner.unload(id);
            }
        }
    }
}

static ENGINE: OnceLock<std::result::Result<Engine, String>> = OnceLock::new();

/// The one sealed JS engine of this process.
fn engine() -> Result<&'static Engine, ScriptError> {
    ENGINE
        .get_or_init(|| {
            Afterburner::builder()
                .mode(Mode::Wasm)
                .manifold(Manifold::sealed())
                .state_store(Arc::new(NoopStateStore))
                .build()
                .map(|afterburner| Engine {
                    afterburner,
                    holders: Mutex::new(RapidHashMap::new()),
                })
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|error| ScriptError::EngineStart(error.clone()))
}

/// A script compiled on the process engine.
#[derive(Clone, Copy)]
struct Registered {
    engine: &'static Engine,
    id: ScriptId,
}

fn within_size(script: &str, plugin: &str) -> Result<(), ScriptError> {
    if script.len() > MAX_SCRIPT_BYTES {
        return Err(ScriptError::TooLarge {
            plugin: plugin.to_owned(),
            bytes: script.len(),
        });
    }
    Ok(())
}

/// A script kept compiled on the process engine for as long as the lease
/// lives: no other holder's release, and no validation of the same text, can
/// unload it.
pub struct ScriptLease {
    key: ScriptKey,
    registered: Registered,
}

impl std::fmt::Debug for ScriptLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptLease")
            .field("id", &self.registered.id)
            .finish()
    }
}

impl ScriptLease {
    /// Compiles `script` (`module.exports = (input) => output`) and holds it.
    /// `plugin` names the caller in errors.
    pub fn acquire(script: &str, plugin: &str) -> Result<Self, ScriptError> {
        within_size(script, plugin)?;
        let engine = engine()?;
        let key = key_of(script);
        engine.holders().entry(key).or_default().leases += 1;
        match engine.register(script, plugin) {
            Ok(registered) => Ok(Self { key, registered }),
            Err(error) => {
                engine.release(&key, None);
                Err(error)
            }
        }
    }

    /// Runs the held script once on `input`, bounded by `budget`.
    pub fn run(&self, input: &Value, budget: &PluginBudget) -> PluginOutcome {
        run(self.registered, Instant::now(), input, budget)
    }
}

impl Drop for ScriptLease {
    fn drop(&mut self) {
        let Registered { engine, id } = self.registered;
        engine.release(&self.key, Some(&id));
    }
}

/// Compiles `script` and keeps it for the life of the process.
fn pinned(script: &str, plugin: &str) -> Result<Registered, ScriptError> {
    within_size(script, plugin)?;
    let engine = engine()?;
    let key = key_of(script);
    engine.holders().entry(key).or_default().pinned = true;
    let registered = engine.register(script, plugin);
    if matches!(registered, Err(ScriptError::Compile { .. })) {
        let mut holders = engine.holders();
        if holders.get(&key).is_some_and(|held| held.leases == 0) {
            holders.remove(&key);
        }
    }
    registered
}

/// Runs `script` (`module.exports = (input) => output`) once on `input`,
/// bounded by `budget`: the script's value on success, else the engine's
/// verdict and wording. `plugin` names the caller in errors. The script stays
/// compiled for the process, and starting the engine and compiling the script
/// count against the wall clock.
pub fn eval(
    script: &str,
    plugin: &str,
    input: &Value,
    budget: &PluginBudget,
) -> Result<PluginOutcome> {
    let started = Instant::now();
    match pinned(script, plugin) {
        Ok(registered) => Ok(run(registered, started, input, budget)),
        Err(ScriptError::Compile { message, .. }) => Ok(PluginOutcome {
            verdict: PluginVerdict::Failed,
            output: Value::Null,
            diagnostics: format!("the script does not compile: {message}"),
            fuel_used: 0,
            wall_ms: elapsed_ms(started),
        }),
        Err(refused @ ScriptError::TooLarge { .. }) => Ok(PluginOutcome {
            verdict: PluginVerdict::Failed,
            output: Value::Null,
            diagnostics: refused.to_string(),
            fuel_used: 0,
            wall_ms: elapsed_ms(started),
        }),
        Err(error) => Err(error.into()),
    }
}

/// Runs a compiled script once on `input` within what `budget` leaves of its
/// wall clock since `started`.
///
/// External premise: the pinned Afterburner answers `run_with` with the
/// script's value alone; the fuel a run consumed is not observable. A run
/// under a finite fuel allowance is therefore reported as having used all of
/// it, the upper bound, so a caller that sums `fuel_used` across calls never
/// grants more than its budget. A run with no fuel allowance reports none.
fn run(
    registered: Registered,
    started: Instant,
    input: &Value,
    budget: &PluginBudget,
) -> PluginOutcome {
    let timed_out = || {
        format!(
            "the script did not answer within its {}ms wall-clock budget and was stopped",
            budget.wall_clock.as_millis()
        )
    };
    let outcome = |verdict, output, diagnostics: String, fuel_used| PluginOutcome {
        verdict,
        output,
        diagnostics,
        fuel_used,
        wall_ms: elapsed_ms(started),
    };
    let remaining = budget.wall_clock.saturating_sub(started.elapsed());
    if remaining.is_zero() {
        return outcome(PluginVerdict::Timeout, Value::Null, timed_out(), 0);
    }
    let limits = FuelGauge {
        fuel: budget.fuel,
        memory_bytes: Some(usize::try_from(budget.memory_bytes).unwrap_or(usize::MAX)),
        timeout_ms: Some(u64::try_from(remaining.as_millis().max(1)).unwrap_or(u64::MAX)),
        output_bytes: Some(budget.max_output_bytes),
        manifold: Manifold::sealed(),
        ..FuelGauge::default()
    };
    let charged = budget.fuel.unwrap_or(0);
    let Registered { engine, id } = registered;
    match engine.afterburner.run_with(&id, input, &limits) {
        Ok(output) => outcome(PluginVerdict::Success, output, String::new(), charged),
        Err(AfterburnerError::FuelExhausted) => outcome(
            PluginVerdict::OutOfFuel,
            Value::Null,
            "the script exhausted its fuel budget".into(),
            charged,
        ),
        Err(AfterburnerError::MemoryLimit) => outcome(
            PluginVerdict::OutOfMemory,
            Value::Null,
            "the script exceeded its memory budget".into(),
            charged,
        ),
        Err(AfterburnerError::Timeout) => {
            outcome(PluginVerdict::Timeout, Value::Null, timed_out(), charged)
        }
        Err(AfterburnerError::OutputTooLarge { limit }) => outcome(
            PluginVerdict::BadOutput,
            Value::Null,
            format!("the script's output passed the {limit} byte cap"),
            charged,
        ),
        Err(error) => outcome(
            PluginVerdict::Failed,
            Value::Null,
            format!("the script failed: {error}"),
            charged,
        ),
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::{FsGrant, PluginVerdict};
    use serde_json::json;
    use std::time::Duration;

    fn budget() -> PluginBudget {
        PluginBudget {
            fuel: None,
            memory_bytes: 64 * 1024 * 1024,
            wall_clock: Duration::from_secs(5),
            max_output_bytes: 1024 * 1024,
            max_rounds: crate::plugin::DEFAULT_MAX_ROUNDS,
        }
    }

    #[test]
    fn a_script_that_does_not_compile_fails_with_the_message() {
        let outcome = eval(
            "module.exports = (i) => {",
            "workflow",
            &json!({}),
            &budget(),
        )
        .unwrap();
        assert_eq!(outcome.verdict, PluginVerdict::Failed);
        assert!(
            outcome.diagnostics.contains("does not compile"),
            "{}",
            outcome.diagnostics
        );
    }

    #[test]
    fn a_script_that_never_returns_hits_the_wall_clock() {
        let outcome = eval(
            "module.exports = (i) => { for (;;) {} };",
            "workflow",
            &json!({}),
            &PluginBudget {
                wall_clock: Duration::from_millis(300),
                ..budget()
            },
        )
        .unwrap();
        assert!(
            matches!(
                outcome.verdict,
                PluginVerdict::Timeout | PluginVerdict::OutOfFuel
            ),
            "{:?} {}",
            outcome.verdict,
            outcome.diagnostics
        );
    }

    fn build_embedded_js_afb(bundle_js: &str) -> Vec<u8> {
        use afterburner_afb::manifest::{Format, Manifest, Package, Runtime};
        use afterburner_afb::pack::Builder;
        let manifest = Manifest {
            format: Format {
                version: afterburner_afb::reader_format_version(),
                min_reader: None,
            },
            package: Package {
                name: "demo".to_owned(),
                namespace: "node".to_owned(),
                version: "0.1.0".to_owned(),
                language: "js".to_owned(),
                entry: "source/main.js".to_owned(),
                description: None,
                homepage: None,
                license: None,
                keywords: vec![],
            },
            runtime: Runtime {
                min: afterburner_core::VERSION.to_owned(),
                target: Some(EMBEDDED_JS_RUNTIME_TARGET.to_owned()),
            },
            dependencies: Default::default(),
            npm: Default::default(),
            pip: Default::default(),
            gem: Default::default(),
            signature: None,
            metadata: Default::default(),
            extra: Default::default(),
        };
        Builder::new(manifest, Manifold::sealed())
            .source("source/main.js", bundle_js.as_bytes().to_vec())
            .precompiled(EMBEDDED_JS_BUNDLE_MEMBER, bundle_js.as_bytes().to_vec())
            .build()
            .unwrap()
            .0
    }

    #[test]
    fn embedded_js_afb_runs_through_plugin_runner_and_refuses_unbounded_fs() {
        let afb = build_embedded_js_afb("module.exports = (input) => ({ doubled: input.n * 2 });");
        let sealed_plugin: crate::pack::PackPlugin = serde_json::from_value(json!({
            "name": "demo",
            "description": "embedded js plugin",
            "artifact": "plugins/demo.afb",
            "language": "js",
            "input_schema": {"type": "object"},
        }))
        .unwrap();
        let outcome = crate::plugin::PluginRunner::compile(&afb, &sealed_plugin)
            .unwrap()
            .call(&json!({"n": 21}), &budget())
            .unwrap();
        assert_eq!(outcome.verdict, PluginVerdict::Success);
        assert_eq!(outcome.output, json!({"doubled": 42}));

        let fs_plugin: crate::pack::PackPlugin = serde_json::from_value(json!({
            "name": "demo_fs",
            "description": "embedded js plugin requesting fs",
            "artifact": "plugins/demo.afb",
            "language": "js",
            "input_schema": {"type": "object"},
            "manifold": {
                "fs": {"ReadOnly": ["/tmp"]},
                "net": "None",
                "env": "None",
                "crypto": false,
                "child_process": false
            },
        }))
        .unwrap();
        let ceiling = Manifold {
            fs: afterburner_core::FsAccess::ReadOnly(vec![std::path::PathBuf::from("/tmp")]),
            ..Manifold::sealed()
        };
        let err = crate::plugin::PluginRunner::compile_within(&afb, &fs_plugin, &ceiling)
            .expect_err("embedded JS must refuse filesystem grants");
        assert!(
            format!("{err:#}").contains("read-only filesystem grant"),
            "{err:#}"
        );
    }

    #[test]
    fn admission_of_an_embedded_script_conforms_to_lean() {
        use gents_lean_vocab::families::pack_embedded_script_admit as family;
        let afb = build_embedded_js_afb("module.exports = (input) => input;");
        family::replay::<FsGrant>(|case| {
            let manifold = json!({
                "fs": match case.fs {
                    FsGrant::None => json!("None"),
                    FsGrant::ReadOnly => json!({"ReadOnly": ["/tmp"]}),
                    FsGrant::ReadWrite => json!({"ReadWrite": ["/tmp"]}),
                },
                "net": if case.net_servable { json!("None") } else { json!({"OutboundFull": null}) },
                "env": if case.env { "Full" } else { "None" },
                "crypto": false,
                "child_process": false,
            });
            let plugin: crate::pack::PackPlugin = serde_json::from_value(json!({
                "name": "demo",
                "description": "embedded js plugin",
                "artifact": "plugins/demo.afb",
                "language": "js",
                "input_schema": {"type": "object"},
                "host_imports": if case.host_imports { json!(["host_call"]) } else { json!([]) },
                "manifold": manifold,
            }))
            .unwrap();
            let ceiling: Manifold = serde_json::from_value(manifold).unwrap();
            crate::plugin::PluginRunner::compile_within(&afb, &plugin, &ceiling).is_ok()
        });
    }

    #[test]
    fn a_validation_does_not_unload_a_script_another_holder_leases() {
        let script = "module.exports = (input) => ({ leased: input.n + 1 });";
        let key = key_of(script);
        let lease = ScriptLease::acquire(script, "holder").unwrap();
        validate(script, "validator").unwrap();

        let outcome = lease.run(&json!({"n": 1}), &budget());
        assert_eq!(
            outcome.verdict,
            PluginVerdict::Success,
            "{}",
            outcome.diagnostics
        );
        assert_eq!(outcome.output, json!({"leased": 2}));
        assert!(engine().unwrap().holders().contains_key(&key));

        drop(lease);
        assert!(
            !engine().unwrap().holders().contains_key(&key),
            "the last lease leaves the script with no holder"
        );
    }

    #[test]
    fn a_script_a_step_ran_stays_compiled_when_a_lease_on_it_ends() {
        let script = "module.exports = (input) => ({ stepped: input.n * 3 });";
        let first = eval(script, "step", &json!({"n": 2}), &budget()).unwrap();
        assert_eq!(first.output, json!({"stepped": 6}), "{}", first.diagnostics);

        validate(script, "validator").unwrap();
        assert!(engine().unwrap().holders().contains_key(&key_of(script)));
        let again = eval(script, "step", &json!({"n": 3}), &budget()).unwrap();
        assert_eq!(again.output, json!({"stepped": 9}), "{}", again.diagnostics);
    }

    #[test]
    fn a_script_over_the_size_limit_is_refused_before_it_is_compiled() {
        let script = format!(
            "module.exports = () => 0; //{}",
            "x".repeat(MAX_SCRIPT_BYTES)
        );
        for refused in [
            ScriptLease::acquire(&script, "oversize").map(drop),
            validate(&script, "oversize"),
        ] {
            assert!(
                matches!(
                    refused,
                    Err(ScriptError::TooLarge { bytes, .. }) if bytes == script.len()
                ),
                "{refused:?}"
            );
        }
        let outcome = eval(&script, "oversize", &json!({}), &budget()).unwrap();
        assert_eq!(outcome.verdict, PluginVerdict::Failed);
        assert!(
            outcome.diagnostics.contains("the limit is 4 MiB"),
            "{}",
            outcome.diagnostics
        );
        assert!(!engine().unwrap().holders().contains_key(&key_of(&script)));
    }

    #[test]
    fn a_finite_fuel_allowance_is_charged_whole_and_no_allowance_charges_none() {
        const ALLOWANCE: u64 = 1 << 40;
        let afb = build_embedded_js_afb("module.exports = (input) => ({ metered: input.n });");
        let plugin: crate::pack::PackPlugin = serde_json::from_value(json!({
            "name": "metered",
            "description": "embedded js plugin",
            "artifact": "plugins/metered.afb",
            "language": "js",
            "input_schema": {"type": "object"},
        }))
        .unwrap();
        let runner = crate::plugin::PluginRunner::compile(&afb, &plugin).unwrap();

        let metered = runner
            .call(
                &json!({"n": 1}),
                &PluginBudget {
                    fuel: Some(ALLOWANCE),
                    ..budget()
                },
            )
            .unwrap();
        assert_eq!(
            (metered.verdict, metered.fuel_used),
            (PluginVerdict::Success, ALLOWANCE),
            "{}",
            metered.diagnostics
        );

        let unmetered = runner.call(&json!({"n": 1}), &budget()).unwrap();
        assert_eq!(
            (unmetered.verdict, unmetered.fuel_used),
            (PluginVerdict::Success, 0),
            "{}",
            unmetered.diagnostics
        );
    }

    #[test]
    fn sealed_engine_isolates_afterburner_state_across_calls() {
        let writer = r#"
            module.exports = () => {
                const state = require('afterburner:state');
                state.set('secret', 'leaked-token');
                return { wrote: true, immediate: state.get('secret') };
            };
        "#;
        let reader = r#"
            module.exports = () => {
                const state = require('afterburner:state');
                return { seen: state.get('secret') };
            };
        "#;
        let write_out = eval(writer, "writer", &json!({}), &budget()).unwrap();
        assert_eq!(
            write_out.verdict,
            PluginVerdict::Success,
            "{}",
            write_out.diagnostics
        );
        assert_eq!(write_out.output["immediate"], Value::Null);

        let read_out = eval(reader, "reader", &json!({}), &budget()).unwrap();
        assert_eq!(
            read_out.verdict,
            PluginVerdict::Success,
            "{}",
            read_out.diagnostics
        );
        assert_eq!(read_out.output["seen"], Value::Null);
    }
}
