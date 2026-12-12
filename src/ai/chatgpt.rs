use anyhow::{anyhow, ensure, Context, Result};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine as _,
};
use reqwest::{Client, Response};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use url::Url;
use uuid::Uuid;

pub(crate) const API: &str = "https://api.openai.com/v1";
const ISSUER: &str = "https://auth.openai.com";
const AUTHORIZE: &str = "https://auth.openai.com/api/accounts/authorize";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const REVOKE: &str = "https://auth.openai.com/api/accounts/oauth/revoke";
const JWKS: &str = "https://auth.openai.com/.well-known/jwks.json";
const DYNAMIC: &str = "dynamic_agent_client";
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const CALLBACK: &str = "/auth/callback";
const PLAN_REQUIRED: &str = "An eligible ChatGPT subscription and permission to use it are required for ChatGPT plan access in Ventus.";
const PLAN_INELIGIBLE: &str =
    "This ChatGPT account or workspace does not have an eligible subscription for Ventus.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountAction {
    Status,
    SignIn,
    EnablePlan,
    Cancel,
    Select,
    SignOut,
}

#[derive(Default, Serialize, Deserialize)]
struct Store {
    host_id: String,
    active: Option<String>,
    profiles: Vec<Profile>,
}
#[derive(Serialize, Deserialize)]
struct Profile {
    client_id: String,
    subject: Option<String>,
    email: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    tokens: Option<Tokens>,
}
#[derive(Serialize, Deserialize)]
struct Tokens {
    access: String,
    refresh: String,
    scopes: String,
    expires_at: i64,
}
#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    scope: Option<String>,
    expires_in: u64,
    token_type: String,
}
#[derive(Debug, Clone, Serialize)]
pub struct AccountState {
    active: Option<String>,
    profiles: Vec<AccountProfile>,
    models: Vec<PlanModel>,
    plan_access: PlanAccess,
    notice: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PlanAccess {
    Disconnected,
    PermissionRequired,
    Available,
    Ineligible,
    Unavailable,
}
#[derive(Debug, Clone, Serialize)]
struct AccountProfile {
    id: String,
    email: Option<String>,
    connected: bool,
    sharing: bool,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
struct PlanModel {
    #[serde(rename(deserialize = "slug", serialize = "id"))]
    slug: String,
    #[serde(rename(deserialize = "display_name", serialize = "name"))]
    display_name: String,
    #[serde(skip_serializing)]
    visibility: String,
}
#[derive(Deserialize)]
struct ModelCatalog {
    models: Vec<PlanModel>,
}

#[derive(Clone)]
enum Catalog {
    Models(Vec<PlanModel>),
    Ineligible,
}
struct CatalogEntry {
    token_digest: [u8; 32],
    checked_at: Instant,
    catalog: Catalog,
}
static PLAN_CATALOG: Mutex<Option<CatalogEntry>> = Mutex::new(None);

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
fn plan_allowed(scope: &str) -> bool {
    scope
        .split_ascii_whitespace()
        .any(|item| item == PLAN_SCOPE)
}
fn data_path() -> PathBuf {
    crate::utils::platform::data_dir().join("chatgpt-accounts.json")
}
fn load() -> Result<Store> {
    let bytes = match std::fs::read(data_path()) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Store::default()),
        Err(err) => return Err(err.into()),
    };
    let protected: String = serde_json::from_slice(&bytes)?;
    let clear = crate::storage::crypto::unprotect_local(&STANDARD.decode(protected)?)?;
    Ok(serde_json::from_slice(&clear)?)
}
fn save(store: &Store) -> Result<()> {
    let protected = crate::storage::crypto::protect_local(&serde_json::to_vec(store)?)?;
    crate::utils::platform::write_json_atomic(
        &data_path(),
        &Value::String(STANDARD.encode(protected)),
    )
}
async fn lock_store() -> Result<File> {
    let path = data_path().with_extension("lock");
    tokio::task::spawn_blocking(move || {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        file.lock()?;
        Ok(file)
    })
    .await?
}
pub(super) fn client() -> Result<Client> {
    Ok(Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}
fn random_value() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}
struct Attempt {
    redirect: String,
    state: String,
    nonce: String,
    verifier: String,
}

