use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use collections::HashMap;
use futures::{AsyncReadExt as _, FutureExt as _, future::Shared};
use gpui::{App, AppContext as _, AsyncApp, Entity, Global, Task};
use http_client::{AsyncBody, HttpClient, Method, Request as HttpRequest};
use rand::RngCore as _;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use url::form_urlencoded;
use util::ResultExt as _;

/// The public client of the Azure CLI. Microsoft allows any loopback redirect for it, and it
/// is consented for Azure SQL in most tenants, so no app registration is needed.
const CLIENT_ID: &str = "04b07795-8ddb-461a-bbee-02f9e1bf7b46";
const SCOPE: &str = "https://database.windows.net/.default offline_access openid profile";
pub const DEFAULT_TENANT: &str = "organizations";

/// Tokens this close to expiry are refreshed before use, so a long query does not start with
/// a token that expires during login.
const EXPIRY_MARGIN: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct AccountKey {
    tenant: String,
    account: Option<String>,
}

impl AccountKey {
    fn credentials_url(&self) -> String {
        format!(
            "mssql://entra/{}/{}",
            self.tenant,
            self.account.as_deref().unwrap_or("default")
        )
    }
}

struct CachedToken {
    access_token: String,
    expires_at: Instant,
}

type SharedTokenTask = Shared<Task<Result<String, Arc<anyhow::Error>>>>;

/// Keeps Entra ID access tokens in memory and refresh tokens in the system keychain. One
/// sign-in serves every database of the same account and tenant.
#[derive(Default)]
pub struct EntraAuth {
    tokens: HashMap<AccountKey, CachedToken>,
    pending: HashMap<AccountKey, SharedTokenTask>,
}

struct GlobalEntraAuth(Entity<EntraAuth>);

impl Global for GlobalEntraAuth {}

impl EntraAuth {
    pub fn init(cx: &mut App) {
        let auth = cx.new(|_| Self::default());
        cx.set_global(GlobalEntraAuth(auth));
    }

    fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalEntraAuth>().0.clone()
    }
}

/// Returns an access token for Azure SQL: from memory, from the saved refresh token, or from
/// a new sign-in in the browser. Concurrent callers for one account share one sign-in.
pub fn access_token(
    tenant: Option<&str>,
    account: Option<&str>,
    cx: &mut App,
) -> Task<Result<String>> {
    let key = AccountKey {
        tenant: tenant
            .map(str::trim)
            .filter(|tenant| !tenant.is_empty())
            .unwrap_or(DEFAULT_TENANT)
            .to_string(),
        account: account
            .map(str::trim)
            .filter(|account| !account.is_empty())
            .map(str::to_string),
    };
    let auth = EntraAuth::global(cx);
    if let Some(token) = auth.read(cx).tokens.get(&key)
        && token.expires_at > Instant::now() + EXPIRY_MARGIN
    {
        return Task::ready(Ok(token.access_token.clone()));
    }

    let pending = auth.update(cx, |auth, cx| {
        auth.pending
            .entry(key.clone())
            .or_insert_with(|| {
                let key = key.clone();
                let auth_handle = cx.entity().downgrade();
                cx.spawn(async move |_, cx| {
                    let result = acquire_token(&key, cx).await;
                    auth_handle
                        .update(cx, |auth, _| {
                            auth.pending.remove(&key);
                            if let Ok(token) = &result {
                                auth.tokens.insert(key.clone(), token.cached());
                            }
                        })
                        .ok();
                    result.map(|token| token.access_token).map_err(Arc::new)
                })
                .shared()
            })
            .clone()
    });
    cx.background_spawn(async move { pending.await.map_err(|error| anyhow!("{error:#}")) })
}

/// Forgets the account's tokens, so the next connection signs in again.
pub fn sign_out(tenant: Option<&str>, account: Option<&str>, cx: &mut App) -> Task<Result<()>> {
    let key = AccountKey {
        tenant: tenant.unwrap_or(DEFAULT_TENANT).to_string(),
        account: account.map(str::to_string),
    };
    EntraAuth::global(cx).update(cx, |auth, _| {
        auth.tokens.remove(&key);
    });
    let provider = zed_credentials_provider::global(cx);
    cx.spawn(async move |cx| {
        provider
            .delete_credentials(&key.credentials_url(), cx)
            .await
    })
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    expires_in: u64,
}

impl TokenResponse {
    fn cached(&self) -> CachedToken {
        CachedToken {
            access_token: self.access_token.clone(),
            expires_at: Instant::now() + Duration::from_secs(self.expires_in),
        }
    }
}

