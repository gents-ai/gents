//! Enrollment fixtures shared by this owner's tests and by the root crate's
//! claim-boundary tests, which cannot reach the private authority loop.

use std::sync::{Arc, Mutex};

use nuclei::sync::watch;

use super::{
    enrollment_authority_channel, publish_ready, respond_authority_command,
    EnrollmentAuthorityHandle, EnrollmentAuthorityState,
};
use crate::p2p_reconcile::EnrollmentProjection;

pub use crate::test_support::enrollment::{
    active_enrollment, projection_with_active, projection_with_expired, projection_with_revoked,
    spawn_scripted_authority, ScriptedProjection, ScriptedProjectionReader,
};

/// An authority that publishes and serves the projection a test last set, or
/// fails every read once a test makes it unreadable.
#[derive(Clone)]
pub struct ProjectedEnrollmentAuthority {
    projection: Arc<Mutex<Result<EnrollmentProjection, String>>>,
    sender: watch::Sender<EnrollmentAuthorityState>,
}

impl ProjectedEnrollmentAuthority {
    pub fn replace(&self, projection: EnrollmentProjection) {
        *self.projection.lock().expect("projection lock") = Ok(projection.clone());
        publish_ready(&self.sender, projection);
    }

    pub fn fail(&self, reason: &str) {
        *self.projection.lock().expect("projection lock") = Err(reason.to_owned());
    }
}

pub fn projected_enrollment_authority(
    initial: EnrollmentProjection,
) -> (ProjectedEnrollmentAuthority, EnrollmentAuthorityHandle) {
    let (mut owner, handle) = enrollment_authority_channel();
    let authority = ProjectedEnrollmentAuthority {
        projection: Arc::new(Mutex::new(Ok(initial.clone()))),
        sender: owner.sender.clone(),
    };
    publish_ready(&owner.sender, initial);
    let served = authority.clone();
    nuclei::spawn(async move {
        while let Some(command) = owner.commands.recv().await {
            let projection = served
                .projection
                .lock()
                .expect("projection lock")
                .clone()
                .map_err(anyhow::Error::msg);
            respond_authority_command(&owner.sender, command, projection);
        }
    })
    .detach();
    (authority, handle)
}