impl Attempt {
    fn new(port: u16) -> Self {
        Self {
            redirect: format!("http://127.0.0.1:{port}{CALLBACK}"),
            state: random_value(),
            nonce: random_value(),
            verifier: random_value(),
        }
    }
    fn authorize_url(
        &self,
        host: &str,
        client_id: Option<&str>,
        id_token_hint: Option<&str>,
        consent: bool,
    ) -> Result<Url> {
        let mut url = Url::parse(AUTHORIZE)?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(self.verifier.as_bytes()));
        let mut pairs = url.query_pairs_mut();
        pairs.extend_pairs([
            ("client_id", client_id.unwrap_or(DYNAMIC)),
            ("ext_agent_host_id", host),
            ("response_type", "code"),
            ("redirect_uri", &self.redirect),
            ("scope", SCOPES),
            ("resource", API),
            ("state", &self.state),
            ("nonce", &self.nonce),
            ("code_challenge_method", "S256"),
            ("code_challenge", &challenge),
        ]);
        if client_id.is_none() {
            pairs.append_pair("agent_name_hint", "Ventus");
        }
        if let Some(hint) = id_token_hint {
            pairs.append_pair("id_token_hint", hint);
        }
        if consent {
            pairs.append_pair("prompt", "consent");
        }
        drop(pairs);
        Ok(url)
    }
    fn parse_callback(
        &self,
        line: &str,
        selected: Option<&str>,
    ) -> Result<Option<(String, String)>> {
        let mut words = line.split_ascii_whitespace();
        if words.next() != Some("GET") {
            return Ok(None);
        }
        let Some(target) = words.next().filter(|s| s.starts_with("/auth/callback?")) else {
            return Ok(None);
        };
        let url = Url::parse(&format!("http://127.0.0.1{target}"))?;
        let mut query = std::collections::HashMap::new();
        for (key, value) in url.query_pairs() {
            if query.insert(key, value).is_some() {
                return Ok(None);
            }
        }
        if query.get("state").map(|v| v.as_ref()) != Some(self.state.as_str()) {
            return Ok(None);
        }
        ensure!(
            !query.contains_key("error"),
            "ChatGPT sign-in was declined. Try again in AI Settings."
        );
        let issued = query
            .get("client_id")
            .map(|s| s.as_ref())
            .or(selected)
            .unwrap_or("");
        ensure!(
            issued.starts_with("oaiapp_") && issued.len() <= 256,
            "ChatGPT did not return a valid registration."
        );
        ensure!(
            selected.is_none_or(|id| id == issued),
            "ChatGPT returned a different registration."
        );
        let code = query
            .get("code")
            .filter(|s| !s.is_empty())
            .context("ChatGPT did not return an authorization code.")?;
        Ok(Some((issued.into(), code.to_string())))
    }
}

async fn listen(
    listener: TcpListener,
    attempt: &Attempt,
    selected: Option<&str>,
) -> Result<(String, String)> {
    tokio::time::timeout(Duration::from_secs(240), async {
        loop {
            let (mut stream, _) = listener.accept().await?;
            let mut request = [0; 8192];
            let parsed = tokio::time::timeout(Duration::from_secs(2), async {
                let mut end = 0;
                while end < request.len() {
                    let received = stream.read(&mut request[end..]).await?;
                    if received == 0 { break; }
                    end += received;
                    if let Some(line_end) = request[..end].iter().position(|b| *b == b'\n') {
                        if let Ok(line) = std::str::from_utf8(&request[..line_end]) {
                            return attempt.parse_callback(line, selected);
                        }
                        break;
                    }
                }
                Ok(None)
            }).await.unwrap_or(Ok(None));
            let (status, message) = match &parsed {
                Ok(Some(_)) => ("200 OK", "Authorization received. Return to Ventus to finish connecting."),
                Err(_) => ("400 Bad Request", "Sign-in could not finish. Return to Ventus."),
                Ok(None) => ("400 Bad Request", "This is not the pending Ventus sign-in."),
            };
            let reply = format!("HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{message}", message.len());
            let _ = tokio::time::timeout(Duration::from_secs(1), stream.write_all(reply.as_bytes())).await;
            if let Some(result) = parsed? { return Ok(result); }
        }
    }).await.map_err(|_| anyhow!("ChatGPT sign-in timed out. Try again in AI Settings."))?
}

