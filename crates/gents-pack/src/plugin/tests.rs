#[cfg(test)]
pub mod call_bound;
#[cfg(test)]
#[cfg(target_os = "macos")]
mod trap_handler;

use super::test_fixtures::filled_output_wat;
#[cfg(test)]
use super::test_fixtures::{
    build_plugin_afb, build_plugin_pack, plugin_named, source_only_afb, ECHO_WAT, IMPORTING_WAT,
    PLUGIN_ARTIFACT,
};
#[cfg(test)]
use super::*;

#[test]
fn echo_plugin_returns_exactly_its_input() {
    let (plugin, afb) = build_plugin_pack("echo_pack", ECHO_WAT, None);
    let runner = PluginRunner::compile(&afb, &plugin).expect("compiles");
    assert_eq!(runner.definition().name, "plugin");

    let arguments = serde_json::json!({"hello": "world", "n": 42});
    let outcome = runner
        .call(&arguments, &PluginBudget::default())
        .expect("call succeeds");
    assert_eq!(outcome.verdict, PluginVerdict::Success);
    assert_eq!(outcome.output, arguments);
}

#[test]
fn two_calls_on_one_runner_never_see_each_others_arguments() {
    let (plugin, afb) = build_plugin_pack("echo_twice_pack", ECHO_WAT, None);
    let runner = PluginRunner::compile(&afb, &plugin).expect("compiles");

    let first = runner
        .call(&serde_json::json!({"call": 1}), &PluginBudget::default())
        .expect("first call");
    let second = runner
        .call(&serde_json::json!({"call": 2}), &PluginBudget::default())
        .expect("second call");

    assert_eq!(first.output, serde_json::json!({"call": 1}));
    assert_eq!(second.output, serde_json::json!({"call": 2}));
}

#[test]
fn non_json_stdout_is_bad_output() {
    let wat_source = r#"
          (module
            (import "wasi_snapshot_preview1" "fd_write"
              (func $fd_write (param i32 i32 i32 i32) (result i32)))
            (memory (export "memory") 1)
            (data (i32.const 0) "not json")
            (func (export "_start")
              i32.const 16  i32.const 0  i32.store
              i32.const 20  i32.const 8  i32.store
              i32.const 1
              i32.const 16
              i32.const 1
              i32.const 24
              call $fd_write
              drop))
        "#;
    let (plugin, afb) = build_plugin_pack("bad_output_pack", wat_source, None);
    let runner = PluginRunner::compile(&afb, &plugin).expect("compiles");

    let outcome = runner
        .call(&serde_json::json!({}), &PluginBudget::default())
        .expect("call succeeds at the VM level");
    assert_eq!(outcome.verdict, PluginVerdict::BadOutput);
    assert_eq!(outcome.output, serde_json::Value::Null);
    assert!(
        outcome.diagnostics.contains("not a single JSON value"),
        "diagnostics: {}",
        outcome.diagnostics
    );
}

#[test]
fn a_non_zero_exit_is_a_failure_even_with_json_stdout() {
    let wat_source = r#"
          (module
            (import "wasi_snapshot_preview1" "fd_write"
              (func $fd_write (param i32 i32 i32 i32) (result i32)))
            (import "wasi_snapshot_preview1" "proc_exit"
              (func $proc_exit (param i32)))
            (memory (export "memory") 1)
            (data (i32.const 0) "{}")
            (func (export "_start")
              i32.const 16  i32.const 0  i32.store
              i32.const 20  i32.const 2  i32.store
              i32.const 1
              i32.const 16
              i32.const 1
              i32.const 24
              call $fd_write
              drop
              i32.const 3
              call $proc_exit))
        "#;
    let (plugin, afb) = build_plugin_pack("failing_pack", wat_source, None);
    let runner = PluginRunner::compile(&afb, &plugin).expect("compiles");

    let outcome = runner
        .call(&serde_json::json!({}), &PluginBudget::default())
        .expect("call succeeds at the VM level");
    assert_eq!(outcome.verdict, PluginVerdict::Failed);
    assert_eq!(outcome.output, serde_json::Value::Null);
    assert!(
        outcome.diagnostics.contains("exited with code 3"),
        "diagnostics: {}",
        outcome.diagnostics
    );
}

#[test]
fn an_infinite_loop_exhausts_an_explicit_fuel_ceiling() {
    let wat_source = r#"
          (module
            (func (export "_start")
              (loop $forever
                br $forever)))
        "#;
    let (plugin, afb) = build_plugin_pack("fuel_pack", wat_source, None);
    let runner = PluginRunner::compile(&afb, &plugin).expect("compiles");

    let budget = PluginBudget {
        fuel: Some(10_000),
        ..PluginBudget::default()
    };
    let outcome = runner
        .call(&serde_json::json!({}), &budget)
        .expect("call reports fuel exhaustion, not a hard error");
    assert_eq!(outcome.verdict, PluginVerdict::OutOfFuel);
    assert_eq!(
        outcome.fuel_used, 10_000,
        "exhaustion means the whole ceiling was spent"
    );
    assert!(
        outcome.diagnostics.contains("fuel budget"),
        "a ceiling the caller set is a budget it exhausted: {}",
        outcome.diagnostics
    );
}

