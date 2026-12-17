use gents_desktop_bridge::commands::read_skill_file;
use gents_desktop_bridge::types::{SkillFileReadRequest, SkillFileView};

fn read(contents: &str) -> SkillFileView {
    read_skill_file(&SkillFileReadRequest {
        contents: contents.to_owned(),
    })
}

#[test]
fn a_skill_file_fills_name_and_description_from_its_frontmatter() {
    let view = read(
        "---\nname: release-notes\ndescription: Drafts release notes\n---\n\n## Steps\n\nRead the log.\n",
    );
    assert_eq!(
        view,
        SkillFileView {
            name: Some("release-notes".to_owned()),
            description: Some("Drafts release notes".to_owned()),
            instructions: "## Steps\n\nRead the log.".to_owned(),
            warnings: Vec::new(),
        }
    );
}

#[test]
fn a_file_that_is_not_a_skill_reads_whole_with_its_warning() {
    let contents = "---\nname: release-notes\n\n## Steps\n";
    let view = read(contents);
    assert_eq!(view.instructions, contents.trim());
    assert_eq!(view.name, None);
    assert_eq!(
        view.warnings,
        vec![
            "Its frontmatter has no closing --- line, so the whole file is taken as instructions."
                .to_owned()
        ]
    );
}