fn open_browser(url: &Url) -> Result<()> {
    #[cfg(windows)]
    {
        use windows::{
            core::HSTRING,
            Win32::{
                Foundation::HWND,
                UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
            },
        };
        let target = HSTRING::from(url.as_str());
        let result = unsafe {
            ShellExecuteW(
                HWND(0),
                windows::core::w!("open"),
                &target,
                None,
                None,
                SW_SHOWNORMAL,
            )
        };
        ensure!(result.0 as isize > 32, "Could not open the system browser.");
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = url;
        anyhow::bail!("ChatGPT sign-in is supported in the Windows desktop build.");
    }
}

async fn token_exchange(params: &[(&str, &str)]) -> Result<TokenResponse> {
    let response = client()?
        .post(TOKEN)
        .timeout(Duration::from_secs(20))
        .form(params)
        .send()
        .await
        .map_err(|_| anyhow!("Could not reach ChatGPT sign-in."))?;
    if !response.status().is_success() {
        return Err(request_error(response).await);
    }
    let value: TokenResponse = response
        .json()
        .await
        .map_err(|_| anyhow!("ChatGPT returned an invalid token response."))?;
    ensure!(
        value.token_type.eq_ignore_ascii_case("bearer") && !value.access_token.is_empty(),
        "ChatGPT returned an invalid access token."
    );
    Ok(value)
}

async fn identity(token: &str, audience: &str, nonce: &str) -> Result<(String, Option<String>)> {
    let (signed, signature) = token
        .rsplit_once('.')
        .context("Invalid ChatGPT ID token.")?;
    let (header, payload) = signed
        .split_once('.')
        .context("Invalid ChatGPT ID token.")?;
    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header)?)?;
    ensure!(
        header["alg"] == "RS256",
        "Unsupported ChatGPT ID token algorithm."
    );
    let kid = header["kid"]
        .as_str()
        .context("Missing ChatGPT signing key ID.")?;
    let keys: Value = client()?
        .get(JWKS)
        .timeout(Duration::from_secs(20))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let key = keys["keys"]
        .as_array()
        .and_then(|keys| {
            keys.iter().find(|k| {
                k["kid"] == kid
                    && k["kty"] == "RSA"
                    && k["use"].as_str().is_none_or(|usage| usage == "sig")
                    && k["alg"].as_str().is_none_or(|alg| alg == "RS256")
            })
        })
        .context("ChatGPT signing key was not found.")?;
    let public = ring::signature::RsaPublicKeyComponents {
        n: URL_SAFE_NO_PAD.decode(key["n"].as_str().context("Invalid signing key.")?)?,
        e: URL_SAFE_NO_PAD.decode(key["e"].as_str().context("Invalid signing key.")?)?,
    };
    public
        .verify(
            &ring::signature::RSA_PKCS1_2048_8192_SHA256,
            signed.as_bytes(),
            &URL_SAFE_NO_PAD.decode(signature)?,
        )
        .map_err(|_| anyhow!("ChatGPT identity signature could not be verified."))?;
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload)?)?;
    validate_identity(&claims, audience, nonce, now())
}