#[test]
fn the_default_budget_has_no_fuel_ceiling_so_a_guest_over_100_million_instructions_still_runs() {
    let wat_source = r#"
          (module
            (import "wasi_snapshot_preview1" "fd_write"
              (func $fd_write (param i32 i32 i32 i32) (result i32)))
            (memory (export "memory") 1)
            (data (i32.const 0) "{}")
            (func (export "_start")
              (local $i i32)
              (local.set $i (i32.const 100000000))
              (loop $spin
                (local.set $i (i32.sub (local.get $i) (i32.const 1)))
                (br_if $spin (i32.gt_s (local.get $i) (i32.const 0))))
              i32.const 16  i32.const 0  i32.store
              i32.const 20  i32.const 2  i32.store
              i32.const 1
              i32.const 16
              i32.const 1
              i32.const 24
              call $fd_write
              drop))
        "#;
    let (plugin, afb) = build_plugin_pack("unlimited_fuel_pack", wat_source, None);
    let runner = PluginRunner::compile(&afb, &plugin).expect("compiles");

    assert_eq!(
        PluginBudget::default().fuel,
        None,
        "the default has no ceiling"
    );
    let outcome = runner
        .call(&serde_json::json!({}), &PluginBudget::default())
        .expect("call succeeds");
    assert_eq!(outcome.verdict, PluginVerdict::Success, "{outcome:?}");
    assert_eq!(outcome.output, serde_json::json!({}));
    assert!(
        outcome.fuel_used > 100_000_000,
        "the loop alone spends more than the old fixed default: {}",
        outcome.fuel_used
    );
}

#[test]
fn a_slow_plugin_is_stopped_by_its_wall_clock_budget() {
    let wat_source = r#"
          (module
            (func (export "_start")
              (loop $forever
                br $forever)))
        "#;
    let (plugin, afb) = build_plugin_pack("timeout_pack", wat_source, None);
    let runner = PluginRunner::compile(&afb, &plugin).expect("compiles");

    let budget = PluginBudget {
        fuel: Some(5_000_000_000),
        wall_clock: std::time::Duration::from_millis(30),
        ..PluginBudget::default()
    };
    let outcome = runner
        .call(&serde_json::json!({}), &budget)
        .expect("call reports a timeout, not a hard error");
    assert_eq!(outcome.verdict, PluginVerdict::Timeout);
}

#[test]
fn a_slow_plugin_is_stopped_by_its_wall_clock_budget_even_with_unlimited_fuel() {
    let wat_source = r#"
          (module
            (func (export "_start")
              (loop $forever
                br $forever)))
        "#;
    let (plugin, afb) = build_plugin_pack("timeout_unlimited_fuel_pack", wat_source, None);
    let runner = PluginRunner::compile(&afb, &plugin).expect("compiles");

    let budget = PluginBudget {
        wall_clock: std::time::Duration::from_millis(30),
        ..PluginBudget::default()
    };
    assert_eq!(
        budget.fuel, None,
        "no ceiling: only the wall clock bounds this call"
    );
    let outcome = runner
        .call(&serde_json::json!({}), &budget)
        .expect("call reports a timeout, not a hard error");
    assert_eq!(outcome.verdict, PluginVerdict::Timeout);
}

#[test]
fn a_plugin_with_no_declared_manifold_gets_no_filesystem() {
    let wat_source = r#"
          (module
            (import "wasi_snapshot_preview1" "fd_write"
              (func $fd_write (param i32 i32 i32 i32) (result i32)))
            (memory (export "memory") 1)
            (data (i32.const 0) "{\"ok\":true}")
            (data (i32.const 16) "{\"ok\":false}")
            (func (export "_start")
              (local $errno i32)
              i32.const 64  i32.const 32  i32.store
              i32.const 68  i32.const 4   i32.store
              i32.const 3
              i32.const 64
              i32.const 1
              i32.const 72
              call $fd_write
              local.set $errno
              (if (i32.eq (local.get $errno) (i32.const 0))
                (then
                  i32.const 80  i32.const 0   i32.store
                  i32.const 84  i32.const 11  i32.store)
                (else
                  i32.const 80  i32.const 16  i32.store
                  i32.const 84  i32.const 12  i32.store))
              i32.const 1
              i32.const 80
              i32.const 1
              i32.const 88
              call $fd_write
              drop))
        "#;
    let (plugin, afb) = build_plugin_pack("no_manifold_pack", wat_source, None);
    let runner = PluginRunner::compile(&afb, &plugin).expect("compiles");
    assert_eq!(
        runner.manifold,
        Manifold::sealed(),
        "no declared manifold narrows to nothing"
    );

    let outcome = runner
        .call(&serde_json::json!({}), &PluginBudget::default())
        .expect("call succeeds");
    assert_eq!(outcome.verdict, PluginVerdict::Success);
    assert_eq!(
        outcome.output,
        serde_json::json!({"ok": false}),
        "fd 3 must not exist: no filesystem capability was granted"
    );
}

