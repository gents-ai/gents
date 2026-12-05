use std::sync::OnceLock;

use crate::resume;

/// tmux sets `TMUX` in every pane it starts.
pub(crate) fn tmux() -> bool {
    std::env::var_os("TMUX").is_some()
}

static TOKEN: OnceLock<Option<String>> = OnceLock::new();

/// Takes herdr-core's resume secret out of the process environment, keeping it when the
/// protocol accepts it. Runs before any thread starts: removing a variable while another thread
/// reads the environment is unsound. Removed so that no child process inherits the secret.
pub fn take_resume_token() {
    let token = std::env::var("OSC7577_TOKEN").ok();
    std::env::remove_var("OSC7577_TOKEN");
    let _ = TOKEN.set(token.filter(|token| resume::valid_token(token)));
}

pub(crate) fn resume_token() -> Option<&'static str> {
    TOKEN.get()?.as_deref()
}
