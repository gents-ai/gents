/// tmux sets `TMUX` in every pane it starts.
pub(crate) fn tmux() -> bool {
    std::env::var_os("TMUX").is_some()
}