#[test]
fn a_wide_declared_manifold_is_still_narrowed_to_this_runners_ceiling() {
    let wat_source = r#"(module (func (export "_start")))"#;
    let manifold = serde_json::json!({
        "fs": {"ReadWrite": ["/data"]},
        "net": {"OutboundHttp": null},
        "env": "Full",
        "crypto": true,
        "child_process": false,
        "allow_exit": false,
        "http_timeout_ms": null,
        "listen": "None"
    });
    let (plugin, afb) = build_plugin_pack("wide_manifold_pack", wat_source, Some(manifold));
    let runner = PluginRunner::compile(&afb, &plugin).expect("compiles");
    assert_eq!(runner.manifold, Manifold::sealed());
}

#[test]
fn a_ruby_source_plugin_is_refused_at_admission_not_silently_run() {
    let afb_bytes = source_only_afb("rb_plugin", "ruby", "source/main.rb", b"puts 'hello'");
    let plugin = plugin_named("rb_plugin", "ruby");

    let error = PluginRunner::compile(&afb_bytes, &plugin)
        .expect_err("a ruby-source plugin must never be admitted");
    let message = format!("{error:#}");
    assert!(message.contains("rb_plugin"), "{message}");
    assert!(message.contains("stdin"), "{message}");
    assert!(message.contains("fuel"), "{message}");
    assert!(message.contains("wall-clock"), "{message}");
}

#[test]
fn a_default_budget_is_raised_to_what_the_artifact_needs_to_start() {
    let wasi = source_only_afb("rs_plugin", "rust", "source/main.rs", b"fn main() {}");
    let wasi = afterburner_afb::Afb::from_bytes(&wasi).expect("readable .afb");
    assert_eq!(
        PluginBudget::for_artifact(&wasi).memory_bytes,
        PluginBudget::default().memory_bytes,
        "an ordinary WASI command needs no floor, so its budget is the default"
    );

    let python = source_only_afb("py_plugin", "python", "source/main.py", b"print(1)");
    let python = afterburner_afb::Afb::from_bytes(&python).expect("readable .afb");
    let budget = PluginBudget::for_artifact(&python);
    let floor = afterburner::afb_run::startup_floor(&python).expect("python declares a floor");
    assert!(
        budget.memory_bytes >= floor.memory_bytes,
        "a budget that cannot instantiate the runtime bounds nothing: {} < {}",
        budget.memory_bytes,
        floor.memory_bytes
    );
    assert_eq!(
        budget.fuel, None,
        "the default has no ceiling, so python's startup cost never needs raising against one"
    );
    assert!(
        budget.wall_clock > PluginBudget::default().wall_clock,
        "a wall clock that cannot cover the boot reports Timeout on every call"
    );
}

#[test]
fn for_plugin_raises_the_default_to_declared_limits() {
    let wasi = source_only_afb("rs_plugin", "rust", "source/main.rs", b"fn main() {}");
    let wasi = afterburner_afb::Afb::from_bytes(&wasi).expect("readable .afb");

    let mut plugin = plugin_named("rs_plugin", "rust");
    plugin.limits = Some(crate::pack::PluginLimits {
        memory_mib: Some(512),
        wall_clock_secs: Some(120),
        max_output_mib: Some(4),
        max_rounds: None,
    });
    let budget = PluginBudget::for_plugin(&wasi, &plugin);
    assert_eq!(budget.memory_bytes, 512 * 1024 * 1024);
    assert_eq!(budget.wall_clock, std::time::Duration::from_secs(120));
    assert_eq!(budget.max_output_bytes, 4 * 1024 * 1024);

    let no_limits = plugin_named("rs_plugin", "rust");
    assert_eq!(
        PluginBudget::for_plugin(&wasi, &no_limits).memory_bytes,
        PluginBudget::for_artifact(&wasi).memory_bytes
    );
}

const LARGE_OUTPUT_PREFIX: &[u8] = b"{\"filler\":\"";
const LARGE_OUTPUT_SUFFIX: &[u8] = b"\"}";

pub fn large_json_output_wat(total_len: usize) -> String {
    let envelope_len = LARGE_OUTPUT_PREFIX.len() + LARGE_OUTPUT_SUFFIX.len();
    assert!(total_len > envelope_len, "need room for the JSON envelope");
    filled_output_wat(
        LARGE_OUTPUT_PREFIX,
        total_len - envelope_len,
        LARGE_OUTPUT_SUFFIX,
    )
}

