use std::net::{Ipv4Addr, SocketAddr};

use super::{load, Held, Place};
use crate::local::document_acp::{DocumentAcpError, HeldKeys};
use crate::local::store_key::StoreKey;

const DEVICE: &str = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";

fn dealt() -> vera_embedded::SoloDeployment {
    super::super::deployment(DEVICE, None, None, false)
        .deal(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .unwrap()
}

fn held(deployment: Option<vera_embedded::SoloDeployment>) -> Held {
    Held {
        device: vera_embedded::DeviceKey::generate().unwrap(),
        deployment,
    }
}

#[test]
fn sealed_keys_reopen_with_the_store_key_alone() {
    let root = tempfile::tempdir().unwrap();
    let key = StoreKey::from_host(&[3; 32]).unwrap();
    let kept = held(Some(dealt()));
    let deployment = kept.deployment.as_ref().unwrap();
    let held = Place::of(&key, root.path()).unwrap().keep(&kept).unwrap();
    assert_eq!(held, HeldKeys::Sealed);

    let reopened = load(held, &key, root.path()).unwrap();
    assert_eq!(reopened.device.public_key(), kept.device.public_key());
    let reopened = reopened.deployment.unwrap();
    assert_eq!(reopened.record(), deployment.record());
    assert_eq!(
        *reopened.keys().validator_key(),
        *deployment.keys().validator_key()
    );
    assert_eq!(*reopened.keys().share(), *deployment.keys().share());

    let other = StoreKey::from_host(&[4; 32]).unwrap();
    assert!(matches!(
        load(held, &other, root.path()),
        Err(DocumentAcpError::KeysUnreadable(_))
    ));
}

#[test]
fn sealed_keys_stay_out_of_plain_files() {
    let root = tempfile::tempdir().unwrap();
    let key = StoreKey::from_host(&[5; 32]).unwrap();
    let kept = held(Some(dealt()));
    Place::of(&key, root.path()).unwrap().keep(&kept).unwrap();
    let validator = kept.deployment.as_ref().unwrap().keys().validator_key();
    let device = kept.device.encode();
    for (name, seed) in [
        ("validator key", validator.as_slice()),
        ("device key", &device[..]),
    ] {
        for entry in walkdir(root.path()) {
            let bytes = std::fs::read(&entry).unwrap();
            assert!(
                !bytes.windows(seed.len()).any(|window| window == seed),
                "{} holds the {name}",
                entry.display()
            );
        }
    }
}

#[test]
fn a_backup_holds_its_device_key_alone() {
    let root = tempfile::tempdir().unwrap();
    let key = StoreKey::from_host(&[7; 32]).unwrap();
    let kept = held(None);
    let held = Place::of(&key, root.path()).unwrap().keep(&kept).unwrap();

    let reopened = load(held, &key, root.path()).unwrap();
    assert_eq!(reopened.device.public_key(), kept.device.public_key());
    assert!(reopened.deployment.is_none());
}

#[test]
fn missing_or_damaged_keys_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let key = StoreKey::from_host(&[6; 32]).unwrap();
    assert!(matches!(
        load(HeldKeys::Sealed, &key, root.path()),
        Err(DocumentAcpError::KeysMissing)
    ));
    assert!(matches!(
        load(HeldKeys::Keychain, &key, root.path()),
        Err(DocumentAcpError::KeysMissing)
    ));
    for damaged in [
        &[][..],
        &[0, 0, 0, 9, 1][..],
        &[0, 0, 0, 1, 7, 0, 0, 0, 0][..],
        &[0, 0, 0, 1, 7][..],
        &[[0, 0, 0, 32].as_slice(), &[1; 32], &[0, 0, 0, 9, 1]].concat()[..],
    ] {
        assert!(matches!(
            super::decode(damaged),
            Err(DocumentAcpError::KeysDamaged)
        ));
    }
}

fn walkdir(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files
}
