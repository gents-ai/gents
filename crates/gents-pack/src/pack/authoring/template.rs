#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Template {
    #[default]
    Minimal,
    Automation,
    PluginTool,
    Assets,
    /// A pack shipping one workflow: a Rust job plugin, the worker persona it
    /// spawns and the caller Tools template `pack wire` copies.
    Workflow,
}