#[test]
fn a_call_over_the_default_output_cap_succeeds_once_the_declared_limit_covers_it() {
    const TOTAL_LEN: usize = 1_500_000;
    let wat_source = large_json_output_wat(TOTAL_LEN);
    let (mut plugin, afb) = build_plugin_pack("large_output_pack", &wat_source, None);
    plugin.limits = Some(crate::pack::PluginLimits {
        memory_mib: None,
        wall_clock_secs: None,
        max_output_mib: Some(2),
        max_rounds: None,
    });
    let runner = PluginRunner::compile(&afb, &plugin).expect("compiles");

    let under_default = runner
        .call(&serde_json::json!({}), &PluginBudget::default())
        .expect("the guest itself runs to completion");
    assert_eq!(
        under_default.verdict,
        PluginVerdict::BadOutput,
        "a {TOTAL_LEN}-byte result must be refused under the default 1 MiB cap: {:?}",
        under_default.diagnostics
    );

    let afb_parsed = afterburner_afb::Afb::from_bytes(&afb).expect("readable .afb");
    let raised_budget = PluginBudget::for_plugin(&afb_parsed, &plugin);
    let raised = runner
        .call(&serde_json::json!({}), &raised_budget)
        .expect("the guest itself runs to completion");
    assert_eq!(
        raised.verdict,
        PluginVerdict::Success,
        "{:?}",
        raised.diagnostics
    );
    assert_eq!(
        raised
            .output
            .get("filler")
            .and_then(serde_json::Value::as_str)
            .map(str::len),
        Some(TOTAL_LEN - LARGE_OUTPUT_PREFIX.len() - LARGE_OUTPUT_SUFFIX.len())
    );
}

#[cfg(test)]
fn overflow_stdout_capture_pipe_wat(chunks: u32) -> String {
    const CHUNK_BYTES: u32 = 65536;
    let iovec_ptr = CHUNK_BYTES;
    let iovec_len_ptr = iovec_ptr + 4;
    let nwritten_ptr = iovec_len_ptr + 4;
    format!(
        r#"(module
  (import "wasi_snapshot_preview1" "fd_write"
    (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 2)
  (func (export "_start")
    (local $i i32)
    (i32.store (i32.const {iovec_ptr}) (i32.const 0))
    (i32.store (i32.const {iovec_len_ptr}) (i32.const {CHUNK_BYTES}))
    (local.set $i (i32.const 0))
    (block $done
      (loop $loop
        (br_if $done (i32.ge_u (local.get $i) (i32.const {chunks})))
        (call $fd_write (i32.const 1) (i32.const {iovec_ptr}) (i32.const 1) (i32.const {nwritten_ptr}))
        drop
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $loop)))
    ))
"#
    )
}

#[test]
fn a_trap_that_fills_the_stdout_capture_pipe_is_bad_output_not_a_hard_error() {
    let wat_source = overflow_stdout_capture_pipe_wat(65);
    let (plugin, afb) = build_plugin_pack("overflow_pack", &wat_source, None);
    let runner = PluginRunner::compile(&afb, &plugin).expect("compiles");

    let outcome = runner
        .call(&serde_json::json!({}), &PluginBudget::default())
        .expect("an output-capacity trap is reclassified, not a hard error");
    assert_eq!(
        outcome.verdict,
        PluginVerdict::BadOutput,
        "{:?}",
        outcome.diagnostics
    );
}

#[test]
fn a_trap_with_little_captured_output_stays_a_hard_error() {
    let wat_source = r#"(module
  (func (export "_start") unreachable))
"#;
    let (plugin, afb) = build_plugin_pack("crash_pack", wat_source, None);
    let runner = PluginRunner::compile(&afb, &plugin).expect("compiles");

    let err = runner
        .call(&serde_json::json!({}), &PluginBudget::default())
        .expect_err("a guest that never wrote stdout is a genuine crash, not BadOutput");
    assert!(err.to_string().contains("trapped"), "{err}");
}

#[test]
fn a_python_plugin_is_admitted_because_its_bounds_are_enforced() {
    let afb_bytes = source_only_afb("py_plugin", "python", "source/main.py", b"print('hello')");
    let plugin = plugin_named("py_plugin", "python");

    PluginRunner::compile(&afb_bytes, &plugin)
        .expect("python's dispatch path enforces every bound a plugin call applies");
}

#[test]
fn a_plugin_whose_artifact_is_not_a_readable_afb_is_refused() {
    let plugin = plugin_named("broken", "rust");
    let error = PluginRunner::compile(b"not an afb", &plugin).expect_err("must be refused");
    assert!(format!("{error:#}").contains("broken"), "{error:#}");
}

#[test]
fn an_admitting_caller_can_widen_the_ceiling_but_never_past_the_plugin() {
    use afterburner_core::manifold::FsAccess;

    let sealed = narrow_manifold(
        &Manifold {
            fs: FsAccess::ReadOnly(vec!["/workspace".into()]),
            ..Manifold::sealed()
        },
        &PluginRunner::CEILING,
    );
    assert!(matches!(sealed.fs, FsAccess::None));

    let admitted = narrow_manifold(
        &Manifold {
            fs: FsAccess::ReadOnly(vec!["/workspace".into()]),
            ..Manifold::sealed()
        },
        &Manifold {
            fs: FsAccess::ReadWrite(vec!["/workspace".into(), "/tmp".into()]),
            ..Manifold::sealed()
        },
    );
    match admitted.fs {
        FsAccess::ReadOnly(roots) => {
            assert_eq!(roots, vec![std::path::PathBuf::from("/workspace")])
        }
        other => panic!("a read-only request must stay read-only, got {other:?}"),
    }
}

