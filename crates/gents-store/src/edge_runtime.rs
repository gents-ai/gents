//! Shared `edge` runtime sizing and node-extension lookup.

/// Worker and blocking-pool stack size for Gents runtimes; deep DefraDB
/// query and projection futures exceed the default 8 MiB stack.
pub const GENTS_EDGE_STACK_SIZE: usize = 16 * 1024 * 1024;

pub fn gents_edge_config(name: &str, stack_bytes: usize) -> edge::EdgeConfig {
    edge::EdgeConfig {
        thread_name: name.to_owned(),
        thread_stack_size: Some(stack_bytes),
        ..edge::EdgeConfig::default()
    }
}

pub fn gents_eval_edge_config(name: &str, stack_bytes: usize) -> edge::EdgeConfig {
    edge::EdgeConfig {
        threads: std::num::NonZeroUsize::new(2),
        ..gents_edge_config(name, stack_bytes)
    }
}

#[cfg(feature = "embedded-node")]
pub fn node_edge(node: &defra_node::Node) -> Option<edge::Edge> {
    crate::node_extension::attached::<edge::Edge>(node).map(|edge| (*edge).clone())
}
