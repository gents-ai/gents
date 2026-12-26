#[cfg(target_os = "macos")]
use std::sync::Arc;

#[cfg(target_os = "macos")]
use defra_core::signing::{RemoteSigner, SignFailure};
#[cfg(target_os = "macos")]
use defra_core::signing::{SigningConfig, SigningKeyType};
#[cfg(target_os = "macos")]
use identity::RawIdentity;

#[cfg(target_os = "macos")]
use super::{lowercase_hex, IdentityKeyUnavailable};
use super::{IdentityError, KeyIdentity, RegisteredIdentity, Result, ServiceAccount};

pub fn load_or_create_macos_secure_enclave_identity(
    label: &str,
    service_account: Option<ServiceAccount>,
) -> Result<RegisteredIdentity> {
    register_macos_secure_enclave_identity(label, true, service_account)
}

pub fn load_macos_secure_enclave_identity(
    label: &str,
    service_account: Option<ServiceAccount>,
) -> Result<RegisteredIdentity> {
    register_macos_secure_enclave_identity(label, false, service_account)
}

pub fn load_or_create_macos_keychain_identity(
    label: &str,
    service_account: Option<ServiceAccount>,
) -> Result<KeyIdentity> {
    register_macos_keychain_identity(MacosKeychain::Login, label, true, service_account)
}

pub fn load_macos_keychain_identity(
    label: &str,
    service_account: Option<ServiceAccount>,
) -> Result<KeyIdentity> {
    register_macos_keychain_identity(MacosKeychain::Login, label, false, service_account)
}

/// Loads or creates a software Ed25519 identity in `/Library/Keychains/System.keychain`.
///
/// The System keychain is shared across local macOS accounts and grants access
/// by trusted executable (`current_exe()`), not per-user Unix permissions; use
/// this backend only on single-user or dedicated daemon hosts.
pub fn load_or_create_macos_system_keychain_identity(
    label: &str,
    service_account: Option<ServiceAccount>,
) -> Result<KeyIdentity> {
    register_macos_keychain_identity(MacosKeychain::System, label, true, service_account)
}

/// Loads an existing software Ed25519 identity from `/Library/Keychains/System.keychain`.
pub fn load_macos_system_keychain_identity(
    label: &str,
    service_account: Option<ServiceAccount>,
) -> Result<KeyIdentity> {
    register_macos_keychain_identity(MacosKeychain::System, label, false, service_account)
}

/// Reads the item [`load_macos_keychain_identity`] reads and stops there: it
/// never creates, writes or registers a key, so a caller may ask whether the
/// item is readable before anything holds a lock or a port.
#[cfg(target_os = "macos")]
pub fn probe_macos_keychain_identity(label: &str) -> Result<()> {
    load_or_create_macos_keychain_raw_identity(MacosKeychain::Login, label, false).map(|_| ())
}

#[cfg(target_os = "macos")]
pub fn probe_macos_system_keychain_identity(label: &str) -> Result<()> {
    load_or_create_macos_keychain_raw_identity(MacosKeychain::System, label, false).map(|_| ())
}

#[cfg(not(target_os = "macos"))]
pub fn probe_macos_keychain_identity(_label: &str) -> Result<()> {
    Err(IdentityError::KeychainUnavailable)
}

#[cfg(not(target_os = "macos"))]
pub fn probe_macos_system_keychain_identity(_label: &str) -> Result<()> {
    Err(IdentityError::SystemKeychainUnavailable)
}

/// The only Keychain status that proves an item is absent; every other
/// failure leaves the item possibly intact.
pub(crate) const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
#[cfg(target_os = "macos")]
const SYSTEM_KEYCHAIN_PATH: &str = "/Library/Keychains/System.keychain";
#[cfg(target_os = "macos")]
const ERR_SEC_MISSING_ENTITLEMENT: i32 = -34018;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MacosKeychain {
    Login,
    System,
}

#[cfg(target_os = "macos")]
impl MacosKeychain {
    const fn path(self) -> Option<&'static str> {
        match self {
            Self::Login => None,
            Self::System => Some(SYSTEM_KEYCHAIN_PATH),
        }
    }
}