#[test]
fn narrow_manifold_grants_the_intersection_not_the_union() {
    let declared = Manifold {
        fs: FsAccess::ReadWrite(vec![PathBuf::from("/a"), PathBuf::from("/b")]),
        net: NetAccess::OutboundFull(None),
        env: EnvAccess::Full,
        crypto: true,
        child_process: true,
        worker: true,
        allow_exit: true,
        http_timeout_ms: Some(10_000),
        listen: ListenAccess::None,
    };
    let ceiling = Manifold {
        fs: FsAccess::ReadOnly(vec![PathBuf::from("/a")]),
        net: NetAccess::OutboundHttp(Some(vec!["example.com".to_owned()])),
        env: EnvAccess::AllowList(vec!["HOME".to_owned()]),
        crypto: false,
        child_process: true,
        worker: false,
        allow_exit: false,
        http_timeout_ms: Some(5_000),
        listen: ListenAccess::None,
    };

    let granted = narrow_manifold(&declared, &ceiling);

    assert_eq!(
        granted.fs,
        FsAccess::ReadOnly(vec![PathBuf::from("/a")]),
        "the narrower access level, over the roots common to both"
    );
    assert_eq!(
        granted.net,
        NetAccess::OutboundHttp(Some(vec!["example.com".to_owned()])),
        "the narrower net kind, over the hosts common to both"
    );
    assert_eq!(granted.env, EnvAccess::AllowList(vec!["HOME".to_owned()]));
    assert!(!granted.crypto, "crypto requires both sides to grant it");
    assert!(granted.child_process, "both sides grant child_process");
    assert!(!granted.worker, "worker access is never granted to plugins");
    assert!(!granted.allow_exit, "allow_exit requires both sides");
    assert_eq!(granted.http_timeout_ms, Some(5_000), "the tighter cap wins");
}

#[test]
fn narrow_manifold_never_widens_past_what_the_plugin_declared() {
    let declared = Manifold {
        fs: FsAccess::ReadOnly(vec![PathBuf::from("/a")]),
        ..Manifold::sealed()
    };
    let wider = Manifold {
        fs: FsAccess::ReadWrite(vec![PathBuf::from("/a"), PathBuf::from("/b")]),
        ..Manifold::open()
    };
    let granted = narrow_manifold(&declared, &wider);
    assert_eq!(
        granted.fs,
        FsAccess::ReadOnly(vec![PathBuf::from("/a")]),
        "a wider ceiling must never widen the plugin's own declared grant"
    );
    assert!(!granted.crypto, "the plugin never declared crypto");
    assert_eq!(
        narrow_manifold(&declared, &Manifold::open()).fs,
        FsAccess::None,
        "an empty-vec FsAccess ceiling is never a wildcard"
    );
}

#[test]
fn narrow_manifold_with_no_declared_manifold_grants_nothing() {
    assert_eq!(
        narrow_manifold(&Manifold::sealed(), &Manifold::open()),
        Manifold::sealed()
    );
}

#[test]
fn narrow_manifold_always_forces_listen_to_none() {
    let mut declared = Manifold::open();
    declared.listen = ListenAccess::Any;
    let mut ceiling = Manifold::open();
    ceiling.listen = ListenAccess::Any;
    assert_eq!(
        narrow_manifold(&declared, &ceiling).listen,
        ListenAccess::None,
        "a plugin is called, never a server, whatever either side asked for"
    );
}

#[test]
fn narrow_manifold_always_forces_worker_to_false() {
    let mut declared = Manifold::open();
    declared.worker = true;
    let mut ceiling = Manifold::open();
    ceiling.worker = true;
    assert!(
        !narrow_manifold(&declared, &ceiling).worker,
        "worker threads are never granted to plugins, whatever either side asked for"
    );
    assert!(
        !crate::plugin::authority::manifold_within(&declared, &ceiling),
        "a request asking for worker access is rejected as outside the granted manifold"
    );
}

#[test]
fn a_plugin_call_gets_one_attempt_unless_configured() {
    assert_eq!(crate::plugin::attempts_allowed(None), 1);
    assert_eq!(crate::plugin::attempts_allowed(Some(0)), 1);
    assert_eq!(crate::plugin::attempts_allowed(Some(4)), 4);
}

#[test]
fn retry_backoff_doubles_and_is_capped() {
    use std::time::Duration;
    assert_eq!(crate::plugin::retry_backoff(0), Duration::from_secs(1));
    assert_eq!(crate::plugin::retry_backoff(1), Duration::from_secs(1));
    assert_eq!(crate::plugin::retry_backoff(2), Duration::from_secs(2));
    assert_eq!(crate::plugin::retry_backoff(4), Duration::from_secs(8));
    assert_eq!(crate::plugin::retry_backoff(40), Duration::from_secs(60));
}

