use gents_desktop_bridge::commands::read_skill_file;
use gents_desktop_bridge::types::{SkillFileReadRequest, SkillFileView};

fn read(contents: &str) -> anyhow::Result<SkillFileView> {
    read_skill_file(&SkillFileReadRequest {
        contents: contents.to_owned(),
    })
}

#[test]
fn a_skill_file_fills_name_and_description_from_its_frontmatter() {
    let view = read(
        "---\nname: release-notes\ndescription: Drafts release notes\n---\n\n## Steps\n\nRead the log.\n",
    )
    .expect("a well-formed SKILL.md reads");
    assert_eq!(
        view,
        SkillFileView {
            name: Some("release-notes".to_owned()),
            description: Some("Drafts release notes".to_owned()),
            instructions: "## Steps\n\nRead the log.".to_owned(),
        }
    );
}

#[test]
fn a_skill_file_with_unclosed_frontmatter_is_refused() {
    assert!(read("---\nname: release-notes\n\n## Steps\n").is_err());
}
