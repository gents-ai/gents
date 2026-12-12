use gents_store::config_client::access_classification_fixture::{
    classify_erased, AccessClassification, AccessFailure, Erasure,
};

use crate::application_write::WriteFailure;

/// `AccessClassification.pluginExecWrapped`.
#[test]
fn every_plugin_exec_owner_variant_preserves_the_access_classification() {
    gents_lean_vocab::families::access_classification_plugin_exec_wrapped::replay::<
        AccessClassification,
        Erasure,
        AccessFailure,
        String,
    >(|input| {
        let access = input.failure.error();
        match input.wrapper.as_str() {
            "write_failure_access" => classify_erased(input.erasure, WriteFailure::Access(access)),
            other => panic!(
                "plugin-exec owner variant {other} has no constructor here; add it with its \
                 `AccessClassification.PluginExecWrapper` constructor"
            ),
        }
    });
}