#[test]
fn tool_instructions_live_beside_the_plugin_and_stay_small_text() {
    let mut plugin: PackPlugin = serde_json::from_value(serde_json::json!({
        "name": "lint", "description": "Lints", "artifact": "plugins/lint.afb",
        "language": "rust", "input_schema": {"type": "object"},
        "instructions": "plugins/lint/TOOL.md",
    }))
    .unwrap();
    plugin.validate().unwrap();
    plugin.instructions = Some("plugins/other/TOOL.md".into());
    assert!(plugin.validate().is_err(), "another plugin's instructions");
    plugin.instructions = Some("plugins/lint/README.md".into());
    assert!(plugin.validate().is_err(), "not a TOOL.md");

    assert_eq!(
        crate::pack::tool_instructions("lint", b"# lint\nUse it.").unwrap(),
        "# lint\nUse it."
    );
    assert!(crate::pack::tool_instructions("lint", &[0xff, 0xfe]).is_err());
    let oversized = vec![b'a'; crate::pack::MAX_TOOL_INSTRUCTIONS_BYTES + 1];
    assert!(crate::pack::tool_instructions("lint", &oversized).is_err());
}

#[cfg(test)]
fn limit_axis(limits: &mut crate::pack::PluginLimits, axis: usize) -> &mut Option<u32> {
    match axis {
        0 => &mut limits.memory_mib,
        1 => &mut limits.wall_clock_secs,
        2 => &mut limits.max_output_mib,
        _ => &mut limits.max_rounds,
    }
}

#[test]
fn limit_consent_follows_the_lean_model() {
    gents_lean_vocab::families::plugin_resources_limit_consent::replay(|i| {
        let axes: Vec<bool> = (0..4)
            .map(|axis| {
                let mut requested = crate::pack::PluginLimits::default();
                let mut previous = crate::pack::PluginLimits::default();
                *limit_axis(&mut requested, axis) = Some(i.requested as u32);
                *limit_axis(&mut previous, axis) = Some(i.previous as u32);
                authority::limits_consented(Some(&requested), Some(&previous), i.consent)
            })
            .collect();
        assert!(axes.iter().all(|consented| *consented == axes[0]), "{i:?}");
        axes[0]
    });
}

#[test]
fn limit_budget_follows_the_lean_model() {
    gents_lean_vocab::families::plugin_resources_limit_budget::replay(|i| {
        let requested = i.requested as u32;
        let mut budget = PluginBudget::default();
        let mut limits = crate::pack::PluginLimits::default();
        match i.ceiling {
            4096 => {
                budget.memory_bytes = i.baseline * 1024 * 1024;
                limits.memory_mib = Some(requested);
            }
            900 => {
                budget.wall_clock = std::time::Duration::from_secs(i.baseline);
                limits.wall_clock_secs = Some(requested);
            }
            4 => {
                budget.max_output_bytes = i.baseline as usize * 1024 * 1024;
                limits.max_output_mib = Some(requested);
            }
            256 => {
                budget.max_rounds = i.baseline as u32;
                limits.max_rounds = Some(requested);
            }
            _ => panic!("unknown resource case: {i:?}"),
        }
        let effective = budget.with_declared_limits(&limits);
        match i.ceiling {
            4096 => effective.memory_bytes / (1024 * 1024),
            900 => effective.wall_clock.as_secs(),
            4 => effective.max_output_bytes as u64 / (1024 * 1024),
            _ => u64::from(effective.max_rounds),
        }
    });
}

