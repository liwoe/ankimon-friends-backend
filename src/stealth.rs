use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderName, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use chrono::Utc;
use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::AppState;

pub const CLIENT_HEADER_NAME: HeaderName = HeaderName::from_static("x-ankimon-client");
pub const CHALLENGE_TTL_SECS: i64 = 120;

#[derive(Clone)]
pub struct PowStore {
    spent: Arc<Mutex<HashMap<String, Instant>>>,
    max_entries: usize,
}

impl PowStore {
    pub fn new(max_entries: usize) -> Self {
        Self {
            spent: Arc::new(Mutex::new(HashMap::new())),
            max_entries,
        }
    }

    fn consume(&self, salt: &str) -> bool {
        let now = Instant::now();
        let ttl = Duration::from_secs((CHALLENGE_TTL_SECS + 30) as u64);
        let mut map = self.spent.lock().unwrap_or_else(|e| e.into_inner());

        if map.contains_key(salt) {
            return false;
        }

        if map.len() >= self.max_entries {
            map.retain(|_, seen| now.duration_since(*seen) < ttl);
            if map.len() >= self.max_entries {
                return false;
            }
        }

        map.insert(salt.to_string(), now);
        true
    }
}

/// Issues a stateless HMAC-signed PoW challenge: `<salt>:<expires_ts>:<bits>:<sig>`.
pub fn issue_challenge(pepper: &str, difficulty_bits: u8) -> (String, i64) {
    let mut salt_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt_bytes);
    let salt = hex::encode(salt_bytes);
    let expires_ts = Utc::now().timestamp() + CHALLENGE_TTL_SECS;

    let payload = format!("pow:{salt}:{expires_ts}:{difficulty_bits}");
    let sig = hex::encode(hmac_sha256(pepper.as_bytes(), payload.as_bytes()));
    (
        format!("{salt}:{expires_ts}:{difficulty_bits}:{sig}"),
        expires_ts,
    )
}

/// Verifies challenge signature, expiry, leading zero bits of `SHA-256("{challenge}:{nonce}")`,
/// and marks the challenge salt as spent.
pub fn verify_and_consume_challenge(
    store: &PowStore,
    pepper: &str,
    expected_bits: u8,
    challenge: &str,
    nonce: &str,
) -> Result<(), &'static str> {
    if nonce.is_empty() || nonce.len() > 64 {
        return Err("invalid pow_nonce");
    }

    let mut parts = challenge.split(':');
    let (Some(salt), Some(exp_str), Some(bits_str), Some(sig), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err("malformed pow_challenge");
    };

    if salt.len() != 32 || !salt.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("malformed pow_challenge");
    }

    let expires_ts: i64 = exp_str.parse().map_err(|_| "malformed pow_challenge")?;
    let bits: u8 = bits_str.parse().map_err(|_| "malformed pow_challenge")?;

    if bits != expected_bits {
        return Err("pow difficulty mismatch");
    }

    let now = Utc::now().timestamp();
    if now > expires_ts || expires_ts > now + CHALLENGE_TTL_SECS + 10 {
        return Err("pow challenge expired");
    }

    let payload = format!("pow:{salt}:{expires_ts}:{bits}");
    let expected_sig = hex::encode(hmac_sha256(pepper.as_bytes(), payload.as_bytes()));
    if !ct_eq(sig.as_bytes(), expected_sig.as_bytes()) {
        return Err("invalid pow signature");
    }

    let mut hasher = Sha256::new();
    hasher.update(challenge.as_bytes());
    hasher.update(b":");
    hasher.update(nonce.as_bytes());
    let digest = hasher.finalize();

    if !has_leading_zero_bits(&digest, bits) {
        return Err("insufficient proof of work");
    }

    if !store.consume(salt) {
        return Err("pow challenge already used");
    }

    Ok(())
}

pub fn has_leading_zero_bits(hash: &[u8], bits: u8) -> bool {
    let full_bytes = (bits / 8) as usize;
    let rem_bits = bits % 8;
    if hash.len() < full_bytes + usize::from(rem_bits > 0) {
        return false;
    }
    if hash[..full_bytes].iter().any(|&b| b != 0) {
        return false;
    }
    if rem_bits > 0 {
        let mask = 0xFFu8 << (8 - rem_bits);
        if (hash[full_bytes] & mask) != 0 {
            return false;
        }
    }
    true
}

/// Drops requests missing the configured `X-Ankimon-Client` header with a silent 404.
pub async fn require_client_header(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if let Some(expected) = state.required_client_header.as_deref() {
        let provided = req
            .headers()
            .get(&CLIENT_HEADER_NAME)
            .and_then(|v| v.to_str().ok());
        match provided {
            Some(val) if ct_eq(val.as_bytes(), expected.as_bytes()) => {}
            _ => return not_found_stealth().await,
        }
    }
    next.run(req).await
}

/// Bare 404 with empty body so scanners see nothing on unknown paths or missing headers.
pub async fn not_found_stealth() -> Response {
    (StatusCode::NOT_FOUND, Body::empty()).into_response()
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut k = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let digest = Sha256::digest(key);
        k[..32].copy_from_slice(&digest);
    } else {
        k[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for ((ip, op), &kb) in ipad.iter_mut().zip(opad.iter_mut()).zip(k.iter()) {
        *ip ^= kb;
        *op ^= kb;
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solve(challenge: &str, bits: u8) -> String {
        for n in 0u64.. {
            let nonce = n.to_string();
            let digest = Sha256::digest(format!("{challenge}:{nonce}").as_bytes());
            if has_leading_zero_bits(&digest, bits) {
                return nonce;
            }
        }
        unreachable!()
    }

    #[test]
    fn leading_zero_bits_boundaries() {
        assert!(has_leading_zero_bits(&[0x00, 0x00, 0x3F], 18));
        assert!(!has_leading_zero_bits(&[0x00, 0x00, 0x40], 18));
        assert!(has_leading_zero_bits(&[0x00, 0xFF], 8));
        assert!(!has_leading_zero_bits(&[0x01, 0x00], 8));
    }

    #[test]
    fn pow_verifies_once_and_blocks_replay() {
        let store = PowStore::new(100);
        let (challenge, _) = issue_challenge("pepper", 10);
        let nonce = solve(&challenge, 10);

        assert!(verify_and_consume_challenge(&store, "pepper", 10, &challenge, &nonce).is_ok());
        // Replay rejected
        assert!(verify_and_consume_challenge(&store, "pepper", 10, &challenge, &nonce).is_err());
        // Tampered signature rejected
        assert!(verify_and_consume_challenge(&store, "wrong", 10, &challenge, &nonce).is_err());
    }
}
