//! Pack-scoped local durable KV store on DefraDB's embedded `RegolithStore`.
//!
//! Stores keys under private embedder prefix `x/pack/<namespace>/<pack>/`,
//! disjoint from DefraDB's 7 namespaces (`d`, `b`, `h`, `s`, `p`, `e`, `a`).
//! Excluded from CRDT sync and backups, while inheriting Regolith's WAL,
//! at-rest encryption, and `Immediate` fsync durability. Every `write_batch`
//! commits synchronously through `txn.commit().await` (never `commit_nowait`)
//! so crash/signal-sensitive state machines like Raft never lose committed
//! log entries or votes across faults.

use std::future::Future;
use std::sync::Arc;

use storage::corekv::{IterOptions, Reader, Store, Txn, Writer};
use storage::RegolithStore;

const PACK_KV_PREFIX: &[u8] = b"x/pack/";
const MAX_SCAN_LIMIT: usize = 4096;

#[derive(Debug, thiserror::Error)]
pub enum PackKvError {
    #[error("invalid pack coordinate segment `{segment}`")]
    InvalidSegment { segment: String },
    #[error("regolith storage error: {0}")]
    Storage(#[from] storage::corekv::Error),
    #[error("worker pool error: {0}")]
    WorkerPool(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackKvWriteOp {
    Put {
        key: Vec<u8>,
        value: Vec<u8>,
    },
    Delete {
        key: Vec<u8>,
    },
    DeletePrefix {
        prefix: Vec<u8>,
    },
    DeleteRange {
        prefix: Vec<u8>,
        start: Option<Vec<u8>>,
        end: Option<Vec<u8>>,
    },
}

fn valid_segment(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

async fn delete_iter(txn: &mut Box<dyn Txn>, opts: IterOptions) -> Result<(), PackKvError> {
    let mut keys = Vec::new();
    {
        let mut iter = txn.iterator(opts).await?;
        while let Some(pair) = iter.next().await? {
            keys.push(pair.key.to_vec());
        }
        iter.close().await?;
    }
    for key in keys {
        txn.delete(&key).await?;
    }
    Ok(())
}

#[derive(Clone)]
pub struct PackKvStore {
    store: Arc<RegolithStore>,
    pool: Option<workers::Pool>,
    prefix: Vec<u8>,
}

impl PackKvStore {
    pub fn for_pack(
        node: &defra_node::Node,
        namespace: &str,
        pack_name: &str,
    ) -> Result<Self, PackKvError> {
        if !valid_segment(namespace) {
            return Err(PackKvError::InvalidSegment {
                segment: namespace.to_owned(),
            });
        }
        if !valid_segment(pack_name) {
            return Err(PackKvError::InvalidSegment {
                segment: pack_name.to_owned(),
            });
        }
        let mut prefix =
            Vec::with_capacity(PACK_KV_PREFIX.len() + namespace.len() + pack_name.len() + 2);
        prefix.extend_from_slice(PACK_KV_PREFIX);
        prefix.extend_from_slice(namespace.as_bytes());
        prefix.push(b'/');
        prefix.extend_from_slice(pack_name.as_bytes());
        prefix.push(b'/');
        Ok(Self {
            store: Arc::clone(node.database().store()),
            pool: node.database().pool().cloned(),
            prefix,
        })
    }

    pub fn prefix(&self) -> &[u8] {
        &self.prefix
    }

    fn scoped(&self, key: &[u8]) -> Vec<u8> {
        let mut full = Vec::with_capacity(self.prefix.len() + key.len());
        full.extend_from_slice(&self.prefix);
        full.extend_from_slice(key);
        full
    }

    async fn run_on_pool<F, Fut, T>(&self, f: F) -> Result<T, PackKvError>
    where
        F: FnOnce(Arc<RegolithStore>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, PackKvError>> + Send + 'static,
        T: Send + 'static,
    {
        let store = Arc::clone(&self.store);
        workers::run_on(
            self.pool.as_ref(),
            workers::Target::LeastLoaded,
            move || f(store),
        )
        .await
        .map_err(|err| PackKvError::WorkerPool(err.to_string()))?
    }

    pub async fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, PackKvError> {
        let full = self.scoped(key);
        self.run_on_pool(move |store| async move {
            let txn = store.new_txn(true).await?;
            let val = txn.get(&full).await?.map(|b| b.to_vec());
            txn.discard();
            Ok(val)
        })
        .await
    }

    pub async fn scan_prefix(
        &self,
        prefix: &[u8],
        limit: Option<usize>,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, PackKvError> {
        let full_prefix = self.scoped(prefix);
        let strip_len = self.prefix.len();
        let cap = limit.unwrap_or(MAX_SCAN_LIMIT).min(MAX_SCAN_LIMIT);
        self.run_on_pool(move |store| async move {
            let txn = store.new_txn(true).await?;
            let mut out = Vec::new();
            {
                let mut iter = txn
                    .iterator(IterOptions::new().with_prefix(full_prefix))
                    .await?;
                while out.len() < cap {
                    let Some(pair) = iter.next().await? else {
                        break;
                    };
                    if pair.key.len() >= strip_len {
                        out.push((pair.key[strip_len..].to_vec(), pair.value.to_vec()));
                    }
                }
                iter.close().await?;
            }
            txn.discard();
            Ok(out)
        })
        .await
    }

    pub async fn write_batch(&self, ops: Vec<PackKvWriteOp>) -> Result<(), PackKvError> {
        if ops.is_empty() {
            return Ok(());
        }
        let scoped_ops: Vec<PackKvWriteOp> = ops
            .into_iter()
            .map(|op| match op {
                PackKvWriteOp::Put { key, value } => PackKvWriteOp::Put {
                    key: self.scoped(&key),
                    value,
                },
                PackKvWriteOp::Delete { key } => PackKvWriteOp::Delete {
                    key: self.scoped(&key),
                },
                PackKvWriteOp::DeletePrefix { prefix } => PackKvWriteOp::DeletePrefix {
                    prefix: self.scoped(&prefix),
                },
                PackKvWriteOp::DeleteRange { prefix, start, end } => PackKvWriteOp::DeleteRange {
                    prefix: self.scoped(&prefix),
                    start: start.map(|s| self.scoped(&s)),
                    end: end.map(|e| self.scoped(&e)),
                },
            })
            .collect();
        self.run_on_pool(move |store| async move {
            let mut txn = store.new_txn(false).await?;
            for op in scoped_ops {
                match op {
                    PackKvWriteOp::Put { key, value } => txn.set(&key, &value).await?,
                    PackKvWriteOp::Delete { key } => txn.delete(&key).await?,
                    PackKvWriteOp::DeletePrefix { prefix } => {
                        delete_iter(&mut txn, IterOptions::new().with_prefix(prefix)).await?;
                    }
                    PackKvWriteOp::DeleteRange { prefix, start, end } => {
                        let mut opts = IterOptions::new().with_prefix(prefix);
                        if let Some(s) = start {
                            opts = opts.with_start(s);
                        }
                        if let Some(e) = end {
                            opts = opts.with_end(e);
                        }
                        delete_iter(&mut txn, opts).await?;
                    }
                }
            }
            txn.commit().await?;
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node_extension::Extensions;
    use crate::test_support::TestStore;

    #[tokio::test]
    async fn pack_kv_isolates_namespaces_and_persists_across_reopen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut store = TestStore::open_at(dir.path(), None, Extensions::none())
            .await
            .expect("open store");

        assert!(PackKvStore::for_pack(&store.node, "../bad", "raft").is_err());
        assert!(PackKvStore::for_pack(&store.node, "gents", "bad/name").is_err());

        let raft = PackKvStore::for_pack(&store.node, "gents", "defra_raft").expect("raft kv");
        let other = PackKvStore::for_pack(&store.node, "gents", "other_pack").expect("other kv");

        raft.write_batch(vec![
            PackKvWriteOp::Put {
                key: b"hs".to_vec(),
                value: b"term=3,voted=A".to_vec(),
            },
            PackKvWriteOp::Put {
                key: b"log/0001".to_vec(),
                value: b"e1".to_vec(),
            },
            PackKvWriteOp::Put {
                key: b"log/0002".to_vec(),
                value: b"e2".to_vec(),
            },
            PackKvWriteOp::Put {
                key: b"log/0003".to_vec(),
                value: b"e3".to_vec(),
            },
        ])
        .await
        .expect("initial batch");

        other
            .write_batch(vec![PackKvWriteOp::Put {
                key: b"hs".to_vec(),
                value: b"other-value".to_vec(),
            }])
            .await
            .expect("other batch");

        assert_eq!(
            raft.get(b"hs").await.unwrap(),
            Some(b"term=3,voted=A".to_vec())
        );
        assert_eq!(
            other.get(b"hs").await.unwrap(),
            Some(b"other-value".to_vec())
        );

        // Atomic Raft-style truncate suffix >= log/0002 and replace with new entry.
        raft.write_batch(vec![
            PackKvWriteOp::DeleteRange {
                prefix: b"log/".to_vec(),
                start: Some(b"log/0002".to_vec()),
                end: None,
            },
            PackKvWriteOp::Put {
                key: b"log/0002".to_vec(),
                value: b"e2-term4".to_vec(),
            },
            PackKvWriteOp::Put {
                key: b"hs".to_vec(),
                value: b"term=4,voted=B".to_vec(),
            },
        ])
        .await
        .expect("truncate + append batch");

        assert_eq!(
            raft.scan_prefix(b"log/", None).await.expect("scan"),
            vec![
                (b"log/0001".to_vec(), b"e1".to_vec()),
                (b"log/0002".to_vec(), b"e2-term4".to_vec()),
            ]
        );
        drop(raft);
        drop(other);

        // Reopen the same store and verify durable survival across restart.
        store
            .simulate_process_crash()
            .await
            .expect("simulate crash + reopen");

        let raft = PackKvStore::for_pack(&store.node, "gents", "defra_raft").expect("raft kv 2");
        let other = PackKvStore::for_pack(&store.node, "gents", "other_pack").expect("other kv 2");
        assert_eq!(
            raft.get(b"hs").await.unwrap(),
            Some(b"term=4,voted=B".to_vec())
        );
        assert_eq!(
            raft.scan_prefix(b"log/", None).await.unwrap(),
            vec![
                (b"log/0001".to_vec(), b"e1".to_vec()),
                (b"log/0002".to_vec(), b"e2-term4".to_vec()),
            ]
        );
        assert_eq!(
            other.get(b"hs").await.unwrap(),
            Some(b"other-value".to_vec())
        );
        drop(raft);
        drop(other);
        store.node.shutdown().await.expect("shutdown");
    }
}
