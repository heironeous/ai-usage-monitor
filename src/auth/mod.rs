pub mod antigravity;
pub mod chatgpt;
pub mod claude;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Generated PKCE verifier, S256 challenge, and CSRF state.
#[derive(Debug, Clone)]
pub struct PkcePair {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

impl PkcePair {
    pub fn generate() -> Self {
        let mut verifier_bytes = [0u8; 32];
        let mut state_bytes = [0u8; 24];
        getrandom::fill(&mut verifier_bytes).expect("OS CSPRNG unavailable");
        getrandom::fill(&mut state_bytes).expect("OS CSPRNG unavailable");

        let verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
        let state = URL_SAFE_NO_PAD.encode(state_bytes);

        let mut hasher = Sha256::new();
        hasher.update(verifier.as_bytes());
        let digest = hasher.finalize();
        let challenge = URL_SAFE_NO_PAD.encode(digest);

        Self {
            verifier,
            challenge,
            state,
        }
    }
}

/// Decode the payload segment of a JWT without validating signatures.
/// Used purely to extract non-secret display claims like `email` or `chatgpt_account_id`.
pub fn decode_jwt_payload(jwt: &str) -> Option<Value> {
    let payload_b64 = jwt.split('.').nth(1)?;
    let decoded = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    serde_json::from_slice(&decoded).ok()
}

/// Extract ChatGPT account_id and email from an OpenAI OAuth JWT (id_token or access_token).
pub fn extract_openai_jwt_info(jwt: &str) -> (Option<String>, Option<String>) {
    let Some(claims) = decode_jwt_payload(jwt) else {
        return (None, None);
    };

    let auth_claim = claims.get("https://api.openai.com/auth");
    let account_id = auth_claim
        .and_then(|v| v.get("chatgpt_account_id"))
        .and_then(|v| v.as_str())
        .map(ToString::to_string);

    let email = claims
        .get("email")
        .and_then(|v| v.as_str())
        .or_else(|| {
            claims
                .get("https://api.openai.com/profile")
                .and_then(|v| v.get("email"))
                .and_then(|v| v.as_str())
        })
        .map(ToString::to_string);

    (account_id, email)
}

pub fn open_browser(url: &str) -> anyhow::Result<()> {
    open::that(url).map_err(|e| anyhow::anyhow!("Failed to open browser: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_generates_valid_s256_challenge() {
        let pair = PkcePair::generate();
        assert!(pair.verifier.len() >= 43);
        assert!(!pair.challenge.contains('='));
        assert!(!pair.state.is_empty());

        let mut hasher = Sha256::new();
        hasher.update(pair.verifier.as_bytes());
        let expected = URL_SAFE_NO_PAD.encode(hasher.finalize());
        assert_eq!(pair.challenge, expected);
    }

    #[test]
    fn extracts_openai_account_id_from_jwt() {
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
        let payload = URL_SAFE_NO_PAD.encode(
            r#"{"email":"dev@example.com","https://api.openai.com/auth":{"chatgpt_account_id":"acct_123"}}"#,
        );
        let fake_jwt = format!("{header}.{payload}.sig");
        let (acct, email) = extract_openai_jwt_info(&fake_jwt);
        assert_eq!(acct.as_deref(), Some("acct_123"));
        assert_eq!(email.as_deref(), Some("dev@example.com"));
    }
}
