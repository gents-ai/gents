//! `config ux preview`: a page, rendered in the real sandbox on this node
//! (`ux_preview`), reported as text the model reads top to bottom. A read: it
//! writes only its report files. The page's data calls run as the calling
//! agent, so document ACP decides what the preview may show.

use super::*;

use crate::ux_preview::{self as preview, PreviewRequest, Viewport};

const HELP: &str = r#"ux preview: render a UX plugin's page in the real sandbox frame with this node's real data, at light and dark, and report what it shows.

  ux preview PLUGIN [--viewport WxH]

PLUGIN is a listing id (page/ID for a page document), a plugin's or page's name, or a path to a page file inside your tool root (file tools granted; a .tsx, .ts, .jsx or .mts entry is compiled with the files it imports by relative path); a path previews that file under the grants of the installed plugin with the same id.
The report names console errors, the visible text, elements clipped or past the viewport, CSS variables the sandbox does not define, low-contrast text, and each data call and its rows or error. It writes report.json under the home. The development browser renderer also writes PNGs.
Example: {"argv":["ux","preview","examples/board_pack/board"]}"#;

pub(super) fn is_ux_preview(argv: &[String]) -> bool {
    matches!(argv, [resource, verb, ..] if resource == "ux" && verb == "preview")
}

impl ConfigCommandTool {
    pub(super) fn renders(&self) -> bool {
        preview::Renderer::resolve(self.plugins.home(), self.ux_preview_assets.as_deref()).is_ok()
    }

    pub(super) async fn ux_preview(&self, argv: &[String]) -> Result<String> {
        if argv
            .iter()
            .any(|word| matches!(word.as_str(), "--help" | "-h"))
        {
            return Ok(self.append_skill_pointer(HELP.to_owned(), "page", &["preview"]));
        }
        anyhow::ensure!(
            self.core.held_grants().pack_install || self.categories.contains("tools"),
            "ux preview requires the pack or tools grant"
        );
        let parsed = ParsedArgs::parse(&argv[2..])?;
        anyhow::ensure!(
            parsed.switches.is_empty() && parsed.options.keys().all(|name| name == "viewport"),
            "ux preview accepts PLUGIN and options.viewport only; see [\"ux\",\"preview\",\"--help\"]"
        );
        let [plugin] = parsed.positionals.as_slice() else {
            bail!("ux preview needs one PLUGIN: a listing id, a plugin's name or a page file path; see [\"ux\",\"preview\",\"--help\"]");
        };
        let viewport = parsed
            .one("viewport")?
            .map(str::parse::<Viewport>)
            .transpose()?
            .unwrap_or_default();
        let home = self
            .plugins
            .home()
            .context("this runtime has no plugin home")?;
        enum PreviewSource {
            Page(gents_documents::PageDocument),
            Draft(gents_fs_runner::beneath::Located),
        }
        // A page document needs no file access. Any other target is a draft
        // file, read only inside the calling agent's effective tool root and
        // only with its file-read grant, as pack authoring reads its files.
        let source = if gents_documents::ux_page::page_id(plugin).is_some()
            || self.categories.contains("tools")
        {
            self.page_named(plugin).await?.map(PreviewSource::Page)
        } else {
            None
        };
        let source = match source {
            Some(source) => source,
            None => PreviewSource::Draft(
                self.authoring_paths("ux preview PATH", false)
                    .await
                    .and_then(|context| context.locate_existing_file(plugin))
                    .with_context(|| {
                        format!(
                            "no page {plugin:?}, and it is not a page file this agent may read: a draft path is read inside your effective tool root with file tools granted. [\"ux\",\"list\"] names the installed pages"
                        )
                    })?,
            ),
        };
        let lint_next = match &source {
            PreviewSource::Page(page) => {
                json!({"argv": ["page", "lint"], "target_id": page.page_id})
            }
            PreviewSource::Draft(_) => json!({"argv": ["ux", "lint", plugin]}),
        };
        let guidance = |error: anyhow::Error| CommandGuidance {
            message: format!("{error:#}"),
            next_call: lint_next.clone(),
        };
        let renderer = preview::Renderer::resolve(Some(home), self.ux_preview_assets.as_deref())
            .map_err(guidance)?;
        let target = match source {
            PreviewSource::Page(page) => preview::PreviewTarget::page(&page)?,
            PreviewSource::Draft(draft) => {
                nuclei::task::spawn_blocking(move || preview::draft_target(&draft))
                    .join()
                    .await
                    .map_err(|error| {
                        anyhow::anyhow!("the ux preview draft read did not finish: {error}")
                    })??
            }
        };
        let slug = target
            .label
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect::<String>();
        let report = preview::run(
            PreviewRequest {
                access: self.core.access()?,
                renderer,
                node_did: self.node_did.clone(),
                out: home
                    .join(gents_store::local::home::UX_PREVIEW_DIR_NAME)
                    .join(slug),
                viewport,
            },
            target,
        )
        .await
        .map_err(guidance)?;
        Ok(report.to_text(&json!({"argv": argv}).to_string()))
    }
}
