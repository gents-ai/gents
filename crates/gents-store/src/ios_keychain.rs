use core_foundation::{base::TCFType, data::CFData, dictionary::CFDictionary, string::CFString};
use security_framework::{
    access_control::{ProtectionMode, SecAccessControl},
    base::Result as KeychainResult,
    passwords::{delete_generic_password, get_generic_password},
};
use security_framework_sys::item::{
    kSecAttrAccessControl, kSecAttrAccount, kSecAttrService, kSecClass, kSecClassGenericPassword,
    kSecValueData,
};
use zeroize::Zeroizing;

pub(crate) fn add(service: &str, label: &str, secret: &[u8]) -> KeychainResult<()> {
    let protection = SecAccessControl::create_with_protection(
        Some(ProtectionMode::AccessibleWhenUnlockedThisDeviceOnly),
        0,
    )?;
    // SAFETY: Security.framework owns these constant strings for the process lifetime.
    let attributes = unsafe {
        CFDictionary::from_CFType_pairs(&[
            (
                CFString::wrap_under_get_rule(kSecClass),
                CFString::wrap_under_get_rule(kSecClassGenericPassword).into_CFType(),
            ),
            (
                CFString::wrap_under_get_rule(kSecAttrAccount),
                CFString::from(label).into_CFType(),
            ),
            (
                CFString::wrap_under_get_rule(kSecAttrService),
                CFString::from(service).into_CFType(),
            ),
            (
                CFString::wrap_under_get_rule(kSecAttrAccessControl),
                protection.into_CFType(),
            ),
            (
                CFString::wrap_under_get_rule(kSecValueData),
                CFData::from_buffer(secret).into_CFType(),
            ),
        ])
    };
    // SAFETY: SecItemAdd borrows the live dictionary. A null result requests no returned item.
    let status = unsafe {
        security_framework_sys::keychain_item::SecItemAdd(
            attributes.as_concrete_TypeRef(),
            std::ptr::null_mut(),
        )
    };
    match status {
        0 => Ok(()),
        code => Err(security_framework::base::Error::from_code(code)),
    }
}

pub(crate) fn load(service: &str, label: &str) -> KeychainResult<Zeroizing<Vec<u8>>> {
    get_generic_password(service, label).map(Zeroizing::new)
}

pub(crate) fn delete(service: &str, label: &str) -> KeychainResult<()> {
    match delete_generic_password(service, label) {
        Err(error) if error.code() == crate::identity::macos::ERR_SEC_ITEM_NOT_FOUND => Ok(()),
        result => result,
    }
}

#[cfg(not(any(test, feature = "test-home-guard")))]
const PRINCIPAL: &str = "com.source-inc.gents.client-principal";
#[cfg(any(test, feature = "test-home-guard"))]
const PRINCIPAL: &str = "com.source-inc.gents.test.client-principal";

use crate::client_journal::principal_identity::custody::{self, PrincipalAction, Publication};
use crate::identity::{
    publish_private_key_file, read_private_key_file, IdentityError, IdentityKeyUnavailable,
};
use crypto::Key as _;
use identity::RawIdentity;
use std::path::Path;

fn reference(path: &Path, create: bool) -> Result<Option<String>, IdentityError> {
    let bytes = read_private_key_file(path)?.map(Zeroizing::new);
    match custody::principal(create, bytes.as_deref().map(Vec::as_slice)) {
        PrincipalAction::Create => Ok(None),
        PrincipalAction::Missing => Err(IdentityError::KeyMissing {
            path: path.to_owned(),
        }),
        PrincipalAction::Invalid => Err(IdentityError::InvalidPrincipalReference {
            path: path.to_owned(),
        }),
        PrincipalAction::Lookup(id) => Ok(Some(id.to_string())),
    }
}

fn lookup(label: String) -> Result<RawIdentity, IdentityError> {
    let secret = load(PRINCIPAL, &label).map_err(|error| {
        if error.code() == crate::identity::macos::ERR_SEC_ITEM_NOT_FOUND {
            IdentityError::KeychainIdentityNotFound {
                label: label.clone(),
            }
        } else {
            IdentityError::KeychainReadFailed {
                label: label.clone(),
                source: IdentityKeyUnavailable {
                    label: label.clone(),
                    code: error.code(),
                },
            }
        }
    })?;
    RawIdentity::from_bytes(crypto::KeyType::Ed25519, &secret)
        .map_err(|source| IdentityError::LoadKeychainIdentity { label, source })
}

pub(crate) fn principal(path: &Path, create: bool) -> Result<RawIdentity, IdentityError> {
    if let Some(label) = reference(path, create)? {
        return lookup(label);
    }
    let id = uuid::Uuid::new_v4();
    let label = id.to_string();
    let private = crypto::generate_ed25519()?;
    let identity = RawIdentity::from_bytes(crypto::KeyType::Ed25519, private.raw())?;
    add(PRINCIPAL, &label, private.raw()).map_err(|source| {
        IdentityError::StoreKeychainIdentity {
            label: label.clone(),
            source: Box::new(source.into()),
        }
    })?;
    let result = publish_private_key_file(path, id.as_bytes());
    match custody::publication(&result) {
        Publication::Retain => Ok(identity),
        Publication::RetainOnError => Err(result.unwrap_err()),
        Publication::Adopt | Publication::Rollback => {
            delete(PRINCIPAL, &label)
                .map_err(|source| IdentityError::DeleteKeychainItem { label, source })?;
            result?;
            principal(path, false)
        }
    }
}

pub(crate) fn delete_principal(path: &Path) -> Result<(), IdentityError> {
    let Some(bytes) = read_private_key_file(path)?.map(Zeroizing::new) else {
        return Ok(());
    };
    if let PrincipalAction::Lookup(id) = custody::principal(false, Some(&bytes)) {
        let label = id.to_string();
        delete(PRINCIPAL, &label)
            .map_err(|source| IdentityError::DeleteKeychainItem { label, source })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reopening_requires_the_original_device_key() {
        use identity::Identity as _;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("principal");
        let did = principal(&path, true).unwrap().did().unwrap().to_string();
        let reference = std::fs::read(&path).unwrap();
        uuid::Uuid::from_slice(&reference).unwrap();
        assert_eq!(
            principal(&path, false).unwrap().did().unwrap().to_string(),
            did
        );
        delete_principal(&path).unwrap();
        assert!(matches!(
            principal(&path, true),
            Err(IdentityError::KeychainIdentityNotFound { .. })
        ));
        assert_eq!(std::fs::read(&path).unwrap(), reference);
    }

    #[test]
    fn generic_password_creation_does_not_replace_an_existing_key() {
        let label = uuid::Uuid::new_v4().to_string();
        add(PRINCIPAL, &label, b"first").unwrap();
        let duplicate = add(PRINCIPAL, &label, b"second").unwrap_err();
        assert_eq!(
            duplicate.code(),
            security_framework_sys::base::errSecDuplicateItem
        );
        assert_eq!(load(PRINCIPAL, &label).unwrap().as_slice(), b"first");
        delete(PRINCIPAL, &label).unwrap();
        assert_eq!(
            load(PRINCIPAL, &label).unwrap_err().code(),
            crate::identity::macos::ERR_SEC_ITEM_NOT_FOUND
        );
    }
}
