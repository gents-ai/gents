pub mod account;
pub mod build;
pub mod cache;
pub mod install;
pub mod registry;
pub mod remove;
pub mod scope;
pub mod update;
pub mod wire;

pub use cache::asset_cache_root;
pub use install::{install, install_documents_pack, install_value};
pub use remove::{ensure_home_plugins_unreferenced, remove_home_install_with_guard, remove_value};
pub use scope::{
    plugin_notification_scope, record_plugin_retirement, resolve_home_owner_under_plugin_store,
    resolve_scope_owner, warn_on_unrecorded_removal,
};

#[cfg(test)]
pub(crate) use crate::test_support;
