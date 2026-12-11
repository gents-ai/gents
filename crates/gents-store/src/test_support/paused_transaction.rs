use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

use nuclei::sync::Notify;

use super::STALL_CEILING;
use crate::config_client::ConfigApplyTxn;

pub const SCHEMA_AFTER_PATCH_STAGE: &str = "schema.after_patch_stage";
pub const SCHEMA_AFTER_LENS_STAGE: &str = "schema.after_lens_stage";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransactionCheckpoint {
    Begin(&'static str),
    Commit(&'static str),
}

#[derive(Default)]
struct Signals {
    reached: Arc<Notify>,
    release: Arc<Notify>,
    operation: Mutex<Option<TransactionCheckpoint>>,
}

nuclei::task_local! {
    static ATTEMPTS: (&'static [&'static str], Arc<Signals>);
}

pub(crate) async fn observe_schema_stage(stage: &'static str) {
    observe(TransactionCheckpoint::Commit(stage)).await;
}

pub(crate) async fn observe(checkpoint: TransactionCheckpoint) {
    let name = match checkpoint {
        TransactionCheckpoint::Begin(name) | TransactionCheckpoint::Commit(name) => name,
    };
    let Ok(Some(signals)) =
        ATTEMPTS.try_with(|(names, signals)| names.contains(&name).then(|| signals.clone()))
    else {
        return;
    };
    *signals.operation.lock().unwrap() = Some(checkpoint);
    signals.reached.notify_one();
    signals.release.notified().await;
}

pub struct PausedTransaction<'a, T> {
    operation: Pin<Box<dyn Future<Output = T> + 'a>>,
    signals: Arc<Signals>,
    held: bool,
    settled: Option<T>,
}

impl<'a, T> PausedTransaction<'a, T> {
    pub fn before_commit<F>(future: F) -> Self
    where
        F: Future<Output = T> + 'a,
    {
        let signals = Arc::new(Signals::default());
        Self {
            operation: Box::pin(ConfigApplyTxn::with_embedded_before_commit_pause(
                signals.reached.clone(),
                signals.release.clone(),
                future,
            )),
            signals,
            held: false,
            settled: None,
        }
    }

    pub fn each_mutation<F>(future: F) -> Self
    where
        F: Future<Output = T> + 'a,
    {
        let signals = Arc::new(Signals::default());
        let observing = ConfigApplyTxn::with_each_successful_mutation_pause(
            signals.reached.clone(),
            signals.release.clone(),
            future,
        );
        Self {
            operation: Box::pin(async move { observing.await.0 }),
            signals,
            held: false,
            settled: None,
        }
    }

    pub fn named_attempts<F>(names: &'static [&'static str], future: F) -> Self
    where
        F: Future<Output = T> + 'a,
    {
        let signals = Arc::new(Signals::default());
        Self {
            operation: Box::pin(ATTEMPTS.scope((names, signals.clone()), future)),
            signals,
            held: false,
            settled: None,
        }
    }

    pub fn checkpoint(&self) -> Option<TransactionCheckpoint> {
        *self.signals.operation.lock().unwrap()
    }

    pub async fn next_checkpoint(&mut self) -> Option<TransactionCheckpoint> {
        self.advance().await;
        self.checkpoint()
    }

    pub async fn advance(&mut self) -> bool {
        if self.settled.is_some() {
            return false;
        }
        self.settled =
            advance_operation(&self.signals, &mut self.held, self.operation.as_mut()).await;
        self.held
    }

    pub async fn finish(mut self) -> T {
        while self.advance().await {}
        self.settled.unwrap()
    }
}

async fn advance_operation<T, F>(
    signals: &Signals,
    held: &mut bool,
    operation: Pin<&mut F>,
) -> Option<T>
where
    F: Future<Output = T> + ?Sized,
{
    if *held {
        *signals.operation.lock().unwrap() = None;
        signals.release.notify_one();
        *held = false;
    }
    let mut settled = None;
    nuclei::time::timeout(STALL_CEILING, async {
        nuclei::select! {
            () = signals.reached.notified() => *held = true,
            result = operation => settled = Some(result),
        }
    })
    .await
    .expect("transaction stalled between checkpoints");
    settled
}

/// `Send` variant of [`PausedTransaction`] for pause/drop/leak tests inside
/// `Send` closures such as [`ConfigAccess::transact_schema`].
pub struct PausedSendTransaction<'a, T> {
    operation: Pin<Box<dyn Future<Output = T> + Send + 'a>>,
    signals: Arc<Signals>,
    held: bool,
    settled: Option<T>,
}

impl<'a, T> PausedSendTransaction<'a, T> {
    pub fn named_attempts<F>(names: &'static [&'static str], future: F) -> Self
    where
        F: Future<Output = T> + Send + 'a,
    {
        let signals = Arc::new(Signals::default());
        Self {
            operation: Box::pin(ATTEMPTS.scope((names, signals.clone()), future)),
            signals,
            held: false,
            settled: None,
        }
    }

    pub async fn advance(&mut self) -> bool {
        if self.settled.is_some() {
            return false;
        }
        self.settled =
            advance_operation(&self.signals, &mut self.held, self.operation.as_mut()).await;
        self.held
    }
}
