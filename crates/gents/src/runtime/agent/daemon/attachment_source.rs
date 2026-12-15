//! Reads the files a request's session holds, for its model calls.

use anyhow::Context;
use futures::future::BoxFuture;
use gents_loop::request_files::{AttachmentReadError, AttachmentSource};
use gents_protocol::error_chain::PassedThrough;
use gents_protocol::request_input::AttachmentKey;
use gents_session::session::attachments::read_attachment;
use gents_store::config_client::agent_session::load_agent_session_owner;
use gents_store::config_client::ConfigAccess;
use nuclei::sync::OnceCell;

pub(super) struct SessionAttachments {
    access: ConfigAccess,
    node_did: String,
    session_id: String,
    session_doc_id: OnceCell<String>,
}

impl SessionAttachments {
    pub(super) fn new(access: ConfigAccess, node_did: String, session_id: String) -> Self {
        Self {
            access,
            node_did,
            session_id,
            session_doc_id: OnceCell::new(),
        }
    }

    async fn load(&self, key: &AttachmentKey, name: &str) -> Result<String, PassedThrough> {
        let session = self
            .session_doc_id
            .get_or_try_init(|| async {
                load_agent_session_owner(&self.access, &self.node_did, &self.session_id)
                    .await
                    .and_then(|session| session.context("the request's session is unavailable"))
                    .map(|session| session.doc_id)
                    .map_err(PassedThrough::new)
            })
            .await?;
        read_attachment(&self.access, session, key, name)
            .await
            .map_err(PassedThrough::error)
    }
}

impl AttachmentSource for SessionAttachments {
    fn read<'a>(
        &'a self,
        key: &'a AttachmentKey,
        name: &'a str,
    ) -> BoxFuture<'a, Result<String, AttachmentReadError>> {
        Box::pin(async move { Ok(self.load(key, name).await?) })
    }
}
