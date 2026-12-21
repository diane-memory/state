//! People sign in with Google through Firebase Auth (optional: a server without
//! `STATE_FIREBASE_PROJECT` uses workspace links and tokens only). The browser gets a Firebase ID
//! token; the server checks its signature against Google's published keys, its audience and
//! issuer, and trades it for its own session cookie. No Firebase SDK on the server.

use serde::Deserialize;
use std::collections::HashMap;
use crate::sync::Mutex;

#[derive(Clone, Debug, serde::Serialize)]
pub struct Firebase {
    #[serde(rename = "projectId")]
    pub project: String,
    #[serde(rename = "apiKey")]
    pub api_key: String,
    #[serde(rename = "authDomain")]
    pub auth_domain: String,
}

impl Firebase {
    pub fn from_env() -> Option<Firebase> {
        let project = std::env::var("STATE_FIREBASE_PROJECT").ok().filter(|s| !s.is_empty())?;
        Some(Firebase {
            api_key: std::env::var("STATE_FIREBASE_API_KEY").unwrap_or_default(),
            auth_domain: std::env::var("STATE_FIREBASE_AUTH_DOMAIN").unwrap_or_else(|_| format!("{project}.firebaseapp.com")),
            project,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Person {
    pub uid: String,
    pub email: String,
    pub name: String,
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    email_verified: bool,
    #[serde(default)]
    name: String,
}

const JWKS: &str = "https://www.googleapis.com/service_accounts/v1/jwk/securetoken@system.gserviceaccount.com";

/// Google's signing keys, refreshed hourly (they rotate a few times a day).
static KEYS: Mutex<Option<(i64, HashMap<String, jsonwebtoken::jwk::Jwk>)>> = Mutex::new(None);

fn keys(force: bool) -> Result<HashMap<String, jsonwebtoken::jwk::Jwk>, String> {
    let now = crate::model::now_ms();
    if !force {
        if let Some((at, k)) = KEYS.lock().unwrap().as_ref() {
            if now - at < 3_600_000 {
                return Ok(k.clone());
            }
        }
    }
    let set: jsonwebtoken::jwk::JwkSet = ureq::get(JWKS).timeout(std::time::Duration::from_secs(5)).call().map_err(|e| e.to_string())?.into_json().map_err(|e| e.to_string())?;
    let map: HashMap<String, jsonwebtoken::jwk::Jwk> = set.keys.into_iter().filter_map(|k| k.common.key_id.clone().map(|id| (id, k))).collect();
    *KEYS.lock().unwrap() = Some((now, map.clone()));
    Ok(map)
}

/// Check a Firebase ID token and return who it is. Blocking (may fetch keys): call it off the
/// async threads.
pub fn verify(fb: &Firebase, id_token: &str) -> Result<Person, String> {
    // local development only (refused at start-up when the server is public)
    if std::env::var("STATE_DEV_LOGIN").map(|v| v == "1").unwrap_or(false) {
        if let Some(email) = id_token.strip_prefix("dev:") {
            return Ok(Person { uid: format!("dev-{}", crate::index::hash_hex(email.as_bytes())[..12].to_string()), email: email.into(), name: email.split('@').next().unwrap_or(email).into() });
        }
    }
    let header = jsonwebtoken::decode_header(id_token).map_err(|_| "not a sign-in token".to_string())?;
    let kid = header.kid.ok_or("sign-in token without a key id")?;
    let mut ks = keys(false)?;
    if !ks.contains_key(&kid) {
        ks = keys(true)?;
    }
    let jwk = ks.get(&kid).ok_or("sign-in token signed with an unknown key")?;
    let key = jsonwebtoken::DecodingKey::from_jwk(jwk).map_err(|e| e.to_string())?;
    let mut v = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::RS256);
    v.set_audience(&[&fb.project]);
    v.set_issuer(&[format!("https://securetoken.google.com/{}", fb.project)]);
    let data = jsonwebtoken::decode::<Claims>(id_token, &key, &v).map_err(|e| format!("sign-in token rejected: {e}"))?;
    let c = data.claims;
    if c.sub.is_empty() {
        return Err("sign-in token without a user".into());
    }
    if !c.email.is_empty() && !c.email_verified {
        return Err("verify your email address first".into());
    }
    let name = if c.name.is_empty() { c.email.split('@').next().unwrap_or("").to_string() } else { c.name };
    Ok(Person { uid: c.sub, email: c.email, name })
}
