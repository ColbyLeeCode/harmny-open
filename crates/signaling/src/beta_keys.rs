//! Beta key gating: validates `X-Beta-Key` headers against an env-loaded key set.
//!
//! Configuration (checked once at startup):
//! - `BETA_KEYS`: comma-separated list of valid keys
//! - `BETA_KEYS_FILE`: path to a file with one key per line
//!
//! If neither is set, gating is disabled and all requests pass through.

use axum::{
    body::Body,
    extract::Request,
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::collections::HashSet;
use std::sync::Arc;

/// Set of valid beta keys loaded at server startup.
#[derive(Debug, Clone)]
pub struct BetaKeyStore {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    keys: HashSet<String>,
    enabled: bool,
}

impl BetaKeyStore {
    /// Load keys from environment variables.
    ///
    /// Priority: `BETA_KEYS` > `BETA_KEYS_FILE`. If neither is set, gating is
    /// disabled (all requests pass).
    pub fn from_env() -> Self {
        let keys = load_keys_from_env();
        // Fail closed if an operator explicitly requested access control.
        let enabled =
            std::env::var_os("BETA_KEYS").is_some() || std::env::var_os("BETA_KEYS_FILE").is_some();
        Self {
            inner: Arc::new(Inner { keys, enabled }),
        }
    }

    /// Whether beta gating is active.
    pub fn enabled(&self) -> bool {
        self.inner.enabled
    }

    /// Number of loaded keys (for startup logging).
    pub fn key_count(&self) -> usize {
        self.inner.keys.len()
    }

    /// Returns `true` if gating is disabled or the key is in the set.
    fn is_valid(&self, key: &str) -> bool {
        !self.inner.enabled || self.inner.keys.contains(key)
    }
}

fn load_keys_from_env() -> HashSet<String> {
    if let Ok(raw) = std::env::var("BETA_KEYS") {
        return parse_comma_keys(&raw);
    }
    if let Ok(path) = std::env::var("BETA_KEYS_FILE") {
        return load_keys_from_file(&path);
    }
    HashSet::new()
}

fn parse_comma_keys(raw: &str) -> HashSet<String> {
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn load_keys_from_file(path: &str) -> HashSet<String> {
    match std::fs::read_to_string(path) {
        Ok(contents) => contents
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect(),
        Err(e) => {
            tracing::error!(path, %e, "Failed to read beta keys file");
            HashSet::new()
        }
    }
}

/// Axum middleware that rejects requests without a valid `X-Beta-Key` header.
pub async fn require_beta_key(request: Request<Body>, next: Next) -> Response {
    let store = request
        .extensions()
        .get::<BetaKeyStore>()
        .expect("BetaKeyStore missing from extensions");

    if !store.enabled() {
        return next.run(request).await;
    }

    let valid = request
        .headers()
        .get("X-Beta-Key")
        .and_then(|v| v.to_str().ok())
        .map(|k| store.is_valid(k))
        .unwrap_or(false);

    if valid {
        tracing::debug!("Beta key accepted");
        next.run(request).await
    } else {
        tracing::warn!("Rejected request: invalid or missing beta key");
        (
            StatusCode::UNAUTHORIZED,
            axum::Json(serde_json::json!({ "error": "invalid or missing beta key" })),
        )
            .into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_comma_keys_trims_and_filters() {
        let keys = parse_comma_keys(" alpha , beta , , gamma ");
        assert_eq!(keys.len(), 3);
        assert!(keys.contains("alpha"));
        assert!(keys.contains("beta"));
        assert!(keys.contains("gamma"));
    }

    #[test]
    fn store_disabled_when_no_keys() {
        let store = BetaKeyStore {
            inner: Arc::new(Inner {
                keys: HashSet::new(),
                enabled: false,
            }),
        };
        assert!(!store.enabled());
        assert!(store.is_valid("anything"));
    }

    #[test]
    fn configured_empty_store_rejects_requests() {
        let store = BetaKeyStore {
            inner: Arc::new(Inner {
                keys: HashSet::new(),
                enabled: true,
            }),
        };
        assert!(!store.is_valid(""));
        assert!(!store.is_valid("unknown"));
    }

    #[test]
    fn store_validates_known_key() {
        let mut keys = HashSet::new();
        keys.insert("secret123".into());
        let store = BetaKeyStore {
            inner: Arc::new(Inner {
                keys,
                enabled: true,
            }),
        };
        assert!(store.enabled());
        assert!(store.is_valid("secret123"));
        assert!(!store.is_valid("wrong"));
        assert!(!store.is_valid(""));
    }
}
