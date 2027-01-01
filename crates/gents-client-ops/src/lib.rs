//! Shared client operator commands: pack lifecycle, home provisioning, accounts,
//! job promotion and next-calls, status, and the embedded local runtime CLI.

#![cfg_attr(all(test, feature = "vera"), recursion_limit = "256")]

pub mod access;
pub mod accounts;
pub mod acp_adapter;
pub mod afterburner_build;
pub mod args;
pub mod desktop_op;
pub mod init;
pub mod jobs;
pub mod mcp_adapter;
pub mod next_call;
pub mod pack;
pub mod packs;
pub mod plugin_bind;
pub mod question;
pub mod report;
pub mod runtime_cli;
pub mod server_host;
pub mod status;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod test_support;

use anyhow::Result;

pub const DEFAULT_INIT_ENDPOINT: &str = "http://127.0.0.1:8080/v1";
pub const DEFAULT_INIT_MODEL_NAME: &str = "google/gemma-4-12B-it-qat-q4_0-gguf";
pub const DEFAULT_OLLAMA_ENDPOINT: &str = "http://localhost:11434/v1";
pub const DEFAULT_OLLAMA_MODEL_NAME: &str = "hf.co/google/gemma-4-12B-it-qat-q4_0-gguf";
pub const DEFAULT_CHATGPT_CODEX_MODEL_NAME: &str = "gpt-6-astra";
pub const DEFAULT_XAI_GROK_OAUTH_MODEL_NAME: &str = "grok-4.7";
pub const DEFAULT_LOG_FILTER: &str = concat!(
    "warn,",
    "gents_host::serve=info,",
    "gents_store::local::store_key=info,",
    "gents::shutdown=info,",
    "gents::runtime::agent::runtime=info,",
    "gents::runtime::agent::daemon=info,",
    "gents::runtime::agent::reconcile=info,",
    "gents::runtime::agent::loop_stream=info,",
    "gents::turn::provider_input=info,",
    "gents::inference::clients::chatgpt_codex=info,",
    "gents::tools::call::hook=info,",
    "gents::session::sessions=info,",
    "gents::request::streaming=info,",
    "gents::triggers::engine=info"
);

/// The platform interaction prohibition is process-wide and retains any inherited
/// prohibition. Native startup uses it when creating fresh credential custody.
pub fn without_keychain_prompts<T>(operation: impl FnOnce() -> Result<T>) -> Result<T> {
    let _interaction = gents_service::process_resources::prevent_keychain_prompts(true)?;
    operation()
}

/// The exit status a refused store or unreadable key custody asks for, from the
/// error a command returned: each kind of refusal has one so the supervisor can
/// tell a refusal from a crash and stop retrying it.
pub fn refused_exit_code(error: &(dyn std::error::Error + 'static)) -> Option<i32> {
    if let Some(store) =
        gents_store::local::storage_backend::incompatible_store(error, std::path::Path::new(""))
    {
        return Some(gents_service::native_service::incompatible_store_exit_code(
            store.kind,
        ));
    }
    if gents_store::local::crdt_extension::unregistered_stored_crdt(error).is_some() {
        return Some(gents_service::native_service::UNREGISTERED_STORE_CRDT_EXIT_CODE);
    }
    // The store key, the recorded identity and a home's signing keys are all
    // Keychain custody: each is refused the same way, since the rest of its
    // home is unchanged and retrying it cannot succeed until access does.
    let key_unreadable = gents_store::local::store_key::store_key_unavailable(error).is_some()
        || gents_store::identity::identity_key_unavailable(error).is_some()
        || matches!(
            gents_store::local::document_acp::DocumentAcpError::in_chain(error),
            Some(gents_store::local::document_acp::DocumentAcpError::KeysLocked { .. })
        );
    key_unreadable.then_some(gents_service::native_service::STORE_KEY_UNAVAILABLE_EXIT_CODE)
}

#[cfg(test)]
#[ctor::ctor]
fn select_unit_test_homes() {
    gents_service::home_state::use_unit_test_homes();
}
