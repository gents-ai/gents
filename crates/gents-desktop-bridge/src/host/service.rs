use std::sync::Arc;

use crate::client_runtime::ClientRuntime;
use anyhow::Result;
use nuclei::sync::CancellationToken;
use nuclei::Task;

use super::{local::LocalListener, ClientHost};

/// The embedding shell must join attachments before shutting down their core.
/// Dropping a shutdown waiter must not abort submitted writes.
pub struct ClientHostService {
    stop: CancellationToken,
    task: Option<Task<Result<()>>>,
}

impl ClientHostService {
    pub fn start(core: Arc<ClientRuntime>, listener: LocalListener) -> Self {
        let stop = CancellationToken::new();
        let task = nuclei::spawn(listener.serve(Arc::new(ClientHost::new(core)), stop.clone()));
        Self {
            stop,
            task: Some(task),
        }
    }

    pub async fn shutdown(mut self) -> Result<()> {
        self.stop.cancel();
        self.task
            .take()
            .expect("client host shutdown owns its task")
            .await
    }
}

impl Drop for ClientHostService {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(task) = self.task.take() {
            task.detach();
        }
    }
}