#[cfg(all(test, unix))]
fn path_open_probe(path: &str, create: bool) -> String {
    let flags = if create { 1 } else { 0 };
    let rights = if create { 64 } else { 2 };
    format!(
        r#"(module
      (import "wasi_snapshot_preview1" "path_open" (func $open (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
      (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
      (memory (export "memory") 1)
      (data (i32.const 32) "{path}")
      (data (i32.const 128) "true ")
      (data (i32.const 144) "false")
      (func (export "_start") (local $denied i32)
        (local.set $denied (call $open (i32.const 3) (i32.const 1) (i32.const 32) (i32.const {length}) (i32.const {flags}) (i64.const {rights}) (i64.const 0) (i32.const 0) (i32.const 200)))
        (i32.store (i32.const 256) (select (i32.const 128) (i32.const 144) (local.get $denied)))
        (i32.store (i32.const 260) (i32.const 5))
        (drop (call $write (i32.const 1) (i32.const 256) (i32.const 1) (i32.const 264)))))"#,
        length = path.len()
    )
}

#[test]
#[cfg(unix)]
fn bound_guest_can_read_inside_but_cannot_write_or_follow_a_symlink_out() {
    let root = tempfile::tempdir().unwrap();
    let inside = root.path().join("inside");
    std::fs::create_dir(&inside).unwrap();
    std::fs::write(inside.join("safe.txt"), b"safe").unwrap();
    std::fs::write(root.path().join("outside.txt"), b"private").unwrap();
    std::os::unix::fs::symlink(root.path().join("outside.txt"), inside.join("escape.txt")).unwrap();
    let bound = BoundDir::new(&inside, None).unwrap();
    for (path, create, denied) in [
        ("safe.txt", false, false),
        ("created.txt", true, true),
        ("escape.txt", false, true),
    ] {
        let (mut plugin, afb) =
            build_plugin_pack("containment", &path_open_probe(path, create), None);
        plugin.bind_dir = Some(crate::pack::PluginDirBinding {
            input_field: "root".into(),
            description: "test root".into(),
            access: crate::pack::BindAccess::Read,
            write_fields: Vec::new(),
            original_field: None,
        });
        let runner = PluginRunner::compile(&afb, &plugin).unwrap();
        let result = runner
            .call_bound(&serde_json::json!({}), &PluginBudget::default(), &bound)
            .unwrap();
        assert_eq!(result.verdict, PluginVerdict::Success, "{path}: {result:?}");
        assert_eq!(result.output, serde_json::json!(denied), "{path}");
    }
    assert!(!inside.join("created.txt").exists());
}

// ---- the `gents::run_script` host import -----------------------------------

#[cfg(test)]
fn importing_plugin(declares: bool) -> PackPlugin {
    PackPlugin {
        name: "plugin".into(),
        description: "runs the call's script through the host".into(),
        artifact: PLUGIN_ARTIFACT.into(),
        language: "rust".into(),
        input_schema: serde_json::json!({"type": "object", "properties": {"script": {"type": "string"}}}),
        job: gents_protocol::job::PluginJobDeclaration(true),
        host_imports: if declares {
            vec![crate::pack::HostImport::RunScript]
        } else {
            Vec::new()
        },
        ..PackPlugin::default()
    }
}

#[cfg(test)]
fn importing_runner(declares: bool) -> Result<PluginRunner> {
    PluginRunner::compile(
        &build_plugin_afb(IMPORTING_WAT),
        &importing_plugin(declares),
    )
}

#[test]
fn a_declaring_plugin_gets_the_scripts_output_through_the_import() {
    let runner = importing_runner(true).expect("compiles");
    let arguments =
        serde_json::json!({"pin": null, "script": "module.exports = (i) => ({result: {n: 1}})"});
    let outcome = runner
        .call(&arguments, &PluginBudget::default())
        .expect("call runs");
    assert_eq!(
        outcome.verdict,
        PluginVerdict::Success,
        "{}",
        outcome.diagnostics
    );
    assert_eq!(outcome.output, serde_json::json!({"result": {"n": 1}}));
}

#[test]
fn a_call_without_a_script_gets_no_script_from_the_import() {
    let runner = importing_runner(true).expect("compiles");
    let outcome = runner
        .call(&serde_json::json!({"pin": null}), &PluginBudget::default())
        .expect("call runs");
    assert_eq!(outcome.verdict, PluginVerdict::Failed);
    assert!(
        outcome.diagnostics.contains("no script"),
        "{}",
        outcome.diagnostics
    );
}

#[test]
fn an_engine_failure_keeps_its_verdict_and_message() {
    let runner = importing_runner(true).expect("compiles");
    let broken = runner
        .call(
            &serde_json::json!({"pin": null, "script": "module.exports = (i) => {"}),
            &PluginBudget::default(),
        )
        .expect("call runs");
    assert_eq!(broken.verdict, PluginVerdict::Failed);
    assert!(
        broken
            .diagnostics
            .starts_with("the script does not compile:"),
        "{}",
        broken.diagnostics
    );
    assert!(
        !broken.diagnostics.contains("plugin exited with code"),
        "{}",
        broken.diagnostics
    );
    let looping = runner
        .call(
            &serde_json::json!({"pin": null, "script": "module.exports = (i) => { for (;;) {} }"}),
            &PluginBudget {
                wall_clock: std::time::Duration::from_millis(300),
                ..PluginBudget::default()
            },
        )
        .expect("call runs");
    assert!(
        matches!(
            looping.verdict,
            PluginVerdict::Timeout | PluginVerdict::OutOfFuel
        ),
        "{:?} {}",
        looping.verdict,
        looping.diagnostics
    );
}

#[test]
fn an_undeclared_plugin_that_imports_run_script_does_not_start() {
    let runner = importing_runner(false).expect("compiles: the import is checked at run time");
    let error = runner
        .call(
            &serde_json::json!({"pin": null, "script": "module.exports = (i) => i"}),
            &PluginBudget::default(),
        )
        .expect_err("an undeclared import is refused");
    let text = format!("{error:#}");
    assert!(
        text.contains("gents::run_script") || text.contains("run_script"),
        "{text}"
    );
}

/// Calls `run_script` once with its stdin, then again with an invalid pointer,
/// and writes whatever `read_result` returns after the second call.
#[cfg(test)]
const TWICE_WAT: &str = r#"(module
  (import "wasi_snapshot_preview1" "fd_read" (func $fd_read (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_write" (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (import "gents" "run_script" (func $run_script (param i32 i32) (result i32)))
  (import "gents" "read_result" (func $read_result (param i32 i32) (result i32)))
  (memory (export "memory") 4)
  (func (export "_start")
    (local $m i32)
    (i32.store (i32.const 1024) (i32.const 65536))
    (i32.store (i32.const 1028) (i32.const 65536))
    (drop (call $fd_read (i32.const 0) (i32.const 1024) (i32.const 1) (i32.const 1040)))
    (drop (call $run_script (i32.const 65536) (i32.load (i32.const 1040))))
    (drop (call $run_script (i32.const -1) (i32.const 1)))
    (local.set $m (call $read_result (i32.const 131072) (i32.const 65536)))
    (i32.store (i32.const 1032) (i32.const 131072))
    (i32.store (i32.const 1036) (local.get $m))
    (drop (call $fd_write (i32.const 1) (i32.const 1032) (i32.const 1) (i32.const 1048)))))
"#;

#[test]
fn a_failed_second_run_script_call_does_not_hand_back_the_first_answer() {
    let runner = PluginRunner::compile(&build_plugin_afb(TWICE_WAT), &importing_plugin(true))
        .expect("compiles");
    let outcome = runner
        .call(
            &serde_json::json!({"pin": null, "script": "module.exports = (i) => ({result: {n: 1}})"}),
            &PluginBudget::default(),
        )
        .expect("call runs");
    // The guest wrote the bytes stored after the failed call: a message, not the
    // first call's JSON answer.
    assert_ne!(outcome.output, serde_json::json!({"result": {"n": 1}}));
    assert_eq!(
        outcome.verdict,
        PluginVerdict::BadOutput,
        "{}",
        outcome.diagnostics
    );
}

#[test]
fn empty_fs_access_is_refused_by_plugin_validation_and_gents_home_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(".gents");
    std::fs::create_dir_all(home.join("nested")).unwrap();
    for fs in [
        afterburner_core::manifold::FsAccess::ReadOnly(vec![]),
        afterburner_core::manifold::FsAccess::ReadWrite(vec![]),
    ] {
        let mut decl = importing_plugin(false);
        let mut manifold = Manifold::sealed();
        manifold.fs = fs;
        decl.manifold = Some(serde_json::to_value(&manifold).unwrap());
        let err = decl.validate().unwrap_err();
        assert!(
            err.to_string().contains("no roots"),
            "unexpected error: {err:#}"
        );
    }
    let mut home_manifold = Manifold::sealed();
    home_manifold.fs = afterburner_core::manifold::FsAccess::ReadOnly(vec![home.join("nested")]);
    let err = check_fs_roots_outside_home(&home_manifold, &home).unwrap_err();
    assert!(err.to_string().contains("gents home"), "{err:#}");
    let outside = dir.path().join("workspace");
    std::fs::create_dir_all(&outside).unwrap();
    let mut ok_manifold = Manifold::sealed();
    ok_manifold.fs = afterburner_core::manifold::FsAccess::ReadOnly(vec![outside]);
    check_fs_roots_outside_home(&ok_manifold, &home).unwrap();
}

#[test]
fn failure_summary_uses_accurate_prefix_per_verdict() {
    let outcome = |verdict: PluginVerdict, diagnostics: &str| PluginOutcome {
        verdict,
        output: serde_json::Value::Null,
        diagnostics: diagnostics.to_owned(),
        fuel_used: 0,
        wall_ms: 0,
    };
    assert_eq!(
        outcome(PluginVerdict::Success, "").failure_summary("gents/script"),
        None
    );
    assert_eq!(
        outcome(PluginVerdict::Failed, "TypeError: boom")
            .failure_summary("gents/script")
            .as_deref(),
        Some("plugin gents/script failed: TypeError: boom")
    );
    assert_eq!(
        outcome(PluginVerdict::Timeout, "5s limit")
            .failure_summary("gents/script")
            .as_deref(),
        Some("plugin gents/script timed out: 5s limit")
    );
    assert_eq!(
        outcome(PluginVerdict::OutOfFuel, "exhausted")
            .failure_summary("gents/script")
            .as_deref(),
        Some("plugin gents/script ran out of fuel: exhausted")
    );
    assert_eq!(
        outcome(PluginVerdict::OutOfMemory, "64 MiB")
            .failure_summary("gents/script")
            .as_deref(),
        Some("plugin gents/script exceeded memory limit: 64 MiB")
    );
    assert_eq!(
        outcome(PluginVerdict::Refused, "denied")
            .failure_summary("gents/script")
            .as_deref(),
        Some("plugin gents/script was refused: denied")
    );
    assert_eq!(
        outcome(PluginVerdict::BadOutput, "empty stdout")
            .failure_summary("gents/script")
            .as_deref(),
        Some("plugin gents/script did not return a result: empty stdout")
    );
}