#[cfg(target_os = "macos")]
fn register_macos_secure_enclave_identity(
    label: &str,
    create_if_missing: bool,
    service_account: Option<ServiceAccount>,
) -> Result<RegisteredIdentity> {
    let signer = MacosSecureEnclaveSigner::load(label, create_if_missing)?;
    let did = signer.did.clone();
    let public_key_bytes = signer.public_key_bytes.clone();
    defra_core::signing::store_identity(
        &did,
        SigningConfig {
            key_type: SigningKeyType::Secp256r1,
            private_key_bytes: Vec::new(),
            public_key_bytes: public_key_bytes.clone(),
            public_key_hex: lowercase_hex(&public_key_bytes),
            remote_signer: Some(Arc::new(signer)),
            signing_authorization: None,
        },
    )?;
    RegisteredIdentity::from_registered_did(did, service_account)
}

#[cfg(not(target_os = "macos"))]
fn register_macos_secure_enclave_identity(
    _label: &str,
    _create_if_missing: bool,
    _service_account: Option<ServiceAccount>,
) -> Result<RegisteredIdentity> {
    Err(IdentityError::SecureEnclaveUnavailable)
}

#[cfg(target_os = "macos")]
fn register_macos_keychain_identity(
    keychain: MacosKeychain,
    label: &str,
    create_if_missing: bool,
    service_account: Option<ServiceAccount>,
) -> Result<KeyIdentity> {
    let identity = load_or_create_macos_keychain_raw_identity(keychain, label, create_if_missing)?;
    KeyIdentity::from_raw_identity(identity, service_account)
}

#[cfg(not(target_os = "macos"))]
fn register_macos_keychain_identity(
    keychain: MacosKeychain,
    _label: &str,
    _create_if_missing: bool,
    _service_account: Option<ServiceAccount>,
) -> Result<KeyIdentity> {
    Err(match keychain {
        MacosKeychain::Login => IdentityError::KeychainUnavailable,
        MacosKeychain::System => IdentityError::SystemKeychainUnavailable,
    })
}

#[cfg(target_os = "macos")]
fn load_or_create_macos_keychain_raw_identity(
    keychain: MacosKeychain,
    label: &str,
    create_if_missing: bool,
) -> Result<RawIdentity> {
    use crypto::Key as _;

    match macos_keychain_find_in(keychain, MACOS_KEYCHAIN_SERVICE, label)? {
        Ok(password) => {
            RawIdentity::from_bytes(crypto::KeyType::Ed25519, &password).map_err(|source| {
                IdentityError::LoadKeychainIdentity {
                    label: label.to_owned(),
                    source,
                }
            })
        }
        Err(ERR_SEC_ITEM_NOT_FOUND) => {
            if !create_if_missing {
                return Err(IdentityError::KeychainIdentityNotFound {
                    label: label.to_owned(),
                });
            }
            let private_key = crypto::generate_ed25519()?;
            let bytes = private_key.raw();
            match macos_keychain_add_in(keychain, MACOS_KEYCHAIN_SERVICE, label, bytes) {
                Ok(()) => RawIdentity::from_private_key(private_key).map_err(|source| {
                    IdentityError::ConstructKeychainIdentity {
                        label: label.to_owned(),
                        source,
                    }
                }),
                Err(IdentityError::Keychain(error))
                    if error.code() == security_framework_sys::base::errSecDuplicateItem =>
                {
                    match macos_keychain_find_in(keychain, MACOS_KEYCHAIN_SERVICE, label)? {
                        Ok(password) => {
                            RawIdentity::from_bytes(crypto::KeyType::Ed25519, &password).map_err(
                                |source| IdentityError::LoadKeychainIdentity {
                                    label: label.to_owned(),
                                    source,
                                },
                            )
                        }
                        Err(code) => Err(IdentityError::KeychainReadFailed {
                            label: label.to_owned(),
                            source: IdentityKeyUnavailable {
                                label: label.to_owned(),
                                code,
                            },
                        }),
                    }
                }
                Err(source) => Err(IdentityError::StoreKeychainIdentity {
                    label: label.to_owned(),
                    source: Box::new(source),
                }),
            }
        }
        Err(code) => Err(IdentityError::KeychainReadFailed {
            label: label.to_owned(),
            source: IdentityKeyUnavailable {
                label: label.to_owned(),
                code,
            },
        }),
    }
}