fn validate_identity(
    claims: &Value,
    audience: &str,
    nonce: &str,
    current_time: i64,
) -> Result<(String, Option<String>)> {
    let aud = &claims["aud"];
    let audience_matches = aud == audience
        || aud.as_array().is_some_and(|ids| {
            ids.iter().any(|id| id == audience) && (ids.len() == 1 || claims["azp"] == audience)
        });
    ensure!(
        audience_matches
            && claims["azp"].as_str().is_none_or(|azp| azp == audience)
            && claims["iss"] == ISSUER
            && claims["nonce"] == nonce
            && claims["exp"].as_i64().is_some_and(|exp| exp > current_time)
            && claims["nbf"].as_i64().is_none_or(|nbf| nbf <= current_time),
        "ChatGPT identity could not be verified for this sign-in."
    );
    let subject = claims["sub"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("ChatGPT did not return an account ID.")?;
    Ok((subject.into(), claims["email"].as_str().map(str::to_string)))
}

async fn sign_in(selected: Option<&str>, consent: bool) -> Result<()> {
    let (host, hint) = {
        let _guard = lock_store().await?;
        let mut store = load()?;
        let hint = selected
            .map(|id| {
                store
                    .profiles
                    .iter()
                    .find(|p| p.client_id == id)
                    .context("This ChatGPT connection no longer exists.")
                    .map(|profile| profile.id_token.clone())
            })
            .transpose()?
            .flatten();
        if store.host_id.is_empty() {
            store.host_id = format!("urn:uuid:{}", Uuid::new_v4());
            save(&store)?;
        }
        (store.host_id, hint)
    };
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let attempt = Attempt::new(listener.local_addr()?.port());
    open_browser(&attempt.authorize_url(&host, selected, hint.as_deref(), consent)?)?;
    let (id, code) = listen(listener, &attempt, selected).await?;
    {
        let _guard = lock_store().await?;
        let mut store = load()?;
        if !store.profiles.iter().any(|p| p.client_id == id) {
            ensure!(
                selected.is_none(),
                "This ChatGPT connection no longer exists."
            );
            store.profiles.push(Profile {
                client_id: id.clone(),
                subject: None,
                email: None,
                id_token: None,
                tokens: None,
            });
            save(&store)?;
        }
    }
    let response = token_exchange(&[
        ("grant_type", "authorization_code"),
        ("client_id", &id),
        ("code", &code),
        ("code_verifier", &attempt.verifier),
        ("redirect_uri", &attempt.redirect),
        ("resource", API),
    ])
    .await?;
    let id_token = response
        .id_token
        .as_deref()
        .context("ChatGPT did not return a verifiable identity.")?;
    let (subject, email) = identity(id_token, &id, &attempt.nonce).await?;
    let _guard = lock_store().await?;
    let mut store = load()?;
    let profile = store
        .profiles
        .iter_mut()
        .find(|p| p.client_id == id)
        .context("ChatGPT connection no longer exists.")?;
    ensure!(
        profile
            .subject
            .as_deref()
            .is_none_or(|saved| saved == subject),
        "Choose the original ChatGPT account for this connection."
    );
    profile.subject = Some(subject);
    profile.email = email;
    profile.id_token = response.id_token;
    profile.tokens = Some(Tokens {
        access: response.access_token,
        refresh: response.refresh_token.unwrap_or_default(),
        expires_at: now().saturating_add(i64::try_from(response.expires_in).unwrap_or(0)),
        scopes: response.scope.unwrap_or_default(),
    });
    store.active = Some(id);
    save(&store)
}

pub(super) fn active_connection() -> Option<String> {
    load().ok()?.active
}

async fn access_token(id: &str) -> Result<String> {
    let _guard = lock_store().await?;
    let mut store = load()?;
    ensure!(
        store.active.as_deref() == Some(id),
        "Choose an active ChatGPT connection in AI Settings."
    );
    let profile = store
        .profiles
        .iter_mut()
        .find(|p| p.client_id == id)
        .context("This ChatGPT connection no longer exists.")?;
    let tokens = profile
        .tokens
        .as_mut()
        .context("Connect ChatGPT in AI Settings.")?;
    ensure!(plan_allowed(&tokens.scopes), "{PLAN_REQUIRED}");
    if tokens.expires_at <= now() + 90 {
        ensure!(
            !tokens.refresh.is_empty(),
            "Reconnect ChatGPT in AI Settings."
        );
        let response = match token_exchange(&[
            ("grant_type", "refresh_token"),
            ("client_id", id),
            ("refresh_token", &tokens.refresh),
            ("resource", API),
        ])
        .await
        {
            Ok(response) => response,
            Err(error) => {
                if error
                    .downcast_ref::<RequestFailure>()
                    .is_some_and(RequestFailure::unusable_refresh_token)
                {
                    profile.tokens = None;
                    save(&store)?;
                }
                return Err(error);
            }
        };
        tokens.access = response.access_token;
        tokens.expires_at = now().saturating_add(i64::try_from(response.expires_in).unwrap_or(0));
        if let Some(refresh) = response.refresh_token {
            tokens.refresh = refresh;
        }
        if let Some(scope) = response.scope {
            tokens.scopes = scope;
        }
        let allowed = plan_allowed(&tokens.scopes);
        let access = tokens.access.clone();
        save(&store)?;
        ensure!(allowed, "{PLAN_REQUIRED}");
        return Ok(access);
    }
    Ok(tokens.access.clone())
}

#[derive(Debug)]
struct RequestFailure {
    status: reqwest::StatusCode,
    code: String,
    request_id: Option<String>,
}

impl RequestFailure {
    fn plan_ineligible(&self) -> bool {
        self.status == reqwest::StatusCode::FORBIDDEN
            && self.code == "subscription_sharing_user_not_eligible"
    }
    fn unusable_refresh_token(&self) -> bool {
        matches!(
            self.code.as_str(),
            "invalid_grant"
                | "invalid_refresh_token"
                | "token_expired"
                | "refresh_token_expired"
                | "refresh_token_invalidated"
                | "refresh_token_reused"
        )
    }
}

impl std::fmt::Display for RequestFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self.code.as_str() {
            "subscription_sharing_usage_limit_exceeded" => "ChatGPT plan usage limit reached. Check Manage usage in AI Settings.",
            "subscription_sharing_user_not_eligible" => PLAN_INELIGIBLE,
            "subscription_sharing_unsupported_capability" => "The selected ChatGPT model does not support part of this request. Try a different available model or remove the attachment.",
            "subscription_sharing_usage_unavailable" => "ChatGPT could not check usage availability. Try again later.",
            _ if self.unusable_refresh_token() || self.status == reqwest::StatusCode::UNAUTHORIZED => "Reconnect ChatGPT in AI Settings.",
            _ if self.status == reqwest::StatusCode::FORBIDDEN => "This ChatGPT connection does not allow the request. Check plan access in AI Settings.",
            _ if self.status == reqwest::StatusCode::TOO_MANY_REQUESTS => "ChatGPT is limiting requests. Try again later.",
            _ => "ChatGPT could not complete the request.",
        };
        write!(f, "{message} (HTTP {}", self.status.as_u16())?;
        if !self.code.is_empty() {
            write!(f, ", {}", self.code)?;
        }
        if let Some(id) = &self.request_id {
            write!(f, ", request {id}")?;
        }
        write!(f, ")")
    }
}

