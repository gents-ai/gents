use anyhow::Result;
use gents_documents::SkillDocument;
use gents_protocol::operations::document::WriteMode;
use gents_session::operations::skill::SkillWrite;
use gents_store::config_client::ConfigAccess;

pub async fn upsert_skill_on(access: &ConfigAccess, document: &SkillDocument) -> Result<()> {
    let patch = gents_session::operations::skill::document_patch(document)?;
    gents_session::operations::skill::save(
        access,
        &SkillWrite {
            owner: &document.node_did,
            skill_id: &document.skill_id,
            mode: WriteMode::Save,
            patch: &patch,
            node_binding: None,
        },
    )
    .await?;
    Ok(())
}
