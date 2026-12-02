//! What a person reads when the home's node refuses to start on its listener.

use std::time::Duration;

use vera_embedded::HostError;

use super::super::listener_taken;

fn hosted(error: HostError) -> defra_node::Error {
    defra_node::Error::EmbeddedVera(error)
}

#[test]
fn only_a_listener_in_use_reads_as_a_taken_port() {
    assert!(!listener_taken(&hosted(HostError::NotRunning)));
    assert!(!listener_taken(&hosted(HostError::DevicesElapsed(
        Duration::from_secs(1)
    ))));
}
