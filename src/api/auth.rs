//! Polestar ID login (OIDC authorization-code + PKCE), same client the
//! official Android app uses. Ported from the community project
//! github.com/kildahldev/unofficial-polestar-api (auth.py).

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::RngCore;
use regex::Regex;
use reqwest::{redirect::Policy, Client, Response};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

use super::Error;

const OIDC_DISCOVERY: &str = "https://polestarid.eu.polestar.com/.well-known/openid-configuration";
const OIDC_PROVIDER: &str = "https://polestarid.eu.polestar.com";
const CLIENT_ID: &str = "lp8dyrd_10";
const REDIRECT_URI: &str = "polestar-explore://explore.polestar.com";
const SCOPES: &str = "openid profile email customer:attributes customer:attributes:write";
const MAX_REDIRECTS: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix seconds when the access token stops being valid.
    pub expires_at: u64,
}

impl Tokens {
    pub fn is_expired(&self) -> bool {
        now() + 60 >= self.expires_at
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: u64,
}

#[derive(Deserialize)]
struct OidcConfig {
    authorization_endpoint: String,
    token_endpoint: String,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn b64(data: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(data)
}

fn random_b64() -> String {
    let mut buf = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut buf);
    b64(&buf)
}

fn http_client() -> Result<Client, Error> {
    Ok(Client::builder()
        .cookie_store(true)
        .redirect(Policy::none())
        .timeout(std::time::Duration::from_secs(30))
        .build()?)
}

async fn discover(client: &Client) -> Result<OidcConfig, Error> {
    Ok(client.get(OIDC_DISCOVERY).send().await?.error_for_status()?.json().await?)
}

fn is_redirect(r: &Response) -> bool {
    r.status().is_redirection()
}

fn location(r: &Response) -> Option<String> {
    let loc = r.headers().get("location")?.to_str().ok()?;
    r.url().join(loc).map(|u| u.to_string()).ok().or_else(|| Some(loc.to_string()))
}

fn is_http(u: &str) -> bool {
    u.starts_with("http://") || u.starts_with("https://")
}

fn code_from(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    u.query_pairs().find(|(k, _)| k == "code").map(|(_, v)| v.into_owned())
}

/// Follow HTTP redirects until we land on a page or hit the app's custom scheme.
async fn follow(client: &Client, mut r: Response) -> Result<(Response, Option<String>), Error> {
    for _ in 0..MAX_REDIRECTS {
        if !is_redirect(&r) {
            return Ok((r, None));
        }
        let Some(loc) = location(&r) else { return Ok((r, None)) };
        if !is_http(&loc) || loc.starts_with(REDIRECT_URI) {
            return Ok((r, Some(loc)));
        }
        r = client.get(&loc).send().await?;
    }
    Err(Error::Auth("Too many redirects during login".into()))
}

/// Full username/password login. Returns fresh tokens.
pub async fn login(email: &str, password: &str) -> Result<Tokens, Error> {
    let client = http_client()?;
    let cfg = discover(&client).await?;

    let verifier = random_b64();
    let challenge = b64(&Sha256::digest(verifier.as_bytes()));
    let state = random_b64();
    let params = [
        ("response_type", "code"),
        ("client_id", CLIENT_ID),
        ("redirect_uri", REDIRECT_URI),
        ("scope", SCOPES),
        ("state", state.as_str()),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("response_mode", "query"),
    ];

    // Step 1: open the authorize URL and land on the login page.
    let r = client.get(&cfg.authorization_endpoint).query(&params).send().await?;
    let (r, _) = follow(&client, r).await?;
    let page = r.text().await?;

    let kc_action = Regex::new(r#""loginAction":\s*"([^"]+)""#).unwrap();
    let code = if let Some(m) = kc_action.captures(&page) {
        // Current flow (since late Nov 2026): Keycloak on auth.polestar.com.
        let action = html_escape::decode_html_entities(&m[1].replace("\\/", "/")).to_string();
        let r = client
            .post(&action)
            .form(&[("username", email), ("password", password), ("credentialId", "")])
            .send()
            .await?;
        if !is_redirect(&r) {
            let body = r.text().await.unwrap_or_default();
            if body.contains("Invalid username or password") {
                return Err(Error::Auth("Invalid email or password".into()));
            }
            let page_id = Regex::new(r#""pageId":\s*"([^"]+)""#)
                .unwrap()
                .captures(&body)
                .map(|c| c[1].to_string());
            if matches!(page_id.as_deref(), Some(p) if p != "login") {
                return Err(Error::Auth(
                    "Polestar ID asked for an extra step (e.g. a one-time code). \
                     Sign in once at polestar.com with the same account, then try again."
                        .into(),
                ));
            }
            return Err(Error::Auth("Login failed".into()));
        }
        let (_, loc) = follow(&client, r).await?;
        loc.as_deref().and_then(code_from)
    } else {
        // Legacy PingFederate form.
        let resume = Regex::new(r#"(?:url|action):\s*"(.+)""#)
            .unwrap()
            .captures(&page)
            .map(|c| format!("{OIDC_PROVIDER}{}", &c[1]))
            .ok_or_else(|| Error::Auth("Login page format not recognised".into()))?;
        let r = client
            .post(&resume)
            .query(&params)
            .form(&[("pf.username", email), ("pf.pass", password)])
            .send()
            .await?;
        if !is_redirect(&r) {
            let body = r.text().await.unwrap_or_default();
            if body.contains("ERR001") {
                return Err(Error::Auth("Invalid email or password".into()));
            }
            return Err(Error::Auth("Login failed".into()));
        }
        let loc = location(&r).unwrap_or_default();
        match code_from(&loc) {
            Some(c) => Some(c),
            None => {
                // Terms & conditions acceptance step.
                let uid = url::Url::parse(&loc)
                    .ok()
                    .and_then(|u| u.query_pairs().find(|(k, _)| k == "uid").map(|(_, v)| v.into_owned()));
                match uid {
                    Some(uid) => {
                        let r = client
                            .post(&resume)
                            .query(&params)
                            .form(&[("pf.submit", "true"), ("subject", uid.as_str())])
                            .send()
                            .await?;
                        location(&r).as_deref().and_then(code_from)
                    }
                    None => None,
                }
            }
        }
    };
    let code = code.ok_or_else(|| Error::Auth("No authorization code returned".into()))?;

    let t: TokenResponse = client
        .post(&cfg.token_endpoint)
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", REDIRECT_URI),
            ("client_id", CLIENT_ID),
            ("code_verifier", verifier.as_str()),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(Tokens {
        access_token: t.access_token,
        refresh_token: t.refresh_token,
        expires_at: now() + t.expires_in.max(60),
    })
}

/// Swap a refresh token for a new access token.
pub async fn refresh(old: &Tokens) -> Result<Tokens, Error> {
    let rt = old.refresh_token.clone().ok_or(Error::NeedLogin)?;
    let client = http_client()?;
    let cfg = discover(&client).await?;
    let r = client
        .post(&cfg.token_endpoint)
        .form(&[("grant_type", "refresh_token"), ("refresh_token", rt.as_str()), ("client_id", CLIENT_ID)])
        .send()
        .await?;
    if !r.status().is_success() {
        return Err(Error::NeedLogin);
    }
    let t: TokenResponse = r.json().await?;
    Ok(Tokens {
        access_token: t.access_token,
        refresh_token: t.refresh_token.or(Some(rt)),
        expires_at: now() + t.expires_in.max(60),
    })
}
