//! RFC 9449 DPoP P-256 key pair and ES256 proof signing for Google's token endpoint.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint as _;
use p256::SecretKey;
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest as _, Sha256};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DpopError {
    #[error("DPoP key is missing or malformed")]
    InvalidKey,
    #[error("DPoP key serialization failed")]
    Serialize,
}

/// P-256 private JWK bound to a Google AI Ultra refresh token.
///
/// External premise: Google's DPoP header accepts only the public JWK fields
/// `kty`, `crv`, `x`, `y`; extra fields such as `ext` or `key_ops` are rejected.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EcPrivateJwk {
    pub kty: String,
    pub crv: String,
    pub x: String,
    pub y: String,
    pub d: String,
}

impl std::fmt::Debug for EcPrivateJwk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EcPrivateJwk")
            .field("kty", &self.kty)
            .field("crv", &self.crv)
            .field("x", &self.x)
            .field("y", &self.y)
            .field("d", &"[redacted]")
            .finish()
    }
}

impl EcPrivateJwk {
    pub fn generate() -> Self {
        let secret = loop {
            let mut bytes = [0u8; 32];
            rand::rng().fill_bytes(&mut bytes);
            if let Ok(secret) = SecretKey::from_slice(&bytes) {
                break secret;
            }
        };
        Self::from_secret_key(&secret)
    }

    pub fn from_secret_key(secret: &SecretKey) -> Self {
        let point = secret.public_key().to_encoded_point(false);
        let x = point.x().expect("uncompressed P-256 point has x");
        let y = point.y().expect("uncompressed P-256 point has y");
        let d = secret.to_bytes();
        Self {
            kty: "EC".to_owned(),
            crv: "P-256".to_owned(),
            x: URL_SAFE_NO_PAD.encode(x),
            y: URL_SAFE_NO_PAD.encode(y),
            d: URL_SAFE_NO_PAD.encode(d),
        }
    }

    pub fn from_json(raw: &str) -> Result<Self, DpopError> {
        let parsed: Self = serde_json::from_str(raw).map_err(|_| DpopError::InvalidKey)?;
        parsed.validate()?;
        Ok(parsed)
    }

    pub fn to_json(&self) -> Result<String, DpopError> {
        serde_json::to_string(self).map_err(|_| DpopError::Serialize)
    }

    pub fn validate(&self) -> Result<(), DpopError> {
        if self.kty != "EC"
            || self.crv != "P-256"
            || self.x.is_empty()
            || self.y.is_empty()
            || self.d.is_empty()
        {
            return Err(DpopError::InvalidKey);
        }
        let _ = self.signing_key()?;
        Ok(())
    }

    fn signing_key(&self) -> Result<SigningKey, DpopError> {
        let d = URL_SAFE_NO_PAD
            .decode(&self.d)
            .map_err(|_| DpopError::InvalidKey)?;
        let secret = SecretKey::from_slice(&d).map_err(|_| DpopError::InvalidKey)?;
        Ok(SigningKey::from(&secret))
    }
}

/// Signs an ES256 DPoP proof JWT for a POST request to `htu`.
///
/// External premise: Google requires raw fixed-width `R||S` (64-byte) ECDSA
/// signatures, not ASN.1 DER. `p256::ecdsa::Signature::to_bytes` produces raw
/// `R||S`.
pub fn create_dpop_proof(
    key: &EcPrivateJwk,
    htu: &str,
    jti: &str,
    nonce: Option<&str>,
    iat: i64,
) -> Result<String, DpopError> {
    let signing_key = key.signing_key()?;
    let header = json!({
        "typ": "dpop+jwt",
        "alg": "ES256",
        "jwk": {
            "kty": key.kty,
            "crv": key.crv,
            "x": key.x,
            "y": key.y,
        },
    });
    let mut payload = Map::new();
    payload.insert("jti".into(), json!(jti));
    payload.insert("htm".into(), json!("POST"));
    payload.insert("htu".into(), json!(htu));
    payload.insert("iat".into(), json!(iat));
    if let Some(nonce) = nonce.filter(|value| !value.is_empty()) {
        payload.insert("nonce".into(), json!(nonce));
    }

    let header_bytes = serde_json::to_vec(&header).map_err(|_| DpopError::Serialize)?;
    let payload_bytes =
        serde_json::to_vec(&Value::Object(payload)).map_err(|_| DpopError::Serialize)?;
    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header_bytes),
        URL_SAFE_NO_PAD.encode(payload_bytes)
    );
    let signature: Signature = signing_key.sign(signing_input.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(signature.to_bytes());
    Ok(format!("{signing_input}.{sig_b64}"))
}

/// Code-exchange DPoP `jti` required by Google: `base64url(SHA-256(code))`.
pub fn code_exchange_jti(code: &str) -> String {
    let digest = Sha256::digest(code.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

pub fn random_token(byte_length: usize) -> String {
    let mut bytes = vec![0u8; byte_length];
    rand::rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}
