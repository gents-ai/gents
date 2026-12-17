use std::any::{Any, TypeId};
use std::sync::Arc;
#[cfg(feature = "embedded-node")]
use std::sync::{Mutex, OnceLock, Weak};

#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
#[cfg(feature = "embedded-node")]
use rapidhash::HashMapExt;
use rapidhash::RapidHashMap;

#[derive(Debug, thiserror::Error)]
pub enum ExtensionError {
    #[error("a different {type_name} is already attached")]
    AlreadyAttached { type_name: &'static str },
}

#[derive(Clone)]
struct Slot {
    value: Arc<dyn Any + Send + Sync>,
    type_name: &'static str,
}

/// At most one value per type, fixed once attached.
#[derive(Clone, Default)]
pub struct Extensions(RapidHashMap<TypeId, Slot>);

impl Extensions {
    /// Nothing composed: every lifecycle point reached through it fails
    /// closed.
    pub fn none() -> Self {
        Self::default()
    }

    pub fn of<T>(value: Arc<T>) -> Self
    where
        T: Any + Send + Sync,
    {
        let mut extensions = Self::default();
        extensions.0.insert(
            TypeId::of::<T>(),
            Slot {
                value,
                type_name: std::any::type_name::<T>(),
            },
        );
        extensions
    }

    pub fn attach<T>(&mut self, value: Arc<T>) -> Result<(), ExtensionError>
    where
        T: Any + Send + Sync,
    {
        self.insert(
            TypeId::of::<T>(),
            Slot {
                value,
                type_name: std::any::type_name::<T>(),
            },
        )
    }

    pub fn attach_all(&mut self, other: &Extensions) -> Result<(), ExtensionError> {
        other
            .0
            .iter()
            .try_for_each(|(key, slot)| self.insert(*key, slot.clone()))
    }

    fn insert(&mut self, key: TypeId, slot: Slot) -> Result<(), ExtensionError> {
        match self.0.get(&key) {
            Some(existing)
                if !std::ptr::addr_eq(Arc::as_ptr(&existing.value), Arc::as_ptr(&slot.value)) =>
            {
                Err(ExtensionError::AlreadyAttached {
                    type_name: slot.type_name,
                })
            }
            Some(_) => Ok(()),
            None => {
                self.0.insert(key, slot);
                Ok(())
            }
        }
    }

    pub fn get<T>(&self) -> Option<Arc<T>>
    where
        T: Any + Send + Sync,
    {
        Arc::clone(&self.0.get(&TypeId::of::<T>())?.value)
            .downcast::<T>()
            .ok()
    }
}

impl std::fmt::Debug for Extensions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Extensions").field(&self.0.len()).finish()
    }
}

impl PartialEq for Extensions {
    fn eq(&self, other: &Self) -> bool {
        self.0.len() == other.0.len()
            && self.0.iter().all(|(key, value)| {
                other.0.get(key).is_some_and(|theirs| {
                    std::ptr::addr_eq(Arc::as_ptr(&value.value), Arc::as_ptr(&theirs.value))
                })
            })
    }
}

impl Eq for Extensions {}

#[cfg(feature = "embedded-node")]
mod embedded_table {
    use super::*;

    /// DefraDB's `Node` has no extension field, so a node's extensions live in a
    /// process table keyed by its address. Each entry holds a `Weak` to its node:
    /// a live `Weak` keeps the node's allocation, so no other node can be
    /// allocated at that address while the entry exists. Once the node's last
    /// strong reference drops, its entry is removed, with its values, on the next
    /// attachment.
    struct Slots {
        node: Weak<EmbeddedNode>,
        values: Extensions,
    }