#[cfg(target_os = "macos")]
fn open_macos_keychain(
    keychain: MacosKeychain,
) -> Result<security_framework::os::macos::keychain::SecKeychain> {
    use security_framework::os::macos::keychain::SecKeychain;

    match keychain.path() {
        Some(path) => SecKeychain::open(path).map_err(IdentityError::SystemKeychain),
        None => SecKeychain::default().map_err(IdentityError::DefaultKeychain),
    }
}

#[cfg(target_os = "macos")]
fn macos_keychain_find_in(
    keychain: MacosKeychain,
    service: &str,
    label: &str,
) -> Result<std::result::Result<zeroize::Zeroizing<Vec<u8>>, i32>> {
    let keychain = open_macos_keychain(keychain)?;
    Ok(match keychain.find_generic_password(service, label) {
        Ok((password, _)) => Ok(zeroize::Zeroizing::new(password.as_ref().to_vec())),
        Err(error) => Err(error.code()),
    })
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_keychain_find(
    service: &str,
    label: &str,
) -> Result<std::result::Result<zeroize::Zeroizing<Vec<u8>>, i32>> {
    macos_keychain_find_in(MacosKeychain::Login, service, label)
}

#[cfg(target_os = "macos")]
fn macos_keychain_add_in(
    keychain: MacosKeychain,
    service: &str,
    label: &str,
    secret: &[u8],
) -> Result<()> {
    match keychain {
        MacosKeychain::Login => {
            let keychain = open_macos_keychain(MacosKeychain::Login)?;
            keychain
                .add_generic_password(service, label, secret)
                .map_err(IdentityError::Keychain)
        }
        MacosKeychain::System => {
            let access = build_system_keychain_access(service)?;
            let keychain = open_macos_keychain(MacosKeychain::System)?;
            create_generic_password_with_access(&keychain, &access, service, label, secret)
        }
    }
}

#[cfg(target_os = "macos")]
type SecTrustedApplicationRef = *mut std::ffi::c_void;

// FourCC constants from `<Security/SecKeychainItem.h>`.
#[cfg(target_os = "macos")]
const K_SEC_GENERIC_PASSWORD_ITEM_CLASS: u32 = u32::from_be_bytes(*b"genp");
#[cfg(target_os = "macos")]
const K_SEC_SERVICE_ITEM_ATTR: u32 = u32::from_be_bytes(*b"svce");
#[cfg(target_os = "macos")]
const K_SEC_ACCOUNT_ITEM_ATTR: u32 = u32::from_be_bytes(*b"acct");
#[cfg(target_os = "macos")]
const K_SEC_LABEL_ITEM_ATTR: u32 = u32::from_be_bytes(*b"labl");

#[cfg(target_os = "macos")]
#[allow(non_snake_case)]
extern "C" {
    fn SecTrustedApplicationCreateFromPath(
        path: *const std::ffi::c_char,
        app: *mut SecTrustedApplicationRef,
    ) -> i32;
    fn SecAccessCreate(
        descriptor: core_foundation::base::CFTypeRef,
        trustedlist: core_foundation::base::CFTypeRef,
        access: *mut security_framework_sys::base::SecAccessRef,
    ) -> i32;
    fn SecKeychainItemCreateFromContent(
        itemClass: u32,
        attrList: *mut security_framework_sys::base::SecKeychainAttributeList,
        length: u32,
        data: *const std::ffi::c_void,
        keychainRef: security_framework_sys::base::SecKeychainRef,
        initialAccess: security_framework_sys::base::SecAccessRef,
        itemRef: *mut security_framework_sys::base::SecKeychainItemRef,
    ) -> i32;
}

#[cfg(target_os = "macos")]
fn build_system_keychain_access(
    service: &str,
) -> Result<security_framework::os::macos::access::SecAccess> {
    use core_foundation::array::CFArray;
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::string::CFString;
    use security_framework::base::Error as SecurityError;
    use security_framework::os::macos::access::SecAccess;
    use security_framework_sys::base::{errSecInternalComponent, errSecSuccess};
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::ptr;

    let executable = std::env::current_exe().map_err(IdentityError::SystemKeychainExecutable)?;
    let executable = CString::new(executable.as_os_str().as_bytes())
        .map_err(|_| IdentityError::SystemKeychainExecutablePath)?;
    let mut trusted_application = ptr::null_mut();
    let status = unsafe {
        SecTrustedApplicationCreateFromPath(executable.as_ptr(), &mut trusted_application)
    };
    if status != errSecSuccess {
        return Err(IdentityError::Keychain(SecurityError::from_code(status)));
    }
    if trusted_application.is_null() {
        return Err(IdentityError::Keychain(SecurityError::from_code(
            errSecInternalComponent,
        )));
    }
    let trusted_application = unsafe { CFType::wrap_under_create_rule(trusted_application.cast()) };

    let trusted = CFArray::from_CFTypes(&[trusted_application]);
    let descriptor = CFString::new(service);
    let mut access = ptr::null_mut();
    let status = unsafe {
        SecAccessCreate(
            descriptor.as_CFTypeRef(),
            trusted.as_CFTypeRef(),
            &mut access,
        )
    };
    if status != errSecSuccess {
        return Err(IdentityError::Keychain(SecurityError::from_code(status)));
    }
    if access.is_null() {
        return Err(IdentityError::Keychain(SecurityError::from_code(
            errSecInternalComponent,
        )));
    }
    Ok(unsafe { SecAccess::wrap_under_create_rule(access) })
}

#[cfg(target_os = "macos")]
fn create_generic_password_with_access(
    keychain: &security_framework::os::macos::keychain::SecKeychain,
    access: &security_framework::os::macos::access::SecAccess,
    service: &str,
    label: &str,
    secret: &[u8],
) -> Result<()> {
    use core_foundation::base::TCFType;
    use security_framework::base::Error as SecurityError;
    use security_framework_sys::base::{
        errSecParam, errSecSuccess, SecKeychainAttribute, SecKeychainAttributeList,
    };
    use std::ptr;

    let service_len = u32::try_from(service.len())
        .map_err(|_| IdentityError::Keychain(SecurityError::from_code(errSecParam)))?;
    let label_len = u32::try_from(label.len())
        .map_err(|_| IdentityError::Keychain(SecurityError::from_code(errSecParam)))?;
    let secret_len = u32::try_from(secret.len())
        .map_err(|_| IdentityError::Keychain(SecurityError::from_code(errSecParam)))?;

    let mut attrs = [
        SecKeychainAttribute {
            tag: K_SEC_SERVICE_ITEM_ATTR,
            length: service_len,
            data: service.as_ptr().cast_mut().cast(),
        },
        SecKeychainAttribute {
            tag: K_SEC_ACCOUNT_ITEM_ATTR,
            length: label_len,
            data: label.as_ptr().cast_mut().cast(),
        },
        SecKeychainAttribute {
            tag: K_SEC_LABEL_ITEM_ATTR,
            length: service_len,
            data: service.as_ptr().cast_mut().cast(),
        },
    ];
    let mut attr_list = SecKeychainAttributeList {
        count: attrs.len() as u32,
        attr: attrs.as_mut_ptr(),
    };
    let status = unsafe {
        SecKeychainItemCreateFromContent(
            K_SEC_GENERIC_PASSWORD_ITEM_CLASS,
            &mut attr_list,
            secret_len,
            secret.as_ptr().cast(),
            keychain.as_concrete_TypeRef(),
            access.as_concrete_TypeRef(),
            ptr::null_mut(),
        )
    };
    if status != errSecSuccess {
        return Err(IdentityError::Keychain(SecurityError::from_code(status)));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_keychain_set(service: &str, label: &str, secret: &[u8]) -> Result<()> {
    open_macos_keychain(MacosKeychain::Login)?
        .set_generic_password(service, label, secret)
        .map_err(IdentityError::Keychain)
}

/// `security-framework` discards `SecKeychainItemDelete`'s status, so
/// deletion is complete only after a fresh lookup returns `errSecItemNotFound`.
#[cfg(target_os = "macos")]
pub(crate) fn macos_keychain_delete(service: &str, label: &str) -> Result<()> {
    let keychain = open_macos_keychain(MacosKeychain::Login)?;
    match keychain.find_generic_password(service, label) {
        Ok((_, item)) => {
            item.delete();
            match macos_keychain_find_in(MacosKeychain::Login, service, label)? {
                Err(ERR_SEC_ITEM_NOT_FOUND) => Ok(()),
                Err(code) => Err(IdentityError::KeychainVerifyFailed {
                    label: label.to_owned(),
                    code,
                }),
                Ok(_) => Err(IdentityError::KeychainStillPresent {
                    label: label.to_owned(),
                }),
            }
        }
        Err(error) if error.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(()),
        Err(error) => Err(IdentityError::Keychain(error)),
    }
}

/// Test builds (see `store::local::home::refuse_real_gents_home`) address
/// their own Keychain service, so no test can read or replace an operator's
/// identity item, whatever label it names.
#[cfg(all(target_os = "macos", not(any(test, feature = "test-home-guard"))))]
const MACOS_KEYCHAIN_SERVICE: &str = "com.source-inc.gents.identity";
#[cfg(all(target_os = "macos", any(test, feature = "test-home-guard")))]
const MACOS_KEYCHAIN_SERVICE: &str = "com.source-inc.gents.test.identity";

#[cfg(target_os = "macos")]
#[derive(Debug)]
struct MacosSecureEnclaveSigner {
    label: String,
    key: security_framework::key::SecKey,
    did: String,
    public_key_bytes: Vec<u8>,
}

#[cfg(target_os = "macos")]
impl MacosSecureEnclaveSigner {
    fn load(label: &str, create_if_missing: bool) -> Result<Self> {
        let key = match find_macos_secure_enclave_key(label)? {
            Some(key) => key,
            None if create_if_missing => create_macos_secure_enclave_key(label)?,
            None => {
                return Err(IdentityError::SecureEnclaveKeyNotFound {
                    label: label.to_owned(),
                })
            }
        };
        let public_key_bytes = public_key_bytes_for_sec_key(&key).map_err(|source| {
            IdentityError::SecureEnclavePublicKey {
                label: label.to_owned(),
                source: Box::new(source),
            }
        })?;
        let did = did_for_secp256r1_public_key(&public_key_bytes).map_err(|source| {
            IdentityError::SecureEnclaveDid {
                label: label.to_owned(),
                source: Box::new(source),
            }
        })?;
        Ok(Self {
            label: label.to_string(),
            key,
            did,
            public_key_bytes,
        })
    }
}

#[cfg(target_os = "macos")]
impl RemoteSigner for MacosSecureEnclaveSigner {
    fn sign_sync(
        &self,
        data: &[u8],
        _authorization: Option<&defra_core::signing::SigningAuthorization>,
    ) -> defra_core::Result<Vec<u8>> {
        self.key
            .create_signature(
                security_framework::key::Algorithm::ECDSASignatureMessageX962SHA256,
                data,
            )
            .map_err(|error| {
                SignFailure::refused(format!(
                    "Secure Enclave signing failed for label {}: {error}",
                    self.label
                ))
                .into()
            })
    }
}

#[cfg(target_os = "macos")]
fn find_macos_secure_enclave_key(label: &str) -> Result<Option<security_framework::key::SecKey>> {
    use security_framework::item::{ItemSearchOptions, KeyClass, Reference, SearchResult};

    let mut search = ItemSearchOptions::new();
    search
        .key_class(KeyClass::private())
        .label(label)
        .ignore_legacy_keychains()
        .load_refs(true)
        .limit(2);
    let keys = match search.search() {
        Ok(keys) => keys,
        Err(error) if error.code() == ERR_SEC_ITEM_NOT_FOUND => {
            return Ok(None);
        }
        Err(error) if error.code() == ERR_SEC_MISSING_ENTITLEMENT => {
            return Err(missing_secure_enclave_entitlement_error(label));
        }
        Err(error) => {
            return Err(IdentityError::SearchSecureEnclaveKey {
                label: label.to_owned(),
                source: IdentityKeyUnavailable {
                    label: label.to_owned(),
                    code: error.code(),
                },
            });
        }
    };
    let mut matches = keys.into_iter().filter_map(|item| match item {
        SearchResult::Ref(Reference::Key(key)) => Some(key),
        _ => None,
    });
    let first = matches.next();
    if matches.next().is_some() {
        return Err(IdentityError::MultipleSecureEnclaveKeys {
            label: label.to_owned(),
        });
    }
    Ok(first)
}

#[cfg(target_os = "macos")]
fn create_macos_secure_enclave_key(label: &str) -> Result<security_framework::key::SecKey> {
    use security_framework::access_control::SecAccessControl;
    use security_framework::item::Location;
    use security_framework::key::{GenerateKeyOptions, KeyType, SecKey, Token};
    use security_framework::passwords_options::AccessControlOptions;

    let access_control =
        SecAccessControl::create_with_flags(AccessControlOptions::PRIVATE_KEY_USAGE.bits())
            .map_err(IdentityError::SecureEnclaveAccessControl)?;
    let mut options = GenerateKeyOptions::default();
    options
        .set_key_type(KeyType::ec())
        .set_size_in_bits(256)
        .set_label(label)
        .set_access_control(access_control)
        .set_token(Token::SecureEnclave)
        .set_location(Location::DataProtectionKeychain);
    match SecKey::new(&options) {
        Ok(key) => Ok(key),
        Err(error) if error.code() == ERR_SEC_MISSING_ENTITLEMENT as isize => {
            Err(missing_secure_enclave_entitlement_error(label))
        }
        Err(error) => Err(IdentityError::CreateSecureEnclaveKey {
            label: label.to_owned(),
            error: error.to_string(),
        }),
    }
}

#[cfg(target_os = "macos")]
fn missing_secure_enclave_entitlement_error(label: &str) -> IdentityError {
    IdentityError::SecureEnclaveEntitlement {
        label: label.to_owned(),
    }
}

#[cfg(target_os = "macos")]
fn public_key_bytes_for_sec_key(key: &security_framework::key::SecKey) -> Result<Vec<u8>> {
    let public_key = key
        .public_key()
        .ok_or(IdentityError::SecureEnclaveNoPublicKey)?;
    let data = public_key
        .external_representation()
        .ok_or(IdentityError::SecureEnclaveNotExportable)?;
    Ok(data.to_vec())
}

#[cfg(target_os = "macos")]
fn did_for_secp256r1_public_key(public_key_bytes: &[u8]) -> Result<String> {
    let public_key = crypto::public_key_from_bytes(crypto::KeyType::Secp256r1, public_key_bytes)?;
    Ok(public_key.did()?)
}

#[cfg(all(test, target_os = "macos"))]
mod macos_system_keychain_tests {
    use super::*;
    use core_foundation::base::TCFType as _;
    use std::os::unix::ffi::OsStrExt as _;

    #[allow(non_snake_case)]
    extern "C" {
        fn SecKeychainGetPath(
            keychain: security_framework_sys::base::SecKeychainRef,
            length: *mut u32,
            path: *mut std::ffi::c_char,
        ) -> i32;
    }

    fn opened_path(keychain: MacosKeychain) -> std::path::PathBuf {
        let keychain = open_macos_keychain(keychain).unwrap();
        let mut path = [0_u8; 1024];
        let mut length = path.len() as u32;
        let status = unsafe {
            SecKeychainGetPath(
                keychain.as_concrete_TypeRef(),
                &mut length,
                path.as_mut_ptr().cast(),
            )
        };
        assert_eq!(status, security_framework_sys::base::errSecSuccess);
        std::ffi::OsStr::from_bytes(&path[..length as usize]).into()
    }

    #[test]
    fn system_keychain_path_and_readonly_probe() {
        let system = std::path::Path::new("/Library/Keychains/System.keychain");
        assert_eq!(opened_path(MacosKeychain::System), system);
        assert_eq!(MacosKeychain::Login.path(), None);
        assert_eq!(
            MacosKeychain::System.path(),
            Some("/Library/Keychains/System.keychain")
        );
        let missing = format!("gents-nonexistent-system-probe-{}", std::process::id());
        let err = probe_macos_system_keychain_identity(&missing)
            .expect_err("probing an absent System keychain label must fail");
        assert!(
            matches!(err, IdentityError::KeychainIdentityNotFound { .. }),
            "expected KeychainIdentityNotFound from System.keychain probe, got: {err:?}"
        );
    }

    #[test]
    fn system_keychain_access_builder_succeeds_for_current_executable() {
        let _access = build_system_keychain_access(MACOS_KEYCHAIN_SERVICE)
            .expect("SecAccess construction for current_exe should succeed");
    }
}