impl std::error::Error for RequestFailure {}

pub(super) async fn request_error(response: Response) -> anyhow::Error {
    fn safe_identifier(value: &str) -> Option<String> {
        (!value.is_empty()
            && value.len() <= 128
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
        .then(|| value.to_string())
    }
    let status = response.status();
    let request_id = response
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .and_then(safe_identifier);
    let data: Value = response.json().await.unwrap_or_default();
    let code = data["error"]["code"]
        .as_str()
        .or_else(|| data["error"].as_str())
        .and_then(safe_identifier)
        .unwrap_or_default();
    RequestFailure {
        status,
        code,
        request_id,
    }
    .into()
}

fn plan_ineligible(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<RequestFailure>()
        .is_some_and(RequestFailure::plan_ineligible)
}

fn save_catalog(token: &str, catalog: Catalog) {
    *PLAN_CATALOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(CatalogEntry {
        token_digest: Sha256::digest(token.as_bytes()).into(),
        checked_at: Instant::now(),
        catalog,
    });
}

pub(super) fn record_plan_error(token: &str, error: &anyhow::Error) {
    if plan_ineligible(error) {
        save_catalog(token, Catalog::Ineligible);
    }
}

async fn model_catalog(access: &str, refresh: bool) -> Result<Catalog> {
    let digest: [u8; 32] = Sha256::digest(access.as_bytes()).into();
    if let Some(entry) = PLAN_CATALOG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|entry| {
            entry.token_digest == digest
                && (!refresh && entry.checked_at.elapsed() < Duration::from_secs(300)
                    || matches!(entry.catalog, Catalog::Ineligible))
        })
    {
        return Ok(entry.catalog.clone());
    }
    let response = client()?
        .get(format!("{API}/models"))
        .timeout(Duration::from_secs(20))
        .bearer_auth(access)
        .send()
        .await?;
    let catalog = if response.status().is_success() {
        let result: ModelCatalog = response.json().await?;
        Catalog::Models(
            result
                .models
                .into_iter()
                .filter(|m| m.visibility == "list" && !m.slug.is_empty())
                .collect(),
        )
    } else {
        let error = request_error(response).await;
        if !plan_ineligible(&error) {
            return Err(error);
        }
        Catalog::Ineligible
    };
    save_catalog(access, catalog.clone());
    Ok(catalog)
}