    fn table() -> &'static Mutex<RapidHashMap<usize, Slots>> {
        static TABLE: OnceLock<Mutex<RapidHashMap<usize, Slots>>> = OnceLock::new();
        TABLE.get_or_init(|| Mutex::new(RapidHashMap::new()))
    }

    fn key(node: &EmbeddedNode) -> usize {
        node as *const EmbeddedNode as usize
    }

    #[cfg(test)]
    fn attach<T>(node: &Arc<EmbeddedNode>, value: Arc<T>) -> Result<(), ExtensionError>
    where
        T: Any + Send + Sync,
    {
        attach_all(node, &Extensions::of(value))
    }

    pub(crate) fn attach_all(
        node: &Arc<EmbeddedNode>,
        extensions: &Extensions,
    ) -> Result<(), ExtensionError> {
        let (dead, attached) = {
            let mut table = table()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let dead = take_dead(&mut table);
            let slots = table.entry(key(node)).or_insert_with(|| Slots {
                node: Arc::downgrade(node),
                values: Extensions::default(),
            });
            (dead, slots.values.attach_all(extensions))
        };
        drop(dead);
        attached
    }

    /// The node's one `T`, attached on first use. The table lock is held across
    /// the lookup and the attachment, so every caller on the same node receives
    /// the same value.
    pub fn attached_or_default<T>(node: &Arc<EmbeddedNode>) -> Arc<T>
    where
        T: Any + Default + Send + Sync,
    {
        let (dead, value) = {
            let mut table = table()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let dead = take_dead(&mut table);
            let slots = table.entry(key(node)).or_insert_with(|| Slots {
                node: Arc::downgrade(node),
                values: Extensions::default(),
            });
            let value = slots.values.get::<T>().unwrap_or_else(|| {
                let value = Arc::new(T::default());
                slots.values.0.insert(
                    TypeId::of::<T>(),
                    Slot {
                        value: Arc::clone(&value) as Arc<dyn Any + Send + Sync>,
                        type_name: std::any::type_name::<T>(),
                    },
                );
                value
            });
            (dead, value)
        };
        drop(dead);
        value
    }

    pub fn attached<T>(node: &EmbeddedNode) -> Option<Arc<T>>
    where
        T: Any + Send + Sync,
    {
        let table = table()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let slots = table.get(&key(node))?;
        if slots.node.strong_count() == 0 {
            return None;
        }
        slots.values.get::<T>()
    }

    fn take_dead(table: &mut RapidHashMap<usize, Slots>) -> Vec<Slots> {
        let dead_keys = table
            .iter()
            .filter(|(_, slots)| slots.node.strong_count() == 0)
            .map(|(key, _)| *key)
            .collect::<Vec<_>>();
        dead_keys
            .into_iter()
            .filter_map(|key| table.remove(&key))
            .collect()
    }

    /// Per-key async mutexes of one node, one table per `Tag`.
    pub struct KeyedGates<Tag>(
        Mutex<RapidHashMap<String, Weak<nuclei::sync::Mutex<()>>>>,
        std::marker::PhantomData<fn() -> Tag>,
    );

    impl<Tag> Default for KeyedGates<Tag> {
        fn default() -> Self {
            Self(Mutex::new(RapidHashMap::new()), std::marker::PhantomData)
        }
    }

    /// The mutex for `key` on this node; every caller of one key shares it while any holds it.
    pub fn keyed_gate<Tag>(node: &Arc<EmbeddedNode>, key: &str) -> Arc<nuclei::sync::Mutex<()>>
    where
        Tag: 'static,
    {
        let gates = attached_or_default::<KeyedGates<Tag>>(node);
        let mut gates = gates
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(gate) = gates.get(key).and_then(Weak::upgrade) {
            return gate;
        }
        gates.retain(|_, gate| gate.strong_count() > 0);
        let gate = Arc::new(nuclei::sync::Mutex::new(()));
        gates.insert(key.to_owned(), Arc::downgrade(&gate));
        gate
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        struct Marker(&'static str);

        async fn node() -> Arc<EmbeddedNode> {
            Arc::new(EmbeddedNode::builder().build().await.unwrap())
        }

        #[nuclei::test]
        async fn two_nodes_in_one_process_hold_their_own_values() {
            let first = node().await;
            let second = node().await;
            let unattached = node().await;
            attach(&first, Arc::new(Marker("first"))).unwrap();
            attach(&second, Arc::new(Marker("second"))).unwrap();

            assert_eq!(attached::<Marker>(&first).unwrap().0, "first");
            assert_eq!(attached::<Marker>(&second).unwrap().0, "second");
            assert!(attached::<Marker>(&unattached).is_none());
        }

        #[nuclei::test]
        async fn a_node_keeps_the_value_it_was_built_with() {
            let node = node().await;
            let value = Arc::new(Marker("composed"));
            attach(&node, Arc::clone(&value)).unwrap();
            attach(&node, Arc::clone(&value)).unwrap();
            assert!(matches!(
                attach(&node, Arc::new(Marker("other"))),
                Err(ExtensionError::AlreadyAttached { .. })
            ));
            assert_eq!(attached::<Marker>(&node).unwrap().0, "composed");
        }

        #[derive(Default)]
        struct State;

        #[nuclei::test]
        async fn every_caller_on_a_node_shares_its_default_state() {
            let first = node().await;
            let second = node().await;
            let shared = attached_or_default::<State>(&first);
            assert!(Arc::ptr_eq(&shared, &attached_or_default::<State>(&first)));
            assert!(Arc::ptr_eq(&shared, &attached::<State>(&first).unwrap()));
            assert!(!Arc::ptr_eq(
                &shared,
                &attached_or_default::<State>(&second)
            ));
        }

        #[nuclei::test]
        async fn a_dropped_nodes_values_are_released() {
            let node = node().await;
            let value = Arc::new(Marker("released"));
            attach(&node, Arc::clone(&value)).unwrap();
            drop(node);
            let next = self::node().await;
            attach(&next, Arc::new(Marker("next"))).unwrap();
            assert_eq!(Arc::strong_count(&value), 1);
        }
    }
}

#[cfg(feature = "embedded-node")]
pub(crate) use embedded_table::attach_all;
#[cfg(feature = "embedded-node")]
pub use embedded_table::{attached, attached_or_default, keyed_gate, KeyedGates};
