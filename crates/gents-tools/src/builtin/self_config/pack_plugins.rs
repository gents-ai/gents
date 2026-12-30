use super::*;
use gents_session::session::output_render::ordered;

impl PackInstaller {
    pub async fn plugins_pack(
        &self,
        operation: PackOperation,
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
        operation: PackOperation,
        args: &PackChangeInput,
        distribution: &Distribution,
        commit: bool,
        guards: node_packs::PublicationGuards,
    ) -> Result<String, node_packs::InstallError> {
        let verb = operation.as_str();
        let access = self.core.access()?;
        let packs = self.packs(&access);
        let node_binding = self.core.refresh_node_binding().await?;
        let manifest = distribution.manifest();
        let plan = packs
            .plan_plugins(verb, args, distribution, node_binding.as_ref())
            .await?;
        if !commit {
            let classified = self.classify_pin_conflicts(distribution).await?;
            let ready = plan.blockers.is_empty()
                && plan.missing_slots.is_empty()
                && classified.blocking.is_empty();
            let apply_with = ready.then(|| {
                pack_installer::pack_apply_call(
                    operation,
                    distribution,
                    args,
                    EditedDocuments::Refuse,
                    &classified.movable_tools,
                )
            });
            let next_call = classified
                .blocking
                .first()
                .map(|conflict| {
                    json!({
                        "argv": ["tools", "get"],
                        "options": {"agent": conflict.agent},
                    })
                })
                .or_else(|| apply_with.clone());
            let installed = plan
                .installed
                .map(serde_json::to_value)
                .transpose()
                .map_err(anyhow::Error::from)?
                .unwrap_or(Value::Bool(false));
            return Ok(ordered! {
                "committed": false,
                "ready": ready,
                "installed": installed,
                "note": ready.then_some("Preview only — no changes are applied until you run next_call."),
                "operation": verb,
                "next_call": next_call,
                "apply_with": apply_with,
                "operator_action": (!plan.blockers.is_empty()).then_some("Resolve installation_blockers through their existing owners. Plugin authority or increased limits require operator approval of this exact artifact through the plugin grant owner; model input cannot grant it. Repeat this pinned preview after approval."),
                "installation_blockers": plan.blockers,
                "pin_conflicts": (!classified.rows.is_empty()).then_some(&classified.rows),
                "missing_inference_slots": plan.missing_slots,
                "would_grant": plan.authority,
                "manifest": manifest,
                "artifact_digest": distribution.digest(),
                "inference": plan.inference,
            }.pretty()?);
        }
        let ready = plan.blockers.is_empty() && plan.missing_slots.is_empty();
        if !ready {
            return Err(anyhow!("plugin installation blocked; call [\"pack\",\"preview\",{verb:?},{:?}] and resolve its operator approval or inference blockers", distribution.pinned_spec(&args.package)).into());
        }
        let selections_moved = guards
            .pins
            .as_ref()
            .map(gents_pack::pack::PinPlan::moving)
            .unwrap_or_default();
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
        let pins_moved = !selections_moved.is_empty();
        let (next_call, guidance) = if pins_moved {
            (
                Value::Null,
                "Existing Tools pins were migrated to the new build (selections_moved); pack wire is only needed to select it on additional Tools.".to_owned(),
            )
        } else {
            plugins_pack_install_next_step(
                &installed.record.coordinate,
                !installed.plugins.is_empty(),
            )
        };
        Ok(ordered! {
            "committed": true,
            "installed": installed.record,
            "selections_moved": pins_moved.then_some(selections_moved),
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