pub(super) async fn token_for_model(id: &str, model: &str) -> Result<String> {
    ensure!(
        !model.trim().is_empty(),
        "Choose a ChatGPT model in the model picker."
    );
    let access = access_token(id).await?;
    match model_catalog(&access, false).await? {
        Catalog::Ineligible => anyhow::bail!("{PLAN_INELIGIBLE}"),
        Catalog::Models(models) => ensure!(
            models.iter().any(|available| available.slug == model),
            "This model is unavailable for the selected ChatGPT account. Choose an available model in the model picker."
        ),
    }
    Ok(access)
}
async fn sign_out(selected: Option<&str>) -> Result<Option<String>> {
    let _guard = lock_store().await?;
    let mut store = load()?;
    let selected = selected
        .or(store.active.as_deref())
        .context("Choose a ChatGPT connection.")?;
    let profile = store
        .profiles
        .iter_mut()
        .find(|p| p.client_id == selected)
        .context("This ChatGPT connection no longer exists.")?;
    let mut notice = None;
    if let Some(tokens) = &profile.tokens {
        if !tokens.refresh.is_empty() {
            let mut revoked = false;
            if let Ok(client) = client() {
                for delay in [0, 200, 600] {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    if let Ok(response) = client
                        .post(REVOKE)
                        .timeout(Duration::from_secs(4))
                        .form(&[
                            ("token", tokens.refresh.as_str()),
                            ("token_type_hint", "refresh_token"),
                            ("client_id", profile.client_id.as_str()),
                        ])
                        .send()
                        .await
                    {
                        if response.status().is_success() {
                            revoked = true;
                            break;
                        }
                        if !response.status().is_server_error() {
                            break;
                        }
                    }
                }
            }
            if !revoked {
                notice = Some("Signed out locally. Remote revocation could not be confirmed. You can disconnect Ventus in ChatGPT Settings.".into());
            }
        }
    }
    profile.tokens = None;
    profile.id_token = None;
    save(&store)?;
    Ok(notice)
}

