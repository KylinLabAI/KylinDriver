//! OAuth 2.0 PKCE core shared by every build (plan §9.1 R-03).
//!
//! The protocol pieces — PKCE generation, the authorize URL, redirect parsing
//! and the token-exchange mapping — depend only on `serde`, `sha2` and `url`,
//! so they compile for the browser/WASM build too. The only target-specific
//! part is the HTTP call that posts the token request: native builds use the
//! blocking `reqwest` client behind [`ReqwestTransport`], while the web build
//! supplies a synchronous host transport through [`TokenTransport`]. Both feed
//! the same [`exchange_code_with`] / [`refresh_access_token_with`] core, so the
//! request body and the resulting credential are identical on every platform.
//!
//! This module is a public OAuth client: no client secret, S256 only, `state`
//! round-trip, loopback or custom-scheme redirect.

use crate::cred::OAuthCredential;
use crate::error::{KdError, Result};
use crate::model::now_ms;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use url::Url;

pub const GOOGLE_AUTHORIZE: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const GOOGLE_TOKEN: &str = "https://oauth2.googleapis.com/token";
pub const GOOGLE_SCOPE: &str = "https://www.googleapis.com/auth/drive.file";
pub const ONEDRIVE_AUTHORIZE: &str =
    "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";
pub const ONEDRIVE_TOKEN: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/token";
pub const ONEDRIVE_SCOPE: &str = "Files.ReadWrite.AppFolder offline_access";
pub const HUAWEI_AUTHORIZE: &str = "https://accounts.huawei.com/oauth2/v3/authorize";
pub const HUAWEI_TOKEN: &str = "https://accounts.huawei.com/oauth2/v3/token";
pub const HUAWEI_SCOPE: &str = "https://www.huawei.com/auth/drive";
pub const DEFAULT_REDIRECT_URI: &str = "http://127.0.0.1:53682/callback";

/// PKCE verifier, S256 challenge, and CSRF state.
#[derive(Debug, Clone)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

impl Pkce {
    pub fn generate() -> Pkce {
        let mut verifier_bytes = [0u8; 64];
        rand::thread_rng().fill_bytes(&mut verifier_bytes);
        let verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
        let mut state_bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut state_bytes);
        let state = URL_SAFE_NO_PAD.encode(state_bytes);
        let challenge = s256_challenge(&verifier);
        Pkce {
            verifier,
            challenge,
            state,
        }
    }

    pub fn is_well_formed(&self) -> bool {
        let len = self.verifier.len();
        (43..=128).contains(&len)
            && self
                .verifier
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~'))
    }
}

pub fn s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

#[derive(Debug, Clone)]
pub struct OAuthClientConfig {
    pub authorize_endpoint: String,
    pub token_endpoint: String,
    pub client_id: String,
    pub scopes: String,
    pub redirect_uri: String,
}

impl OAuthClientConfig {
    pub fn google(client_id: &str) -> OAuthClientConfig {
        OAuthClientConfig {
            authorize_endpoint: GOOGLE_AUTHORIZE.to_string(),
            token_endpoint: GOOGLE_TOKEN.to_string(),
            client_id: client_id.to_string(),
            scopes: GOOGLE_SCOPE.to_string(),
            redirect_uri: DEFAULT_REDIRECT_URI.to_string(),
        }
    }

    pub fn onedrive(client_id: &str) -> OAuthClientConfig {
        OAuthClientConfig {
            authorize_endpoint: ONEDRIVE_AUTHORIZE.to_string(),
            token_endpoint: ONEDRIVE_TOKEN.to_string(),
            client_id: client_id.to_string(),
            scopes: ONEDRIVE_SCOPE.to_string(),
            redirect_uri: DEFAULT_REDIRECT_URI.to_string(),
        }
    }

    /// HUAWEI Drive uses the same PKCE core with its own endpoint set.
    pub fn huawei(client_id: &str) -> OAuthClientConfig {
        OAuthClientConfig {
            authorize_endpoint: HUAWEI_AUTHORIZE.to_string(),
            token_endpoint: HUAWEI_TOKEN.to_string(),
            client_id: client_id.to_string(),
            scopes: HUAWEI_SCOPE.to_string(),
            redirect_uri: DEFAULT_REDIRECT_URI.to_string(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.client_id.trim().is_empty() {
            return Err(KdError::invalid(
                "OAuth client id is not configured for this build",
            ));
        }
        Url::parse(&self.authorize_endpoint)?;
        Url::parse(&self.token_endpoint)?;
        Url::parse(&self.redirect_uri)?;
        Ok(())
    }
}

/// Build the authorize URL the host opens in the system browser.
pub fn authorize_url(config: &OAuthClientConfig, pkce: &Pkce) -> Result<String> {
    config.validate()?;
    if !pkce.is_well_formed() {
        return Err(KdError::internal(
            "PKCE verifier is not RFC 7636 conformant",
        ));
    }
    let mut url = Url::parse(&config.authorize_endpoint)?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("response_type", "code")
            .append_pair("client_id", &config.client_id)
            .append_pair("redirect_uri", &config.redirect_uri)
            .append_pair("scope", &config.scopes)
            .append_pair("state", &pkce.state)
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", "S256");
        // Offline access is a Google-specific parameter; other providers
        // ignore or reject it, so only Google advertises it.
        if config.authorize_endpoint == GOOGLE_AUTHORIZE {
            pairs
                .append_pair("access_type", "offline")
                .append_pair("prompt", "consent");
        }
    }
    Ok(url.to_string())
}

/// Extract the `code` and `state` query parameters from the redirect URL.
pub fn parse_redirect(redirect_url: &str) -> Result<(String, String)> {
    let url = Url::parse(redirect_url)?;
    let mut code = None;
    let mut state = None;
    let mut error = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "code" => code = Some(value.to_string()),
            "state" => state = Some(value.to_string()),
            "error" => error = Some(value.to_string()),
            _ => {}
        }
    }
    if let Some(error) = error {
        return Err(KdError::auth(format!("authorization denied: {error}")));
    }
    match (code, state) {
        (Some(code), Some(state)) => Ok((code, state)),
        _ => Err(KdError::invalid(
            "redirect URL is missing the code or state parameter",
        )),
    }
}

