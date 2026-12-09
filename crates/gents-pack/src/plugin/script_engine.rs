//! The host's JavaScript step engine: Afterburner's embedded QuickJS
//! (`Mode::Wasm`, Wasmtime plus the QuickJS plugin baked into the crate, no
//! external toolchain), sealed (no filesystem, network or environment). One
//! JSON in and one JSON out per call, under the fuel, memory, wall-clock and
//! output bounds of a plugin budget.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use afterburner::{Afterburner, Mode};
use afterburner_core::{AfterburnerError, FuelGauge, Manifold, StateStore};
use anyhow::{Context, Result};
use serde_json::Value;

use super::{PluginBudget, PluginOutcome, PluginVerdict};

/// `[runtime] target` stamped on zero-compiler JS/TS `.afb` bundles that run
/// inside Afterburner's embedded QuickJS-in-WASM engine without `javy`.
pub const EMBEDDED_JS_RUNTIME_TARGET: &str = "afterburner-quickjs-wasm";

/// Archive member holding the pre-transpiled, linked CJS bundle for an
/// [`EMBEDDED_JS_RUNTIME_TARGET`] `.afb`.
pub const EMBEDDED_JS_BUNDLE_MEMBER: &str = "precompiled/quickjs/bundle.js";

/// Returns whether `afb` targets the embedded QuickJS-in-WASM runner.
pub fn is_embedded_js(afb: &afterburner_afb::Afb) -> bool {
    afb.manifest.runtime.target.as_deref() == Some(EMBEDDED_JS_RUNTIME_TARGET)
}

/// Extracts the UTF-8 JavaScript bundle from an [`EMBEDDED_JS_RUNTIME_TARGET`] `.afb`.
pub fn embedded_js_source(afb: &afterburner_afb::Afb) -> Result<&str> {
    let bytes = afb
        .precompiled
        .get(EMBEDDED_JS_BUNDLE_MEMBER)
        .with_context(|| format!("embedded JS artifact is missing {EMBEDDED_JS_BUNDLE_MEMBER}"))?;
    std::str::from_utf8(bytes)
        .with_context(|| format!("{EMBEDDED_JS_BUNDLE_MEMBER} is not valid UTF-8"))
}

/// Validates that `script` compiles cleanly inside the embedded QuickJS engine
/// (catches syntax errors at build time with zero external toolchain).
pub fn validate(script: &str, plugin: &str) -> Result<()> {
    let engine = engine()?;
    let _wasi = super::wasi_runtime::enter()?;
    match engine.register(script) {
        Ok(id) => {
            engine.unload(&id);
            Ok(())
        }
        Err(AfterburnerError::CompileFailed(message)) => {
            anyhow::bail!("JavaScript compilation failed for {plugin}: {message}")
        }
        Err(error) => Err(error).with_context(|| format!("validating JavaScript for {plugin}")),
    }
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

static ENGINE: OnceLock<std::result::Result<Afterburner, String>> = OnceLock::new();

/// The one sealed JS engine of this process.
fn engine() -> Result<&'static Afterburner> {
    ENGINE
        .get_or_init(|| {
            Afterburner::builder()
                .mode(Mode::Wasm)
                .manifold(Manifold::sealed())
                .state_store(Arc::new(NoopStateStore))
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|error| anyhow::anyhow!("the JS step engine did not start: {error}"))
}

/// Runs `script` (`module.exports = (input) => output`) once on `input`,
/// bounded by `budget`: the script's value on success, else the engine's
/// verdict and wording. `plugin` names the caller in errors.
pub fn eval(
    script: &str,
    plugin: &str,
    input: &Value,
    budget: &PluginBudget,
) -> Result<PluginOutcome> {
    let engine = engine()?;
    let _wasi = super::wasi_runtime::enter()?;
    let started = Instant::now();
    let outcome = |verdict, output, diagnostics: String| PluginOutcome {
        verdict,
        output,
        diagnostics,
        fuel_used: 0,
        wall_ms: elapsed_ms(started),
    };
    let id = match engine.register(script) {
        Ok(id) => id,
        Err(AfterburnerError::CompileFailed(message)) => {
            return Ok(outcome(
                PluginVerdict::Failed,
                Value::Null,
                format!("the script does not compile: {message}"),
            ))
        }
        Err(error) => {
            return Err(error).with_context(|| format!("registering the script of {plugin}"))
        }
    };
    let remaining = budget.wall_clock.saturating_sub(started.elapsed());
    if remaining.is_zero() {
        return Ok(outcome(
            PluginVerdict::Timeout,
            Value::Null,
            format!(
                "the script did not answer within its {}ms wall-clock budget and was stopped",
                budget.wall_clock.as_millis()
            ),
        ));
    }
    let limits = FuelGauge {
        fuel: budget.fuel,
        memory_bytes: Some(usize::try_from(budget.memory_bytes).unwrap_or(usize::MAX)),
        timeout_ms: Some(u64::try_from(remaining.as_millis().max(1)).unwrap_or(u64::MAX)),
        output_bytes: Some(budget.max_output_bytes),
        manifold: Manifold::sealed(),
        ..FuelGauge::default()
    };
    Ok(match engine.run_with(&id, input, &limits) {
        Ok(output) => outcome(PluginVerdict::Success, output, String::new()),
        Err(AfterburnerError::FuelExhausted) => outcome(
            PluginVerdict::OutOfFuel,
            Value::Null,
            "the script exhausted its fuel budget".into(),
        ),
        Err(AfterburnerError::MemoryLimit) => outcome(
            PluginVerdict::OutOfMemory,
            Value::Null,
            "the script exceeded its memory budget".into(),
        ),
        Err(AfterburnerError::Timeout) => outcome(
            PluginVerdict::Timeout,
            Value::Null,
            format!(
                "the script did not answer within its {}ms wall-clock budget and was stopped",
                budget.wall_clock.as_millis()
            ),
        ),
        Err(AfterburnerError::OutputTooLarge { limit }) => outcome(
            PluginVerdict::BadOutput,
            Value::Null,
            format!("the script's output passed the {limit} byte cap"),
        ),
        Err(error) => outcome(
            PluginVerdict::Failed,
            Value::Null,
            format!("the script failed: {error}"),
        ),
    })
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::PluginVerdict;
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
