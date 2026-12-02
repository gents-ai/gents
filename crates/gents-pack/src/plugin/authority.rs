use std::collections::BTreeMap;

use afterburner_core::manifold::{EnvAccess, FsAccess, Manifold, NetAccess};
use anyhow::{Context, Result};

use crate::pack::{PackPlugin, PluginService};

pub fn declared_manifold(plugin: &PackPlugin) -> Result<Manifold> {
    match &plugin.manifold {
        Some(value) => serde_json::from_value(value.clone()).with_context(|| {
            format!(
                "plugin {:?} declares authority that is not valid",
                plugin.name
            )
        }),
        None => Ok(Manifold::sealed()),
    }
}

pub fn resolved_manifold(
    plugin: &PackPlugin,
    variables: &BTreeMap<String, String>,
) -> Result<Manifold> {
    resolved_manifold_with_lookup(plugin, &|name| variables.get(name).cloned())
}

pub fn resolved_manifold_with_lookup(
    plugin: &PackPlugin,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Manifold> {
    let mut declared = declared_manifold(plugin)?;
    declared.net = super::http_calls::resolve_net_access(&declared.net, lookup)?;
    Ok(declared)
}

pub fn plugin_variable_names(plugin: &PackPlugin) -> Vec<String> {
    let mut names = Vec::new();
    let mut push = |name: String| {
        if !names.iter().any(|seen| seen == &name) {
            names.push(name);
        }
    };
    if let Ok(declared) = declared_manifold(plugin) {
        for (_, var) in super::http_calls::net_port_variables(&declared.net) {
            push(var.name);
        }
    }
    if let Some(service) = &plugin.service {
        for arg in service.argv.iter().skip(1) {
            for name in crate::pack::interpolate::referenced_variables(arg) {
                push(name);
            }
        }
    }
    names
}

pub fn inspect_plugin_variables(
    plugin: &PackPlugin,
    environment: &dyn Fn(&str) -> Option<String>,
) -> Result<
    Vec<crate::pack::interpolate::InstallVariableUse>,
    crate::pack::interpolate::UnsetVariables,
> {
    let mut uses = Vec::new();
    let mut missing = Vec::new();
    let mut record = |path: String, text: &str| {
        let seen = std::cell::RefCell::new(BTreeMap::new());
        match crate::pack::interpolate::interpolate_with(text, &|name| {
            seen.borrow_mut()
                .entry(name.to_owned())
                .or_insert_with(|| environment(name))
                .clone()
        }) {
            Ok(resolved) => {
                let variables = seen.into_inner();
                if !variables.is_empty() {
                    uses.push(crate::pack::interpolate::InstallVariableUse {
                        path,
                        variables,
                        resolved,
                    });
                }
            }
            Err(names) => {
                for name in names {
                    if !missing.iter().any(|seen| seen == &name) {
                        missing.push(name);
                    }
                }
            }
        }
    };
    if let Ok(Manifold {
        net: NetAccess::OutboundHttp(Some(hosts)),
        ..
    }) = declared_manifold(plugin)
    {
        for (index, host) in hosts.iter().enumerate() {
            if crate::pack::interpolate::substitutes(host) {
                record(
                    format!("/plugins/{}/manifold/net/OutboundHttp/{index}", plugin.name),
                    host,
                );
            }
        }
    }
    if let Some(service) = &plugin.service {
        for (index, arg) in service.argv.iter().enumerate().skip(1) {
            if crate::pack::interpolate::substitutes(arg) {
                record(
                    format!("/plugins/{}/service/argv/{index}", plugin.name),
                    arg,
                );
            }
        }
    }
    if !missing.is_empty() {
        return Err(crate::pack::interpolate::UnsetVariables { names: missing });
    }
    Ok(uses)
}

pub fn resolve_plugin_variables(
    plugin: &PackPlugin,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<BTreeMap<String, String>> {
    let names = plugin_variable_names(plugin);
    if names.is_empty() {
        return Ok(BTreeMap::new());
    }
    let declared = declared_manifold(plugin)?;
    let net_port_vars: std::collections::BTreeSet<String> =
        super::http_calls::net_port_variables(&declared.net)
            .into_iter()
            .map(|(_, var)| var.name)
            .collect();
    if let Some(service) = &plugin.service {
        for arg in service.argv.iter().skip(1) {
            for name in crate::pack::interpolate::referenced_variables(arg) {
                anyhow::ensure!(
                    net_port_vars.contains(&name),
                    "plugin {:?} service argv references install variable {name:?}, which is not a declared OutboundHttp port variable",
                    plugin.name
                );
            }
        }
    }
    let mut looked_up: BTreeMap<String, Option<String>> = BTreeMap::new();
    for name in &names {
        let value = lookup(name).filter(|value| !value.is_empty());
        looked_up.insert(name.clone(), value);
    }
    let cached = |name: &str| looked_up.get(name).cloned().flatten();
    let (_, resolved) =
        super::http_calls::resolve_net_access_with_bindings(&declared.net, &cached)?;
    if let Some(service) = &plugin.service {
        let _ = resolve_service_argv(service, &resolved)?;
    }
    Ok(resolved)
}

pub fn resolved_authority_description(
    plugin: &PackPlugin,
    variables: &BTreeMap<String, Option<String>>,
) -> Result<Option<(String, Manifold)>> {
    let resolved =
        resolve_plugin_variables(plugin, &|name| variables.get(name).cloned().flatten())?;
    let manifold = resolved_manifold(plugin, &resolved)?;
    Ok(describe_plugin_authority(plugin, &manifold).map(|asks| (asks, manifold)))
}

pub fn resolve_service_argv(
    service: &PluginService,
    variables: &BTreeMap<String, String>,
) -> Result<Vec<String>> {
    resolve_service_argv_with_paths(service, variables, None, None)
}

pub fn resolve_service_argv_with_paths(
    service: &PluginService,
    variables: &BTreeMap<String, String>,
    pack: Option<&str>,
    state: Option<&str>,
) -> Result<Vec<String>> {
    anyhow::ensure!(
        !service.argv.is_empty() && !service.argv[0].is_empty(),
        "plugin service needs a nonempty argv"
    );
    anyhow::ensure!(
        !crate::pack::interpolate::substitutes(&service.argv[0]),
        "plugin service executable argv[0] cannot use install variables"
    );
    let replace_paths = |segment: &str| {
        let out = match pack {
            Some(pack) => segment.replace("{pack}", pack),
            None => segment.to_owned(),
        };
        match state {
            Some(state) => out.replace("{state}", state),
            None => out,
        }
    };
    let mut resolved = Vec::with_capacity(service.argv.len());
    resolved.push(replace_paths(&service.argv[0]));
    let mut missing = Vec::new();
    for arg in service.argv.iter().skip(1) {
        let value = substitute_service_arg(arg, variables, &replace_paths, &mut missing);
        anyhow::ensure!(
            !value.contains('\0'),
            "resolved plugin service argument contains a NUL byte"
        );
        resolved.push(value);
    }
    if !missing.is_empty() {
        return Err(crate::pack::interpolate::UnsetVariables { names: missing }.into());
    }
    Ok(resolved)
}

fn substitute_service_arg(
    input: &str,
    variables: &BTreeMap<String, String>,
    replace_paths: &dyn Fn(&str) -> String,
    missing: &mut Vec<String>,
) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'$' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'$' {
                i += 1;
            }
            out.push_str(&replace_paths(&input[start..i]));
            continue;
        }
        if bytes.get(i + 1) == Some(&b'$') {
            out.push('$');
            i += 2;
            continue;
        }
        if bytes.get(i + 1) != Some(&b'{') {
            out.push('$');
            i += 1;
            continue;
        }
        let Some(close) = input[i + 2..].find('}').map(|offset| i + 2 + offset) else {
            out.push_str(&replace_paths(&input[i..]));
            break;
        };
        match crate::pack::interpolate::interpolate_with(&input[i..=close], &|name| {
            variables.get(name).cloned()
        }) {
            Ok(value) => out.push_str(&value),
            Err(names) => {
                for name in names {
                    if !missing.iter().any(|seen| seen == &name) {
                        missing.push(name);
                    }
                }
            }
        }
        i = close + 1;
    }
    out
}

