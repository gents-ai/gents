//! What a person reads when the home's node refuses to start on its listener
//! or does not take a new device list.

use std::time::Duration;

use vera_embedded::{DeviceRefusal, HostError};

use super::super::{devices_refused, listener_taken};
use crate::local::document_acp::DocumentAcpError;

fn hosted(error: HostError) -> defra_node::Error {
    defra_node::Error::EmbeddedVera(error)
}

#[test]
fn a_refused_device_list_reads_as_what_the_person_can_do() {
    let refused = |refusal| devices_refused(hosted(HostError::Devices(refusal)));
    assert!(matches!(
        refused(DeviceRefusal::Capacity {
            devices: 9,
            capacity: 8
        }),
        DocumentAcpError::TooManyDevices
    ));
    assert!(matches!(
        refused(DeviceRefusal::Holder(Default::default())),
        DocumentAcpError::HomeMoving
    ));
    assert!(matches!(
        refused(DeviceRefusal::Successor(Default::default())),
        DocumentAcpError::HomeMoving
    ));
    assert!(matches!(
        refused(DeviceRefusal::Stopped),
        DocumentAcpError::HomeStopped
    ));
    for internal in [
        DeviceRefusal::NotSwitching,
        DeviceRefusal::ListsItself,
        DeviceRefusal::NoPeerChannels,
    ] {
        assert!(matches!(refused(internal), DocumentAcpError::NotPaired(_)));
    }
    assert!(matches!(
        devices_refused(hosted(HostError::DevicesElapsed(Duration::from_secs(60)))),
        DocumentAcpError::DeviceNotAdmittedInTime
    ));
    assert!(matches!(
        devices_refused(hosted(HostError::NotRunning)),
        DocumentAcpError::HomeStopped
    ));
}

#[test]
fn only_a_listener_in_use_reads_as_a_taken_port() {
    assert!(!listener_taken(&hosted(HostError::NotRunning)));
    assert!(!listener_taken(&hosted(HostError::DevicesElapsed(
        Duration::from_secs(1)
    ))));
}
