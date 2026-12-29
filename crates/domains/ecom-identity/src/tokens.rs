use base64::Engine;
use ed25519_dalek::SigningKey;
use hmac::{Hmac, Mac};
use jsonwebtoken::{decode, decode_header, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone)]
pub struct AuthKeys {
    kid: String,
    encoding: EncodingKey,
    decoding: Vec<(String, DecodingKey)>,
    pepper: Vec<u8>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AccessClaims {
    pub iss: String,
    pub aud: String,
    pub sub: Uuid,
    pub sid: Uuid,
    pub cv: i32,
    pub jti: Uuid,
    pub iat: i64,
    pub exp: i64,
}

impl AuthKeys {
    pub fn generate() -> Result<Self, String> {
        let mut seed = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut seed);
        let mut pepper = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut pepper);
        Self::from_config(vec![("dev".into(), seed)], pepper)
    }

    /// The first key signs; verification selects a key by its `kid`.
    pub fn from_config(jwt_keys: Vec<(String, [u8; 32])>, pepper: [u8; 32]) -> Result<Self, String> {
        let (kid, seed) = jwt_keys
            .first()
            .ok_or("auth.jwt_keys needs at least one key")?;
        Ok(Self {
            kid: kid.clone(),
            encoding: EncodingKey::from_ed_der(&ed25519_pkcs8(seed)),
            decoding: jwt_keys
                .iter()
                .map(|(kid, seed)| {
                    let public = SigningKey::from_bytes(seed).verifying_key().to_bytes();
                    (kid.clone(), DecodingKey::from_ed_der(&public))
                })
                .collect(),
            pepper: pepper.to_vec(),
        })
    }

    pub fn pepper(&self) -> &[u8] {
        &self.pepper
    }

    pub fn digest(&self, token: &str) -> Vec<u8> {
        digest_with(&self.pepper, token)
    }

    pub fn random_token(prefix: &str) -> String {
        let mut bytes = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        format!(
            "{prefix}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
        )
    }

    pub fn issue_access(
        &self,
        audience: &str,
        user_id: Uuid,
        session_id: Uuid,
        credential_version: i32,
        ttl_secs: i64,
    ) -> Result<String, String> {
        let now = now_secs();
        let claims = AccessClaims {
            iss: "ecom".into(),
            aud: audience.into(),
            sub: user_id,
            sid: session_id,
            cv: credential_version,
            jti: Uuid::now_v7(),
            iat: now,
            exp: now + ttl_secs,
        };
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some(self.kid.clone());
        encode(&header, &claims, &self.encoding).map_err(|e| e.to_string())
    }

    pub fn verify_access(&self, token: &str, audience: &str) -> Result<AccessClaims, String> {
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.set_audience(&[audience]);
        validation.set_issuer(&["ecom"]);
        validation.leeway = 30;
        let kid = decode_header(token).map_err(|e| e.to_string())?.kid;
        let (_, key) = self
            .decoding
            .iter()
            .find(|(id, _)| Some(id) == kid.as_ref())
            .ok_or("unknown kid")?;
        decode::<AccessClaims>(token, key, &validation)
            .map(|data| data.claims)
            .map_err(|e| e.to_string())
    }
}

pub(crate) fn digest_with(pepper: &[u8], token: &str) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(pepper).expect("hmac key");
    mac.update(token.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn ed25519_pkcs8(seed: &[u8; 32]) -> Vec<u8> {
    let mut der = vec![
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04,
        0x20,
    ];
    der.extend_from_slice(seed);
    der
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