/// This is declared scope; effective access is still decided by the installed grant.
pub fn declared_environment(manifold: &Manifold) -> serde_json::Value {
    match &manifold.env {
        EnvAccess::None => serde_json::json!({"scope": "none"}),
        EnvAccess::AllowList(keys) => serde_json::json!({"scope": "allow_list", "names": keys}),
        EnvAccess::Full => serde_json::json!({"scope": "full"}),
    }
}

pub fn manifold_within(requested: &Manifold, granted: &Manifold) -> bool {
    super::narrow_manifold(requested, granted) == *requested
}

pub fn describe_manifold(manifold: &Manifold) -> Option<String> {
    let mut parts = Vec::new();
    match &manifold.fs {
        FsAccess::None => {}
        FsAccess::ReadOnly(paths) => parts.push(format!("read {}", paths_list(paths))),
        FsAccess::ReadWrite(paths) => parts.push(format!("read and write {}", paths_list(paths))),
    }
    match &manifold.net {
        NetAccess::None => {}
        NetAccess::OutboundHttp(None) => parts.push("HTTP to any host".to_owned()),
        NetAccess::OutboundHttp(Some(hosts)) => parts.push(format!("HTTP to {}", hosts.join(", "))),
        NetAccess::OutboundFull(None) => parts.push("network access to any host".to_owned()),
        NetAccess::OutboundFull(Some(hosts)) => {
            parts.push(format!("network access to {}", hosts.join(", ")))
        }
    }
    match &manifold.env {
        EnvAccess::None => {}
        EnvAccess::AllowList(keys) => parts.push(format!("environment {}", keys.join(", "))),
        EnvAccess::Full => parts.push("the whole environment".to_owned()),
    }
    if manifold.child_process {
        parts.push("subprocesses".to_owned());
    }
    if manifold.crypto {
        parts.push("cryptography".to_owned());
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

pub fn describe_plugin_authority(plugin: &PackPlugin, manifold: &Manifold) -> Option<String> {
    let mut parts: Vec<String> = describe_manifold(manifold).into_iter().collect();
    if plugin.service.is_some() {
        parts.push("runs a pack-owned native service with this OS user’s authority".to_owned());
    }
    if let Some(binding) = &plugin.bind_dir {
        parts.push(
            match binding.access {
                crate::pack::BindAccess::Read => "reads one directory its caller binds, per call",
                crate::pack::BindAccess::ReadWrite => {
                    "reads and writes one directory its caller binds, per call"
                }
            }
            .to_owned(),
        );
    }
    if let Some(limits) = &plugin.limits {
        if let Some(description) = describe_limits(limits) {
            parts.push(description);
        }
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

fn describe_limits(limits: &crate::pack::PluginLimits) -> Option<String> {
    let mut bits = Vec::new();
    if let Some(memory_mib) = limits.memory_mib {
        bits.push(format!("{memory_mib} MiB memory"));
    }
    if let Some(wall_clock_secs) = limits.wall_clock_secs {
        bits.push(format!("{wall_clock_secs}s wall clock"));
    }
    if let Some(max_output_mib) = limits.max_output_mib {
        bits.push(format!("{max_output_mib} MiB output"));
    }
    if let Some(max_rounds) = limits.max_rounds {
        bits.push(format!("{max_rounds} request rounds"));
    }
    (!bits.is_empty()).then(|| format!("up to {}", bits.join(", ")))
}

fn paths_list(paths: &[std::path::PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Debug, thiserror::Error)]
pub enum GrantError {
    #[error("plugin {plugin} asks for {asks}; install it with --grant-authority to allow that")]
    Ungranted { plugin: String, asks: String },
    #[error(fmt = gents_protocol::error_chain::held)]
    Other(#[from] anyhow::Error),
}

pub fn grant_for(
    plugin: &PackPlugin,
    previous: Option<&Manifold>,
    consent: bool,
) -> Result<Manifold, GrantError> {
    grant_for_with_variables(plugin, &BTreeMap::new(), previous, consent)
}

pub fn grant_for_with_variables(
    plugin: &PackPlugin,
    variables: &BTreeMap<String, String>,
    previous: Option<&Manifold>,
    consent: bool,
) -> Result<Manifold, GrantError> {
    let declared = resolved_manifold(plugin, variables)?;
    let Some(asks) = describe_manifold(&declared) else {
        return Ok(Manifold::sealed());
    };
    if previous.is_some_and(|previous| manifold_within(&declared, previous)) || consent {
        return Ok(declared);
    }
    Err(GrantError::Ungranted {
        plugin: plugin.name.clone(),
        asks,
    })
}

pub fn limits_consented(
    requested: Option<&crate::pack::PluginLimits>,
    previous: Option<&crate::pack::PluginLimits>,
    consent: bool,
) -> bool {
    let empty = crate::pack::PluginLimits::default();
    let requested = requested.unwrap_or(&empty);
    let previous = previous.unwrap_or(&empty);
    consent
        || (requested.memory_mib.unwrap_or(0) <= previous.memory_mib.unwrap_or(0)
            && requested.wall_clock_secs.unwrap_or(0) <= previous.wall_clock_secs.unwrap_or(0)
            && requested.max_output_mib.unwrap_or(0) <= previous.max_output_mib.unwrap_or(0)
            && requested.max_rounds.unwrap_or(0) <= previous.max_rounds.unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_environment_identifies_runtime_scope_without_reading_values() {
        let mut manifold = Manifold::sealed();
        assert_eq!(
            declared_environment(&manifold),
            serde_json::json!({"scope": "none"})
        );
        manifold.env = EnvAccess::AllowList(vec!["SERVICE_HOST".to_owned()]);
        assert_eq!(
            declared_environment(&manifold),
            serde_json::json!({
                "scope": "allow_list", "names": ["SERVICE_HOST"]
            })
        );
        manifold.env = EnvAccess::Full;
        assert_eq!(
            declared_environment(&manifold),
            serde_json::json!({"scope": "full"})
        );
    }

    fn plugin(manifold: Option<serde_json::Value>) -> PackPlugin {
        serde_json::from_value(serde_json::json!({
            "name": "fetcher",
            "description": "Fetches",
            "artifact": "plugins/fetcher.afb",
            "language": "rust",
            "input_schema": {"type": "object"},
            "manifold": manifold,
        }))
        .unwrap()
    }

    #[test]
    fn a_sealed_plugin_needs_no_consent() {
        assert_eq!(
            grant_for(&plugin(None), None, false).unwrap(),
            Manifold::sealed()
        );
    }

    #[test]
    fn authority_needs_consent_once_and_again_when_it_grows() {
        let net = serde_json::json!({"fs": "None", "net": {"OutboundHttp": ["api.example.com"]}, "env": "None", "crypto": false, "child_process": false});
        let error = grant_for(&plugin(Some(net.clone())), None, false).unwrap_err();
        assert!(
            format!("{error:#}").contains("HTTP to api.example.com"),
            "{error:#}"
        );
        let granted = grant_for(&plugin(Some(net.clone())), None, true).unwrap();
        assert_eq!(
            grant_for(&plugin(Some(net)), Some(&granted), false).unwrap(),
            granted
        );
        let more = serde_json::json!({"fs": "None", "net": {"OutboundHttp": null}, "env": "None", "crypto": false, "child_process": false});
        assert!(grant_for(&plugin(Some(more)), Some(&granted), false).is_err());
    }

    #[test]
    fn an_ungranted_plugin_is_a_typed_refusal() {
        let net = serde_json::json!({"fs": "None", "net": {"OutboundHttp": ["api.example.com"]}, "env": "None", "crypto": false, "child_process": false});
        let plugin = plugin(Some(net));
        let error = grant_for(&plugin, None, false).unwrap_err();
        let GrantError::Ungranted { plugin: name, asks } = &error else {
            panic!("{error:#}")
        };
        assert_eq!(name, &plugin.name);
        assert!(asks.contains("HTTP to api.example.com"), "{asks}");
        assert_eq!(
            error.to_string(),
            format!(
                "plugin {} asks for {asks}; install it with --grant-authority to allow that",
                plugin.name
            )
        );
    }

    #[test]
    fn a_plugin_asking_for_nothing_has_no_authority_to_describe() {
        assert_eq!(
            describe_plugin_authority(&plugin(None), &Manifold::sealed()),
            None
        );
    }

    #[test]
    fn bind_dir_and_limits_are_named_even_with_a_sealed_manifold() {
        let mut declaration = plugin(None);
        declaration.bind_dir = Some(crate::pack::PluginDirBinding {
            input_field: "root".to_owned(),
            original_field: None,
            description: "The directory to scan".to_owned(),
            access: Default::default(),
            write_fields: Vec::new(),
        });
        declaration.limits = Some(crate::pack::PluginLimits {
            memory_mib: Some(512),
            wall_clock_secs: Some(300),
            max_output_mib: Some(4),
            max_rounds: None,
        });
        let description =
            describe_plugin_authority(&declaration, &Manifold::sealed()).expect("must describe");
        assert!(description.contains("reads one directory its caller binds, per call"));
        assert!(description.contains("512 MiB memory"));
        assert!(description.contains("300s wall clock"));
        assert!(description.contains("4 MiB output"));
    }

    #[test]
    fn manifold_authority_and_bind_dir_both_appear_together() {
        let mut declaration = plugin(None);
        declaration.bind_dir = Some(crate::pack::PluginDirBinding {
            input_field: "root".to_owned(),
            original_field: None,
            description: "scan target".to_owned(),
            access: Default::default(),
            write_fields: Vec::new(),
        });
        let manifold = Manifold {
            net: NetAccess::OutboundHttp(None),
            ..Manifold::sealed()
        };
        let description =
            describe_plugin_authority(&declaration, &manifold).expect("must describe");
        assert!(description.contains("HTTP to any host"));
        assert!(description.contains("reads one directory its caller binds, per call"));
    }

    #[test]
    fn port_variable_grants_resolve_defaults_and_require_fresh_consent_on_port_change() {
        let mut declaration = plugin(Some(serde_json::json!({
            "fs": "None",
            "net": {"OutboundHttp": ["http://127.0.0.1:${GENTS_BROWSER_WORKER_PORT:-18765}"]},
            "env": "None",
            "crypto": false,
            "child_process": true
        })));
        declaration.service = Some(PluginService {
            argv: vec![
                "uv".into(),
                "run".into(),
                "--port".into(),
                "${GENTS_BROWSER_WORKER_PORT:-18765}".into(),
            ],
            startup_timeout_secs: 60,
            optional: true,
            skip_when: Default::default(),
        });

        let default_vars = resolve_plugin_variables(&declaration, &|_| None).unwrap();
        assert_eq!(
            default_vars
                .get("GENTS_BROWSER_WORKER_PORT")
                .map(String::as_str),
            Some("18765")
        );
        let default_granted =
            grant_for_with_variables(&declaration, &default_vars, None, true).unwrap();
        assert_eq!(
            default_granted.net,
            NetAccess::OutboundHttp(Some(vec!["http://127.0.0.1:18765".into()]))
        );
        assert_eq!(
            resolve_service_argv(declaration.service.as_ref().unwrap(), &default_vars).unwrap(),
            vec!["uv", "run", "--port", "18765"]
        );

        assert_eq!(
            grant_for_with_variables(&declaration, &default_vars, Some(&default_granted), false)
                .unwrap(),
            default_granted
        );

        let custom_vars = resolve_plugin_variables(&declaration, &|name| {
            (name == "GENTS_BROWSER_WORKER_PORT").then(|| "19442".into())
        })
        .unwrap();
        assert_eq!(
            custom_vars
                .get("GENTS_BROWSER_WORKER_PORT")
                .map(String::as_str),
            Some("19442")
        );
        let refused =
            grant_for_with_variables(&declaration, &custom_vars, Some(&default_granted), false)
                .unwrap_err();
        assert!(
            refused.to_string().contains("http://127.0.0.1:19442"),
            "{refused}"
        );
        let custom_granted =
            grant_for_with_variables(&declaration, &custom_vars, Some(&default_granted), true)
                .unwrap();
        assert_eq!(
            custom_granted.net,
            NetAccess::OutboundHttp(Some(vec!["http://127.0.0.1:19442".into()]))
        );
        assert_eq!(
            resolve_service_argv(declaration.service.as_ref().unwrap(), &custom_vars).unwrap(),
            vec!["uv", "run", "--port", "19442"]
        );
    }

    #[test]
    fn service_argv_rejects_variables_not_declared_as_outbound_http_ports_and_avoids_double_expansion(
    ) {
        let mut undeclared = plugin(Some(serde_json::json!({
            "fs": "None",
            "net": {"OutboundHttp": ["http://127.0.0.1:18765"]},
            "env": "None",
            "crypto": false,
            "child_process": true
        })));
        undeclared.service = Some(PluginService {
            argv: vec![
                "uv".into(),
                "--secret".into(),
                "${API_KEY:-fallback}".into(),
            ],
            startup_timeout_secs: 60,
            optional: true,
            skip_when: Default::default(),
        });
        let validate_err = undeclared.validate().unwrap_err().to_string();
        assert!(
            validate_err.contains("not a declared OutboundHttp port variable"),
            "{validate_err}"
        );
        let resolve_err = resolve_plugin_variables(&undeclared, &|_| Some("leaked".into()))
            .unwrap_err()
            .to_string();
        assert!(
            resolve_err.contains("not a declared OutboundHttp port variable"),
            "{resolve_err}"
        );

        let service = PluginService {
            argv: vec![
                "uv".into(),
                "{pack}/worker".into(),
                "{state}/worker".into(),
                "${PORT:-18765}".into(),
            ],
            startup_timeout_secs: 60,
            optional: true,
            skip_when: Default::default(),
        };
        let vars = BTreeMap::from([("PORT".into(), "{pack}".into())]);
        let argv = resolve_service_argv_with_paths(
            &service,
            &vars,
            Some("/tmp/${PORT}/pack"),
            Some("/tmp/${PORT}/state"),
        )
        .unwrap();
        assert_eq!(
            argv,
            vec![
                "uv",
                "/tmp/${PORT}/pack/worker",
                "/tmp/${PORT}/state/worker",
                "{pack}",
            ]
        );
    }
}
