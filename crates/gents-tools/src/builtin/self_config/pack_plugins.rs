use super::*;
use gents_session::session::output_render::ordered;

impl PackInstaller {
    pub async fn plugins_pack(
        &self,
        operation: &str,
        args: &PackChangeInput,
        distribution: &Distribution,
        commit: bool,
        move_pin_tools: &[String],
    ) -> Result<String> {
        let mut guards = node_packs::PublicationGuards::default();
        if commit && !move_pin_tools.is_empty() {
            let access = self.core.access()?;
            guards.pins = gents_pack::pack::prepare_archive_for_home(
                &access,
                self.core.node_did(),
                distribution.archive(),
                self.home(),
                move_pin_tools,
            )
            .await?;
        }
        self.plugins_pack_guarded(operation, args, distribution, commit, guards)
            .await
            .map_err(|error| error.into_change_error().into_anyhow())
    }

    /// Installs or previews a plugins/assets pack under `guards`, which the
    /// publication's own transaction checks before it writes.
    pub(super) async fn plugins_pack_guarded(
        &self,
        operation: &str,
        args: &PackChangeInput,
        distribution: &Distribution,
        commit: bool,
        guards: node_packs::PublicationGuards,
    ) -> Result<String, node_packs::InstallError> {
        let access = self.core.access()?;
        let packs = self.packs(&access);
        let node_binding = self.core.refresh_node_binding().await?;
        let manifest = distribution.manifest();
        let plan = packs
            .plan_plugins(operation, args, distribution, node_binding.as_ref())
            .await?;
        let ready = plan.blockers.is_empty() && plan.missing_slots.is_empty();
        if !commit {
            let pin_conflicts = self.pin_conflicts(distribution).await?;
            let (conflict_rows, conflict_tools) =
                pack_installer::pin_conflict_summary(&pin_conflicts);
            return Ok(ordered! {
                "committed": false,
                "ready": ready,
                "operation": operation,
                "apply_with": ready.then(|| pack_installer::pack_apply_call(
                    operation,
                    &distribution.pinned_spec(&args.package),
                    distribution.digest(),
                    args,
                    None,
                    &conflict_tools,
                )),
                "operator_action": (!plan.blockers.is_empty()).then_some("Resolve installation_blockers through their existing owners. Plugin authority or increased limits require operator approval of this exact artifact through the plugin grant owner; model input cannot grant it. Repeat this pinned preview after approval."),
                "installation_blockers": plan.blockers,
                "pin_conflicts": (!conflict_rows.is_empty()).then_some(&conflict_rows),
                "missing_inference_slots": plan.missing_slots,
                "installed": plan.installed,
                "would_grant": plan.authority,
                "manifest": manifest,
                "artifact_digest": distribution.digest(),
                "inference": plan.inference,
            }.pretty()?);
        }
        if !ready {
            return Err(anyhow!("plugin installation blocked; call [\"pack\",\"preview\",{operation:?},{:?}] and resolve its operator approval or inference blockers", distribution.pinned_spec(&args.package)).into());
        }
        let inference = packs
            .bound_inference(manifest, &args.inference_slots, node_binding.as_ref())
            .await?;
        self.fence_bindings(&inference.bindings).await?;
        let installed = packs
            .install_plugins_moving_pins(
                distribution,
                &inference.bindings,
                self.core.identity().ok(),
                node_binding,
                &gents_inference::resolved::ProviderProfilePolicy,
                guards,
            )
            .await?;
        let discovery = installed
            .plugins
            .iter()
            .map(|plugin| json!({"argv": ["plugin", "get", format!("{}/{}", plugin.namespace, plugin.name)]}))
            .collect::<Vec<_>>();
        let (next_call, guidance) = plugins_pack_install_next_step(
            &installed.record.coordinate,
            !installed.plugins.is_empty(),
        );
        Ok(ordered! {
            "committed": true,
            "installed": installed.record,
            "next_call": next_call,
            "next_calls": discovery,
            "guidance": guidance,
            "granted_authority": plan.authority,
            "plugins": installed.plugins,
            "artifact_digest": distribution.digest(),
        }
        .pretty()?)
    }
}

fn plugins_pack_install_next_step(coordinate: &str, has_plugins: bool) -> (Value, String) {
    if !has_plugins {
        return (
            json!(null),
            "The pack's assets and pages are installed; a page appears in ux list.".to_owned(),
        );
    }
    (
        json!({"argv": ["pack", "preview", "wire", coordinate]}),
        format!(
            "Installed is not selected: pack wire {coordinate} selects its plugins (and any reviewed job block, agent targets and skills) on your Tools in one call and rebinds your tool surface for your next top-level tool call (not later lines inside the same script call); return from the script and call the tool next without ending your reply. Run next_call to preview or [\"pack\",\"wire\",{coordinate:?}] to select them."
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugins_pack_install_steers_to_pack_wire() {
        let (next_call, guidance) = plugins_pack_install_next_step("acme/demo", true);
        assert_eq!(
            next_call,
            json!({"argv": ["pack", "preview", "wire", "acme/demo"]})
        );
        assert!(
            guidance.contains("Installed is not selected: pack wire acme/demo")
                && guidance.contains(r#"["pack","wire","acme/demo"]"#)
                && !guidance.contains("Tools.integrations.plugins"),
            "{guidance}"
        );
    }

    #[test]
    fn assets_only_pack_install_omits_pack_wire_next_call() {
        let (next_call, guidance) = plugins_pack_install_next_step("acme/pages", false);
        assert_eq!(next_call, json!(null));
        assert!(guidance.contains("ux list"), "{guidance}");
    }
}
