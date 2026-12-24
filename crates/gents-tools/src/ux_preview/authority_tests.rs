use super::*;
use gents_documents::test_support::desired_state_fixtures::{apply, config};
use gents_inference::test_support::document_fixtures::find_owned_doc;
use gents_session::test_support::AgentHome;
use gents_store::collection::Collection;

#[nuclei::test]
async fn previewing_a_shared_page_does_not_borrow_the_users_surface_access() -> Result<()> {
    let home = AgentHome::start("preview-surface-acp").await;
    let node = home.node_did();
    let user = &home.user_access;
    let page = json!({
        "node_did": node, "page_id": "board",
        "module": "export default { id: 'board', register() {} }",
        "data": [{"surface": "notes", "tools": ["list_notes"]}]
    });
    let surface = json!({
        "node_did": node, "surface_id": "notes",
        "entries": [{
            "kind": "query", "tool_name": "list_notes", "collection": "BoardNote",
            "description": "List notes on the board.", "fields": ["title"]
        }]
    });
    apply(
        user,
        vec![
            config(Collection::Page, page),
            config(Collection::DatastoreToolSurface, surface),
        ],
    )
    .await?;
    let agent = identity::Did::new(home.agent_did())?;
    let page_id = find_owned_doc(user, "Page", "page_id", "board").await;
    user.add_actor_relationship("Page", &page_id, "reader", &agent)
        .await?;

    let page = ux_page::find(&home.agent_access, node, "page/board").await?;
    let door = |access| Door {
        access,
        node_did: node.to_owned(),
        target: PreviewTarget::page(&page).unwrap(),
        assets: None,
        surfaces: OnceCell::new(),
        calls: Mutex::default(),
        calls_omitted: Mutex::default(),
        bound: Mutex::default(),
    };
    let request = json!({"ux": "page/board", "nodeDid": node}).to_string();
    let visible = door(user.clone()).answer("data/surfaces", &request).await;
    assert_eq!(
        visible["value"]["surfaces"][0]["tools"][0]["tool_name"], "list_notes",
        "{visible}"
    );
    let preview = door(home.agent_access.clone());
    let hidden = preview.answer("data/surfaces", &request).await;
    assert_eq!(
        hidden["value"]["surfaces"],
        json!([{"surface": "notes", "enabled": false, "missing": true, "tools": []}]),
        "{hidden}"
    );

    let surface_id = find_owned_doc(user, "DatastoreToolSurface", "surface_id", "notes").await;
    user.add_actor_relationship("DatastoreToolSurface", &surface_id, "reader", &agent)
        .await?;
    assert_eq!(preview.answer("data/surfaces", &request).await, visible);
    let rebind = preview.answer("bind", r#"{"id":"page/other"}"#).await;
    assert!(rebind["error"].is_string(), "{rebind}");
    Ok(())
}

#[cfg(target_os = "macos")]
#[nuclei::test]
#[ignore = "requires gents-desktop-tauri built with custom-protocol and a graphical login"]
async fn native_webview_reports_both_themes_and_the_agents_denied_call() -> Result<()> {
    let binary =
        PathBuf::from(std::env::var_os("GENTS_PREVIEW_DESKTOP").context(
            "set GENTS_PREVIEW_DESKTOP to a custom-protocol build of gents-desktop-tauri",
        )?);
    let home = AgentHome::start("native-preview").await;
    let page = json!({
        "node_did": home.node_did(), "page_id": "probe",
        "module": r#"import { jsx } from 'react/jsx-runtime';
            export default { id: 'probe', async register(ctx) {
                if (window.__TAURI_INTERNALS__ || window.origin !== 'null') throw new Error('expected a sandboxed frame');
                await ctx.data.call('notes', 'create_note', {}).catch(() => console.error('denied'));
                const theme = document.documentElement.dataset.theme ?? 'light';
                ctx.register({ id: 'page', area: 'plugin.pages', render: () => jsx('p', { children: 'Rendered ' + theme }) });
            }};"#
    });
    apply(&home.user_access, vec![config(Collection::Page, page)]).await?;
    let page_id = find_owned_doc(&home.user_access, "Page", "page_id", "probe").await;
    home.user_access
        .add_actor_relationship(
            "Page",
            &page_id,
            "reader",
            &identity::Did::new(home.agent_did())?,
        )
        .await?;
    let target = resolve_target(&home.agent_access, home.node_did(), "page/probe").await?;
    let out = tempfile::tempdir()?;
    let preview = run(
        PreviewRequest {
            access: home.agent_access.clone(),
            node_did: home.node_did().to_owned(),
            out: out.path().to_owned(),
            viewport: Viewport::default(),
            renderer: Renderer(Engine::Desktop(binary)),
        },
        target,
    )
    .await?;
    assert_eq!(preview.themes.len(), THEMES.len());
    assert!(preview.report.is_file());
    for (report, theme) in preview.themes.into_iter().zip(THEMES) {
        assert!(report.status.loaded && report.status.settled, "{report:?}");
        let audit = report.audit.context("frame audit")?;
        assert!(
            audit.settled
                && audit
                    .text
                    .iter()
                    .any(|line| !line.offscreen && line.text == format!("Rendered {theme}")),
            "{audit:?}"
        );
        assert!(report.png.is_none());
        assert_eq!(report.data_calls.len(), 1);
        assert!(report.data_calls[0].error.is_some());
        assert!(report.console.iter().any(|entry| entry.text == "denied"));
    }
    Ok(())
}
