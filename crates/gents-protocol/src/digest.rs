use sha2::{Digest, Sha256};

fn lower_hex_bytes(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn sha256_hex_bytes(bytes: &[u8]) -> String {
    lower_hex_bytes(&Sha256::digest(bytes))
}

fn sha256_digest_bytes(bytes: &[u8]) -> String {
    format!("sha256:{}", sha256_hex_bytes(bytes))
}

pub fn lower_hex<B>(bytes: B) -> String
where
    B: AsRef<[u8]>,
{
    lower_hex_bytes(bytes.as_ref())
}

pub fn sha256_hex<B>(bytes: B) -> String
where
    B: AsRef<[u8]>,
{
    sha256_hex_bytes(bytes.as_ref())
}

pub fn sha256_digest<B>(bytes: B) -> String
where
    B: AsRef<[u8]>,
{
    sha256_digest_bytes(bytes.as_ref())
}
