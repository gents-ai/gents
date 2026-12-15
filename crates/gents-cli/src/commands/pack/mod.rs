pub(crate) use gents_client_ops::pack::{account, build, cache, registry, remove, update, wire};
mod check;
mod edit;
mod export;
mod import;
mod inspect;
mod scaffold;
mod scenario;
mod server;
mod source;
mod test;
use crate::cli::*;
use anyhow::Result;
#[cfg(test)]
pub(crate) use gents_client_ops::pack::scope;
pub(crate) use gents_client_ops::pack::{
    ensure_home_plugins_unreferenced, install, plugin_notification_scope, record_plugin_retirement,
    remove_home_install_with_guard, resolve_scope_owner, warn_on_unrecorded_removal,
};
use serde_json::json;
pub(crate) use source::{resolve_subject_pack, single_slot, single_slot_agent, SubjectPack};

use gents_pack::pack::PackChangeError;

pub(crate) async fn dispatch(command: PackCommand, edge: edge::Edge) -> Result<()> {
    match command {
        PackCommand::List(args) => list(args).await,
        PackCommand::Show(args) => inspect::show(args).await,
        PackCommand::Verify(args) => inspect::verify(args),
        PackCommand::New(args) => scaffold::new(args),
        PackCommand::Init(args) => scaffold::init(args),
        PackCommand::Import(args) => import::import(args).await,
        PackCommand::Add(args) => edit::add(args),
        PackCommand::RemovePart(args) => edit::remove_part(args),
        PackCommand::Fmt(args) => edit::fmt(args),
        PackCommand::Export(args) => export::export(args).await,
        PackCommand::Diff(args) => inspect::diff(args).await,
        PackCommand::Test(args) => test::test(args, edge).await,
        PackCommand::Check(args) => check::check(args).await,
        PackCommand::Install(args) => install(args).await.map_err(PackChangeError::into_anyhow),
        PackCommand::Wire(args) => wire::wire(args).await,
        PackCommand::Approve(args) => wire::approve(args).await,
        PackCommand::Starter(args) => crate::commands::init::default_packs::starter(args).await,
        PackCommand::Remove(args) => remove::remove(args)
            .await
            .map_err(PackChangeError::into_anyhow),
        PackCommand::Outdated(args) => update::outdated(args).await,
        PackCommand::Update(args) => update::update(args)
            .await
            .map_err(PackChangeError::into_anyhow),
        PackCommand::Prune(args) => cache::prune(args).await,
        PackCommand::Scenario(PackScenarioCommand::Run(args)) => scenario::run(args, edge).await,
        PackCommand::Scenario(PackScenarioCommand::Init(args)) => scenario::init_pack(args).await,
        PackCommand::Scenario(PackScenarioCommand::Seed(args)) => scenario::seed(args, edge).await,
        PackCommand::Build(args) => build::dispatch(args),
        PackCommand::Search(args) => registry::search(args).await,
        PackCommand::Info(args) => account::info(args).await,
        PackCommand::Login(args) => account::login(args).await,
        PackCommand::Logout(args) => account::logout(args),
        PackCommand::Whoami(args) => account::whoami(args).await,
        PackCommand::Yank(args) => account::yank(args).await,
        PackCommand::Owner(args) => account::owner(args).await,
        PackCommand::Publish(args) => registry::publish(args).await,
        PackCommand::Fetch(args) => registry::fetch(args).await,
        PackCommand::Plugin { command } => crate::commands::plugin::dispatch(command).await,
        PackCommand::Ux { command } => crate::commands::ux::dispatch(command).await,
    }
}
#[cfg(test)]
pub(crate) mod test_support {
    pub(crate) use gents_client_ops::test_support::{
        build_unbuilt_plugins, copy_tree, every_fixture_dir, fixture_dir, fixture_pack_source,
        initialized_home, local_pack_source,
    };
}

async fn list(args: PackListArgs) -> Result<()> {
    let home = gents_service::home_state::resolve_home_dir(args.home.as_deref());
    crate::print_json(&list_packs(&home)?)
}

fn list_packs(home: &std::path::Path) -> Result<serde_json::Value> {
    let store = gents_pack::pack::store::PackStore::new(home);
    let (records, skipped) = gents_pack::pack::list_home_installs_with_skips(home)?;
    let installed: std::collections::BTreeMap<_, _> = records
        .into_iter()
        .map(|record| (record.coordinate.clone(), record))
        .collect();
    let mut names: std::collections::BTreeMap<_, _> = store.names()?.into_iter().collect();
    for coordinate in installed.keys() {
        names.entry(coordinate.clone()).or_default();
    }
    let mut entries = Vec::new();
    for (coordinate, versions) in names {
        let record = installed.get(&coordinate);
        let listing = gents_pack::pack::store::list_pack_versions(
            &versions,
            record.map(|record| gents_pack::pack::store::StoredName {
                version: record.version.clone(),
                digest: record.digest.clone(),
            }),
        );
        let preferred = versions.first();
        let display = listing.installed.as_ref().or(preferred);
        let archive = display.map(|entry| store.open(&entry.digest)).transpose();
        let (manifest, metadata_error) = match &archive {
            Ok(Some(archive)) => (Some(archive.manifest()), None),
            Ok(None) => (None, None),
            Err(error) => (None, Some(format!("{error:#}"))),
        };
        entries.push(json!({
            "pack": coordinate,
            "versions": versions.iter().map(|entry| &entry.version).collect::<Vec<_>>(),
            "version": listing.installed.as_ref().map(|entry| &entry.version),
            "digest": listing.installed.as_ref().map(|entry| &entry.digest),
            "available_version": preferred.map(|entry| &entry.version),
            "available_digest": preferred.map(|entry| &entry.digest),
            "other_stored_versions": listing.other_stored.iter().map(|entry| json!({"version": entry.version, "digest": entry.digest})).collect::<Vec<_>>(),
            "description": manifest.map(|manifest| &manifest.description),
            "repository": manifest.and_then(|manifest| manifest.metadata.repository.as_ref()),
            "homepage": manifest.and_then(|manifest| manifest.metadata.homepage.as_ref()),
            "inference_slots": manifest.map(|manifest| &manifest.metadata.inference_slots),
            "metadata_error": metadata_error,
            "installed": record.is_some(),
        }));
    }
    let mut output = json!({ "packs": entries });
    if !skipped.is_empty() {
        output["skipped_installs"] = skipped
            .iter()
            .map(|skip| json!({ "path": skip.path.display().to_string(), "reason": skip.reason }))
            .collect();
    }
    Ok(output)
}

#[cfg(test)]
mod tests;