#[derive(Deserialize)]
struct TokenError {
    error: String,
    #[serde(default)]
    error_description: String,
}

async fn acquire_token(key: &AccountKey, cx: &mut AsyncApp) -> Result<TokenResponse> {
    let http_client = cx.update(|cx| cx.http_client());
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    let url = key.credentials_url();

    let saved_refresh_token = provider
        .read_credentials(&url, cx)
        .await
        .log_err()
        .flatten()
        .and_then(|(_, token)| String::from_utf8(token).ok());
    let response = match saved_refresh_token {
        Some(refresh_token) => match refresh(&http_client, key, &refresh_token).await {
            Ok(response) => response,
            // An expired or revoked refresh token needs a new sign-in, not an error.
            Err(error) => {
                log::info!("Entra ID refresh failed, signing in again: {error:#}");
                sign_in(&http_client, key, cx).await?
            }
        },
        None => sign_in(&http_client, key, cx).await?,
    };

    if let Some(refresh_token) = &response.refresh_token {
        provider
            .write_credentials(
                &url,
                key.account.as_deref().unwrap_or("default"),
                refresh_token.as_bytes(),
                cx,
            )
            .await
            .context("could not save the Microsoft sign-in in the keychain")
            .log_err();
    }
    Ok(response)
}

fn token_url(tenant: &str) -> String {
    format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token")
}

async fn refresh(
    http_client: &Arc<dyn HttpClient>,
    key: &AccountKey,
    refresh_token: &str,
) -> Result<TokenResponse> {
    let body = form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "refresh_token")
        .append_pair("client_id", CLIENT_ID)
        .append_pair("refresh_token", refresh_token)
        .append_pair("scope", SCOPE)
        .finish();
    post_token_request(http_client, &key.tenant, body).await
}

async fn sign_in(
    http_client: &Arc<dyn HttpClient>,
    key: &AccountKey,
    cx: &mut AsyncApp,
) -> Result<TokenResponse> {
    let (redirect_uri, callback) = oauth_callback_server::start_oauth_callback_server_with_config(
        oauth_callback_server::OAuthCallbackServerConfig {
            host: "localhost",
            preferred_port: 0,
            fallback_port: None,
            path: "/",
        },
    )
    .context("could not start the sign-in callback server")?;
    // Entra ID registers the Azure CLI redirect as `http://localhost` without a path.
    let redirect_uri = redirect_uri.trim_end_matches('/').to_string();

    let mut verifier_bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut verifier_bytes);
    let verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()).as_slice());
    let mut state_bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut state_bytes);
    let state = URL_SAFE_NO_PAD.encode(state_bytes);

    let mut authorize_url = url::Url::parse(&format!(
        "https://login.microsoftonline.com/{}/oauth2/v2.0/authorize",
        key.tenant
    ))?;
    {
        let mut query = authorize_url.query_pairs_mut();
        query
            .append_pair("client_id", CLIENT_ID)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("scope", SCOPE)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state)
            .append_pair("prompt", "select_account");
        if let Some(account) = &key.account {
            query.append_pair("login_hint", account);
        }
    }
    cx.update(|cx| cx.open_url(authorize_url.as_str()));

    let callback = callback
        .await
        .map_err(|_| anyhow!("the Microsoft sign-in was canceled"))?
        .context("the Microsoft sign-in did not finish")?;
    anyhow::ensure!(
        callback.state == state,
        "the Microsoft sign-in returned a wrong state"
    );

    let body = form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "authorization_code")
        .append_pair("client_id", CLIENT_ID)
        .append_pair("code", &callback.code)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("code_verifier", &verifier)
        .append_pair("scope", SCOPE)
        .finish();
    post_token_request(http_client, &key.tenant, body).await
}

async fn post_token_request(
    http_client: &Arc<dyn HttpClient>,
    tenant: &str,
    body: String,
) -> Result<TokenResponse> {
    let request = HttpRequest::builder()
        .method(Method::POST)
        .uri(token_url(tenant))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(AsyncBody::from(body))?;
    let mut response = http_client.send(request).await?;
    let mut text = String::new();
    response.body_mut().read_to_string(&mut text).await?;
    if !response.status().is_success() {
        let message = serde_json::from_str::<TokenError>(&text)
            .map(|error| {
                let description = error.error_description.lines().next().unwrap_or_default();
                format!("{}: {description}", error.error)
            })
            .unwrap_or(text);
        return Err(anyhow!(
            "Microsoft sign-in failed (HTTP {}): {message}",
            response.status()
        ));
    }
    serde_json::from_str(&text).context("could not read the Microsoft token response")
}