/// A synchronous `application/x-www-form-urlencoded` POST, the only network
/// call the OAuth core needs. Native builds implement it with `reqwest`; the
/// browser build forwards it to a synchronous host `fetch`/XHR shim.
pub trait TokenTransport: Send + Sync {
    /// Returns `(http_status, response_body)`. Transport failures are a typed
    /// `KD_E_NETWORK` error; a non-2xx status is returned to the caller so the
    /// token endpoint's error body can be mapped to `KD_E_AUTH_REQUIRED`.
    fn post_form(&self, url: &str, fields: &[(&str, &str)]) -> Result<(u16, String)>;
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OAuthErrorBody {
    #[serde(default)]
    error: String,
    #[serde(default)]
    error_description: Option<String>,
}

fn token_error(status: u16, body: &str) -> KdError {
    let parsed: Option<OAuthErrorBody> = serde_json::from_str(body).ok();
    let detail = parsed
        .as_ref()
        .map(|e| {
            let desc = e.error_description.clone().unwrap_or_default();
            format!("{} {}", e.error, desc).trim().to_string()
        })
        .unwrap_or_else(|| body.chars().take(120).collect());
    // 403 covers providers (HUAWEI, Graph) that report an invalid or expired
    // authorization with Forbidden rather than Bad Request.
    if matches!(status, 400 | 401 | 403) {
        KdError::auth(format!("token endpoint rejected the grant: {detail}"))
    } else {
        KdError::network(format!("token endpoint returned {status}: {detail}"))
    }
}

fn to_credential(response: TokenResponse, config: &OAuthClientConfig) -> OAuthCredential {
    OAuthCredential {
        access_token: response.access_token,
        refresh_token: response.refresh_token,
        expires_at: response.expires_in.map(|seconds| now_ms() + seconds * 1000),
        token_endpoint: config.token_endpoint.clone(),
        client_id: config.client_id.clone(),
        scope: response.scope.unwrap_or_else(|| config.scopes.clone()),
    }
}

fn parse_token_body(body: &str, config: &OAuthClientConfig, what: &str) -> Result<OAuthCredential> {
    let token: TokenResponse = serde_json::from_str(body)
        .map_err(|err| KdError::auth(format!("{what} response is malformed: {err}")))?;
    Ok(to_credential(token, config))
}

/// Exchange an authorization code for tokens through `transport`. `state` is
/// verified by the caller against the value stored at [`authorize_url`] time.
pub fn exchange_code_with(
    transport: &dyn TokenTransport,
    config: &OAuthClientConfig,
    pkce: &Pkce,
    code: &str,
) -> Result<OAuthCredential> {
    config.validate()?;
    if code.trim().is_empty() {
        return Err(KdError::invalid("authorization code is empty"));
    }
    let (status, body) = transport.post_form(
        &config.token_endpoint,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", config.client_id.as_str()),
            ("redirect_uri", config.redirect_uri.as_str()),
            ("code_verifier", pkce.verifier.as_str()),
        ],
    )?;
    if !(200..300).contains(&status) {
        return Err(token_error(status, &body));
    }
    parse_token_body(&body, config, "token")
}

/// Refresh an access token through `transport`. `invalid_grant` maps to
/// `KD_E_AUTH_REQUIRED`.
pub fn refresh_access_token_with(
    transport: &dyn TokenTransport,
    config: &OAuthClientConfig,
    refresh_token: &str,
) -> Result<OAuthCredential> {
    config.validate()?;
    let (status, body) = transport.post_form(
        &config.token_endpoint,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", config.client_id.as_str()),
        ],
    )?;
    if !(200..300).contains(&status) {
        return Err(token_error(status, &body));
    }
    parse_token_body(&body, config, "refresh")
}

/// Native blocking transport: the kernel is blocking by design and never adds
/// an async runtime, so the token POST uses `reqwest::blocking`.
#[cfg(feature = "native")]
pub struct ReqwestTransport;

#[cfg(feature = "native")]
impl Default for ReqwestTransport {
    fn default() -> Self {
        ReqwestTransport
    }
}