pub async fn account_action(action: AccountAction, profile: Option<&str>) -> AccountState {
    let result: Result<Option<String>> = async {
        match action {
            AccountAction::Status => Ok(None),
            AccountAction::SignIn | AccountAction::EnablePlan => {
                let consent = action == AccountAction::EnablePlan;
                ensure!(
                    !consent || profile.is_some(),
                    "Choose an existing ChatGPT connection."
                );
                sign_in(profile, consent).await?;
                Ok(None)
            }
            AccountAction::Cancel => Ok(Some("ChatGPT sign-in cancelled.".into())),
            AccountAction::Select => {
                let _guard = lock_store().await?;
                let mut store = load()?;
                let id = profile.context("Choose a ChatGPT connection.")?;
                ensure!(
                    store
                        .profiles
                        .iter()
                        .any(|p| p.client_id == id && p.subject.is_some()),
                    "Reconnect this ChatGPT account first."
                );
                store.active = Some(id.into());
                save(&store)?;
                Ok(None)
            }
            AccountAction::SignOut => sign_out(profile).await,
        }
    }
    .await;
    let mut notice = result.unwrap_or_else(|err| Some(err.to_string()));
    let mut store = match load() {
        Ok(store) => store,
        Err(_) => {
            notice = Some("Ventus could not read its protected ChatGPT connections.".into());
            Store::default()
        }
    };
    let mut models = Vec::new();
    let mut plan_access = PlanAccess::Disconnected;
    if let Some(active) = store.active.as_deref() {
        if let Some(tokens) = store
            .profiles
            .iter()
            .find(|p| p.client_id == active)
            .and_then(|p| p.tokens.as_ref())
        {
            plan_access = if plan_allowed(&tokens.scopes) {
                let catalog = async {
                    let access = access_token(active).await?;
                    model_catalog(&access, true).await
                }
                .await;
                match catalog {
                    Ok(Catalog::Models(list)) if !list.is_empty() => {
                        models = list;
                        PlanAccess::Available
                    }
                    Ok(Catalog::Models(_)) => PlanAccess::Unavailable,
                    Ok(Catalog::Ineligible) => PlanAccess::Ineligible,
                    Err(error) => {
                        if notice.is_none() {
                            notice = Some(error.to_string());
                        }
                        // Refresh can revoke credentials or return a narrower grant.
                        if let Ok(updated) = load() {
                            store = updated;
                        }
                        PlanAccess::Unavailable
                    }
                }
            } else {
                PlanAccess::PermissionRequired
            };
        }
    }
    let profiles: Vec<_> = store
        .profiles
        .into_iter()
        .map(|p| {
            let sharing = p
                .tokens
                .as_ref()
                .is_some_and(|tokens| plan_allowed(&tokens.scopes));
            AccountProfile {
                id: p.client_id,
                email: p.email,
                connected: p.tokens.is_some(),
                sharing,
            }
        })
        .collect();
    match profiles
        .iter()
        .find(|p| Some(&p.id) == store.active.as_ref())
    {
        Some(profile) if profile.connected && !profile.sharing => {
            plan_access = PlanAccess::PermissionRequired;
        }
        Some(profile) if profile.connected => {}
        _ => plan_access = PlanAccess::Disconnected,
    }
    AccountState {
        active: store.active,
        profiles,
        models,
        plan_access,
        notice,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn callback_requires_state_and_preserves_issued_client() {
        let attempt = Attempt::new(1455);
        let url = attempt
            .authorize_url("urn:uuid:fixture", None, None, false)
            .unwrap();
        assert_eq!(
            url.query_pairs().find(|p| p.0 == "client_id").unwrap().1,
            DYNAMIC
        );
        assert!(attempt
            .parse_callback("GET /auth/callback?state=wrong&code=test HTTP/1.1", None)
            .unwrap()
            .is_none());
        let line = format!(
            "GET /auth/callback?state={}&code=test&client_id=oaiapp_example HTTP/1.1",
            attempt.state
        );
        assert_eq!(
            attempt.parse_callback(&line, None).unwrap().unwrap().0,
            "oaiapp_example"
        );
        assert!(attempt.parse_callback(&line, Some("oaiapp_other")).is_err());
    }

    #[tokio::test]
    async fn loopback_listener_accepts_only_the_pending_attempt() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let attempt = Attempt::new(listener.local_addr().unwrap().port());
        let mut valid = Url::parse(&attempt.redirect).unwrap();
        valid.query_pairs_mut().extend_pairs([
            ("state", attempt.state.as_str()),
            ("code", "fixture-code"),
            ("client_id", "oaiapp_fixture"),
        ]);
        let send = async {
            let client = Client::builder().no_proxy().build().unwrap();
            let wrong = client
                .get(format!("{}?state=other", attempt.redirect))
                .send()
                .await
                .unwrap();
            assert_eq!(wrong.status(), reqwest::StatusCode::BAD_REQUEST);
            let valid = client.get(valid).send().await.unwrap();
            assert_eq!(valid.status(), reqwest::StatusCode::OK);
        };
        let (callback, ()) = tokio::join!(listen(listener, &attempt, None), send);
        assert_eq!(
            callback.unwrap(),
            ("oaiapp_fixture".into(), "fixture-code".into())
        );
    }

    #[test]
    fn identity_and_plan_permission_are_separate_checks() {
        let claims =
            json!({"sub":"example","iss":ISSUER,"aud":"oaiapp_account","nonce":"nonce","exp":500});
        assert!(validate_identity(&claims, "oaiapp_account", "nonce", 400).is_ok());
        assert!(validate_identity(&claims, "oaiapp_other", "nonce", 400).is_err());
        assert!(validate_identity(&claims, "oaiapp_account", "wrong", 400).is_err());
        assert!(validate_identity(&claims, "oaiapp_account", "nonce", 500).is_err());
        assert!(!plan_allowed("openid email"));
        assert!(plan_allowed(SCOPES));
    }
}
