use core_foundation::{base::TCFType, data::CFData, dictionary::CFDictionary, string::CFString};
use security_framework::{
    access_control::{ProtectionMode, SecAccessControl},
    base::Result,
    passwords::{delete_generic_password, get_generic_password},
};
use security_framework_sys::item::{
    kSecAttrAccessControl, kSecAttrAccount, kSecAttrService, kSecClass, kSecClassGenericPassword,
    kSecValueData,
};
use zeroize::Zeroizing;

pub(crate) fn add(service: &str, label: &str, secret: &[u8]) -> Result<()> {
    let protection = SecAccessControl::create_with_protection(
        Some(ProtectionMode::AccessibleWhenUnlockedThisDeviceOnly),
        0,
    )?;
    // Security.framework owns these constant strings for the process lifetime.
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
    // SecItemAdd borrows the live dictionary. A null result requests no returned item.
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

pub(crate) fn load(service: &str, label: &str) -> Result<Zeroizing<Vec<u8>>> {
    get_generic_password(service, label).map(Zeroizing::new)
}

pub(crate) fn delete(service: &str, label: &str) -> Result<()> {
    match delete_generic_password(service, label) {
        Err(error) if error.code() == crate::identity::macos::ERR_SEC_ITEM_NOT_FOUND => Ok(()),
        result => result,
    }
}

#[cfg(not(any(test, feature = "test-home-guard")))]
const PRINCIPAL: &str = "com.source-inc.gents.client-principal";
#[cfg(any(test, feature = "test-home-guard"))]
const PRINCIPAL: &str = "com.source-inc.gents.test.client-principal";

pub(crate) fn principal(
    path: &std::path::Path,
    create: bool,
) -> anyhow::Result<identity::RawIdentity> {
    use crate::identity::{publish_private_key_file, read_private_key_file};
    use crypto::Key as _;
    use identity::RawIdentity;

    let existing = read_private_key_file(path)?;
    if existing.is_none() && create {
        let label = uuid::Uuid::new_v4();
        let private = crypto::generate_ed25519()?;
        add(PRINCIPAL, &label.to_string(), private.raw())?;
        if publish_private_key_file(path, label.as_bytes())? {
            return Ok(RawIdentity::from_private_key(private)?);
        }
        delete(PRINCIPAL, &label.to_string())?;
    }
    let bytes = match existing {
        Some(bytes) => bytes,
        None => read_private_key_file(path)?
            .ok_or_else(|| anyhow::anyhow!("client signing key reference is missing"))?,
    };
    let label = uuid::Uuid::from_slice(&bytes).map_err(|_| {
        anyhow::anyhow!("iOS requires a Keychain signing key. Choose a fresh client folder.")
    })?;
    let secret = load(PRINCIPAL, &label.to_string())?;
    Ok(RawIdentity::from_bytes(crypto::KeyType::Ed25519, &secret)?)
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
        let label = uuid::Uuid::from_slice(&reference).unwrap();
        assert_eq!(
            principal(&path, false).unwrap().did().unwrap().to_string(),
            did
        );
        delete(PRINCIPAL, &label.to_string()).unwrap();
        assert!(principal(&path, true).is_err());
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