#[cfg(feature = "native")]
impl ReqwestTransport {
    pub fn new() -> ReqwestTransport {
        ReqwestTransport
    }
}

#[cfg(feature = "native")]
impl TokenTransport for ReqwestTransport {
    fn post_form(&self, url: &str, fields: &[(&str, &str)]) -> Result<(u16, String)> {
        use std::time::Duration;
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()?;
        let response = client.post(url).form(fields).send()?;
        let status = response.status().as_u16();
        let body = response.text()?;
        Ok((status, body))
    }
}

/// Native convenience: exchange a code with the built-in blocking transport.
#[cfg(feature = "native")]
pub fn exchange_code(
    config: &OAuthClientConfig,
    pkce: &Pkce,
    code: &str,
) -> Result<OAuthCredential> {
    exchange_code_with(&ReqwestTransport::new(), config, pkce, code)
}

/// Native convenience: refresh with the built-in blocking transport.
#[cfg(feature = "native")]
pub fn refresh_access_token(
    config: &OAuthClientConfig,
    refresh_token: &str,
) -> Result<OAuthCredential> {
    refresh_access_token_with(&ReqwestTransport::new(), config, refresh_token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::KdCode;

    #[test]
    fn rfc7636_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            s256_challenge(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn generated_pkce_is_well_formed() {
        for _ in 0..20 {
            let pkce = Pkce::generate();
            assert!(
                pkce.is_well_formed(),
                "verifier len={}",
                pkce.verifier.len()
            );
            assert_eq!(pkce.challenge, s256_challenge(&pkce.verifier));
            assert!(pkce.state.len() >= 32);
        }
    }

    #[test]
    fn authorize_url_contains_pkce_parameters() {
        let config = OAuthClientConfig::google("test-client-id");
        let pkce = Pkce::generate();
        let url = authorize_url(&config, &pkce).unwrap();
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains(&format!("code_challenge={}", pkce.challenge)));
        assert!(url.contains(&format!("state={}", pkce.state)));
        assert!(url.contains("drive.file"));
        assert!(!url.contains("client_secret"));
    }

    #[test]
    fn empty_client_id_is_rejected() {
        let config = OAuthClientConfig::google("");
        let pkce = Pkce::generate();
        assert_eq!(
            authorize_url(&config, &pkce).unwrap_err().code,
            KdCode::InvalidArg
        );
    }

    #[test]
    fn redirect_parsing() {
        let (code, state) =
            parse_redirect("http://127.0.0.1:53682/callback?code=abc&state=xyz").unwrap();
        assert_eq!(code, "abc");
        assert_eq!(state, "xyz");
        assert!(parse_redirect("http://127.0.0.1:53682/callback?error=access_denied").is_err());
        assert!(parse_redirect("http://127.0.0.1:53682/callback").is_err());
    }

    #[test]
    fn provider_configs_use_their_own_endpoints() {
        assert_eq!(
            OAuthClientConfig::onedrive("id").token_endpoint,
            ONEDRIVE_TOKEN
        );
        assert_eq!(
            OAuthClientConfig::huawei("id").authorize_endpoint,
            HUAWEI_AUTHORIZE
        );
        assert_eq!(OAuthClientConfig::google("id").token_endpoint, GOOGLE_TOKEN);
    }

    /// A fake transport lets the token mapping be tested on every build, with
    /// no socket and no real credential.
    struct FakeTransport {
        status: u16,
        body: String,
    }

    impl TokenTransport for FakeTransport {
        fn post_form(&self, _url: &str, _fields: &[(&str, &str)]) -> Result<(u16, String)> {
            Ok((self.status, self.body.clone()))
        }
    }

    #[test]
    fn token_exchange_maps_success_to_a_credential() {
        let transport = FakeTransport {
            status: 200,
            body: r#"{"access_token":"at","refresh_token":"rt","expires_in":3600,"scope":"s"}"#
                .to_string(),
        };
        let config = OAuthClientConfig::google("client");
        let pkce = Pkce::generate();
        let credential = exchange_code_with(&transport, &config, &pkce, "code").unwrap();
        assert_eq!(credential.access_token, "at");
        assert_eq!(credential.refresh_token.as_deref(), Some("rt"));
        assert_eq!(credential.client_id, "client");
        assert!(credential.expires_at.is_some());
    }

    #[test]
    fn rejected_grant_is_an_auth_error() {
        let transport = FakeTransport {
            status: 400,
            body: r#"{"error":"invalid_grant"}"#.to_string(),
        };
        let config = OAuthClientConfig::google("client");
        let err = exchange_code_with(&transport, &config, &Pkce::generate(), "code").unwrap_err();
        assert_eq!(err.code, KdCode::AuthRequired);
    }

    #[test]
    fn refresh_failure_is_typed() {
        let transport = FakeTransport {
            status: 503,
            body: "upstream down".to_string(),
        };
        let config = OAuthClientConfig::google("client");
        let err = refresh_access_token_with(&transport, &config, "rt").unwrap_err();
        assert_eq!(err.code, KdCode::Network);
    }
}
