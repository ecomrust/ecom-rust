use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub fn issue(pepper: &[u8], store_id: Uuid, cart_id: Uuid, nonce: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(pepper).expect("hmac key");
    mac.update(store_id.as_bytes());
    mac.update(cart_id.as_bytes());
    mac.update(nonce);
    let digest = mac.finalize().into_bytes();
    format!("ct_{}", base32(&digest))
}

pub fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

pub fn matches(token: &str, stored: &[u8]) -> bool {
    let computed = hash(token);
    constant_eq(&computed, stored)
}

fn constant_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_hash_matches_only_the_issued_token() {
        let pepper = [7u8; 32];
        let store = Uuid::nil();
        let cart = Uuid::from_u128(1);
        let nonce = [3u8; 16];
        let token = issue(&pepper, store, cart, &nonce);
        assert!(token.starts_with("ct_"));
        assert!(matches(&token, &hash(&token)));
        assert!(!matches("ct_OTHER", &hash(&token)));
    }
}

fn base32(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in bytes {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((buffer >> bits) & 31) as usize;
            out.push(ALPHABET[idx] as char);
        }
    }
    if bits > 0 {
        let idx = ((buffer << (5 - bits)) & 31) as usize;
        out.push(ALPHABET[idx] as char);
    }
    out
}
