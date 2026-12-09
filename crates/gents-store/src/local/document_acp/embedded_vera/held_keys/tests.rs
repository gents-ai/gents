use super::{load, Held, Place};
use crate::local::document_acp::{DocumentAcpError, HeldKeys};
use crate::local::store_key::StoreKey;

fn held() -> Held {
    Held {
        device: vera_embedded::DeviceKey::generate().unwrap(),
    }
}

#[test]
fn a_sealed_device_key_reopens_with_the_store_key_alone() {
    let root = tempfile::tempdir().unwrap();
    let key = StoreKey::from_host(&[3; 32]).unwrap();
    let kept = held();
    let held = Place::of(&key, root.path()).unwrap().keep(&kept).unwrap();
    assert_eq!(held, HeldKeys::Sealed);

    let reopened = load(held, &key, root.path()).unwrap();
    assert_eq!(reopened.device.public_key(), kept.device.public_key());

    let other = StoreKey::from_host(&[4; 32]).unwrap();
    assert!(matches!(
        load(held, &other, root.path()),
        Err(DocumentAcpError::KeysUnreadable(_))
    ));
}

#[test]
fn a_sealed_device_key_stays_out_of_plain_files() {
    let root = tempfile::tempdir().unwrap();
    let key = StoreKey::from_host(&[5; 32]).unwrap();
    let kept = held();
    Place::of(&key, root.path()).unwrap().keep(&kept).unwrap();
    let device = kept.device.encode();
    for entry in walkdir(root.path()) {
        let bytes = std::fs::read(&entry).unwrap();
        assert!(
            !bytes
                .windows(device.len())
                .any(|window| window == &device[..]),
            "{} holds the device key",
            entry.display()
        );
    }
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
        &[0, 0, 0, 1, 7][..],
        &[[0, 0, 0, 32].as_slice(), &[1; 32], &[0]].concat()[..],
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
