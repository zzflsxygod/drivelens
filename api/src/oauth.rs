// SPDX-License-Identifier: AGPL-3.0-or-later
//! api_level 26: a small OAuth 2.1 authorization server for the MCP endpoint (see mcp.rs), so MCP clients that only
//! speak OAuth (claude.ai custom connectors, Claude Desktop / mobile, other agents) can connect.
//!
//! - Discovery: protected resource metadata (RFC 9728) and authorization server metadata (RFC 8414), served by
//!   drivelens-api itself; the issuer is the server's public URL (`DRIVELENS_PUBLIC_URL`, else the request's host).
//! - Clients register themselves (dynamic client registration, RFC 7591); every client is public
//!   (`token_endpoint_auth_method` "none"), so PKCE S256 is required on every authorization request.
//! - Authorize page: the owner types a **read-only pairing code** made in the DriveLens web app (Settings › Connect AI
//!   assistant, i.e. `POST /api/auth/pairings` with `scope: read`). The code is redeemed there; the token endpoint then
//!   creates one read-only device ("<client name> (MCP)") that shows up in Settings › Devices and can be revoked.
//! - Tokens: `dlm_` access tokens (1 hour) and `dlr_` refresh tokens (rotated on every use), each bound to that device;
//!   revoking or expiring the device deletes them (ON DELETE CASCADE). Only their SHA-256 is stored.
//!
//! Tokens and codes are never logged. Tables live in the `drivelens` schema and are created at startup when the MCP
//! endpoint is on (idempotent, never fatal: without them OAuth answers 503 and header tokens keep working).
use super::*;
use crate::auth::{client_ip, key_of, sha256, trust_proxy_headers};
use axum::extract::{ConnectInfo, Extension, Form};
use axum::http::HeaderMap;
use base64ct::{Base64UrlUnpadded, Encoding as _};
use reqwest::Url;
use std::net::SocketAddr;

pub const ACCESS_PREFIX: &str = "dlm_";
pub const REFRESH_PREFIX: &str = "dlr_";
const CLIENT_PREFIX: &str = "dlc_";
const ACCESS_TTL_SECS: i64 = 3600;
/// Refresh tokens: sliding, renewed on every refresh, never past the device's own expiry.
const REFRESH_TTL_DAYS: i32 = 365;
const CODE_TTL_SECS: i32 = 300;
const MAX_CLIENTS: i64 = 200;
const MAX_REDIRECTS: usize = 10;
const URI_MAX: usize = 500;
const CLIENT_NAME_MAX: usize = 40;

const CLIENTS_DDL: &str = "CREATE TABLE IF NOT EXISTS drivelens.oauth_clients (
    client_id text PRIMARY KEY,
    client_name text NOT NULL,
    redirect_uris text[] NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now())";
const CODES_DDL: &str = "CREATE TABLE IF NOT EXISTS drivelens.oauth_codes (
    code_hash bytea PRIMARY KEY CHECK (length(code_hash) = 32),
    client_id text NOT NULL REFERENCES drivelens.oauth_clients(client_id) ON DELETE CASCADE,
    redirect_uri text NOT NULL,
    code_challenge text NOT NULL,
    device_ttl_days integer CHECK (device_ttl_days BETWEEN 1 AND 365),
    expires_at timestamptz NOT NULL)";
const TOKENS_DDL: &str = "CREATE TABLE IF NOT EXISTS drivelens.oauth_tokens (
    token_hash bytea PRIMARY KEY CHECK (length(token_hash) = 32),
    kind text NOT NULL CHECK (kind IN ('access', 'refresh')),
    device_id bigint NOT NULL REFERENCES drivelens.devices(id) ON DELETE CASCADE,
    client_id text NOT NULL REFERENCES drivelens.oauth_clients(client_id) ON DELETE CASCADE,
    expires_at timestamptz NOT NULL)";
const SETUP: &str = "MCP OAuth is not available: the API cannot create drivelens.oauth_clients / oauth_codes / oauth_tokens (it needs device auth and CREATE on the drivelens schema); as the TeslaMate DB admin, re-run deploy/setup.sql once and restart the API. Read-only device tokens in the Authorization header keep working.";

/// Idempotent and never fatal; only called when DRIVELENS_MCP is on (after auth::try_migrate: tokens reference devices).
pub async fn try_migrate(db: &PgPool) {
    for (name, ddl) in [("drivelens.oauth_clients", CLIENTS_DDL), ("drivelens.oauth_codes", CODES_DDL), ("drivelens.oauth_tokens", TOKENS_DDL)] {
        let exists = sqlx::query_scalar::<_, bool>("SELECT to_regclass($1) IS NOT NULL").bind(name).fetch_one(db).await.unwrap_or(false);
        if exists { continue; }
        if let Err(e) = sqlx::query(ddl).execute(db).await {
            tracing::warn!("MCP OAuth disabled: cannot create {name} ({e}). {SETUP}");
            return;
        }
    }
}

/// The three tables exist and are writable, and device auth is on. Checked on every OAuth request (cheap; follows fixes).
pub async fn tables_ok(s: &AppState) -> bool {
    s.auth.available() && sqlx::query_scalar::<_, bool>(
        "SELECT to_regclass('drivelens.oauth_clients') IS NOT NULL AND to_regclass('drivelens.oauth_codes') IS NOT NULL
           AND to_regclass('drivelens.oauth_tokens') IS NOT NULL
           AND has_table_privilege('drivelens.oauth_clients', 'SELECT,INSERT,UPDATE,DELETE')
           AND has_table_privilege('drivelens.oauth_codes', 'SELECT,INSERT,UPDATE,DELETE')
           AND has_table_privilege('drivelens.oauth_tokens', 'SELECT,INSERT,UPDATE,DELETE')")
        .fetch_one(&s.db).await.unwrap_or(false)
}

// ---------------- helpers ----------------
fn random_token(prefix: &str, bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    getrandom::getrandom(&mut b).expect("OS random number generator");
    format!("{prefix}{}", Base64UrlUnpadded::encode_string(&b))
}

/// The server's public base URL (no trailing slash): DRIVELENS_PUBLIC_URL, else X-Forwarded-Proto (cloudflared and
/// most proxies set it) + Host; plain http only for localhost.
pub fn public_base(h: &HeaderMap) -> String {
    if let Ok(v) = std::env::var("DRIVELENS_PUBLIC_URL") {
        let v = v.trim().trim_end_matches('/');
        if !v.is_empty() { return v.to_string(); }
    }
    let host = h.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("localhost").trim().to_string();
    let proto = h.get("x-forwarded-proto").and_then(|v| v.to_str().ok()).and_then(|v| v.split(',').next()).map(|v| v.trim().to_ascii_lowercase())
        .filter(|p| p == "http" || p == "https")
        .unwrap_or_else(|| if is_local_host(&host) { "http".into() } else { "https".into() });
    format!("{proto}://{host}")
}
fn is_local_host(host: &str) -> bool {
    let h = host.rsplit_once(':').map_or(host, |(h, p)| if p.chars().all(|c| c.is_ascii_digit()) { h } else { host });
    matches!(h, "localhost" | "127.0.0.1" | "[::1]")
}
pub fn resource_url(h: &HeaderMap) -> String { format!("{}/mcp", public_base(h)) }

fn loopback(u: &Url) -> bool { u.scheme() == "http" && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")) }

/// A redirect URI a client may register: https (any host), or http on a loopback host (native apps, RFC 8252).
/// No fragment, no credentials.
pub fn valid_redirect(raw: &str) -> bool {
    if raw.len() > URI_MAX { return false; }
    let Ok(u) = Url::parse(raw) else { return false };
    if u.fragment().is_some() || !u.username().is_empty() || u.password().is_some() || u.host_str().is_none() { return false; }
    u.scheme() == "https" || loopback(&u)
}
/// Exact match, except that loopback redirects match on any port (RFC 8252 section 7.3; Claude Code picks a free port).
pub fn redirect_matches(registered: &[String], given: &str) -> bool {
    if registered.iter().any(|r| r == given) { return true; }
    let Ok(g) = Url::parse(given) else { return false };
    if !loopback(&g) { return false; }
    registered.iter().filter_map(|r| Url::parse(r).ok()).any(|r| loopback(&r) && r.host_str() == g.host_str()
        && r.path() == g.path() && r.query() == g.query())
}
/// PKCE S256: BASE64URL(SHA256(verifier)) == challenge; verifier 43–128 unreserved characters.
pub fn pkce_ok(verifier: &str, challenge: &str) -> bool {
    let okc = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~');
    (43..=128).contains(&verifier.len()) && verifier.chars().all(okc)
        && crate::auth::constant_time_eq(&sha256(&Base64UrlUnpadded::encode_string(&sha256(verifier))), &sha256(challenge))
}
fn clean_client_name(s: Option<&str>) -> String {
    let n: String = s.unwrap_or("").chars().filter(|c| !c.is_control()).collect();
    let n: String = n.trim().chars().take(CLIENT_NAME_MAX).collect();
    let n = n.trim().to_string();
    if n.is_empty() { "AI assistant".into() } else { n }
}
/// Device name shown in Settings › Devices, e.g. "Claude (MCP)".
pub fn device_name(client_name: &str) -> String {
    let base: String = client_name.chars().take(CLIENT_NAME_MAX).collect();
    format!("{} (MCP)", base.trim())
}
fn resource_ok(h: &HeaderMap, resource: Option<&str>) -> bool {
    let Some(r) = resource.map(str::trim).filter(|r| !r.is_empty()) else { return true };
    let want = resource_url(h);
    let r = r.trim_end_matches('/');
    r == want || r == public_base(h)
}

fn json_no_store(status: StatusCode, v: serde_json::Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store"), (header::PRAGMA, "no-cache")], Json(v)).into_response()
}
fn oauth_error(status: StatusCode, error: &str, desc: &str) -> Response {
    json_no_store(status, serde_json::json!({"error": error, "error_description": desc}))
}
fn unavailable() -> Response { oauth_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable", SETUP) }

// ---------------- discovery ----------------
/// GET /.well-known/oauth-protected-resource[/mcp] (RFC 9728)
pub async fn protected_resource(headers: HeaderMap) -> Response {
    let base = public_base(&headers);
    Json(serde_json::json!({
        "resource": format!("{base}/mcp"),
        "authorization_servers": [base],
        "scopes_supported": ["read"],
        "bearer_methods_supported": ["header"],
        "resource_name": "DriveLens",
    })).into_response()
}

/// GET /.well-known/oauth-authorization-server (RFC 8414)
pub async fn authorization_server(headers: HeaderMap) -> Response {
    let base = public_base(&headers);
    Json(serde_json::json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/oauth/authorize"),
        "token_endpoint": format!("{base}/oauth/token"),
        "registration_endpoint": format!("{base}/oauth/register"),
        "revocation_endpoint": format!("{base}/oauth/revoke"),
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "revocation_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": ["read"],
        "authorization_response_iss_parameter_supported": true,
        "service_documentation": "https://github.com/zzflsxygod/drivelens/blob/main/docs/install.md",
    })).into_response()
}

// ---------------- dynamic client registration ----------------
#[derive(Deserialize)]
pub struct RegisterBody {
    redirect_uris: Option<Vec<String>>,
    client_name: Option<String>,
    grant_types: Option<Vec<String>>,
    response_types: Option<Vec<String>>,
}

/// POST /oauth/register (RFC 7591). Public clients only. At most MAX_CLIENTS: registrations that never got a token
/// are removed after a day.
pub async fn register(State(s): State<AppState>, body: axum::body::Bytes) -> Result<Response, ApiError> {
    if !tables_ok(&s).await { return Ok(unavailable()); }
    let bad = |d: &str| oauth_error(StatusCode::BAD_REQUEST, "invalid_client_metadata", d);
    let Ok(b) = serde_json::from_slice::<RegisterBody>(&body) else { return Ok(bad("the body must be a JSON object")) };
    let uris = b.redirect_uris.unwrap_or_default();
    if uris.is_empty() || uris.len() > MAX_REDIRECTS {
        return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_redirect_uri", "1-10 redirect_uris are required"));
    }
    if let Some(u) = uris.iter().find(|u| !valid_redirect(u)) {
        return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_redirect_uri",
            &format!("redirect URI not allowed (https, or http on localhost / 127.0.0.1 / [::1]): {}", u.chars().take(100).collect::<String>())));
    }
    if b.grant_types.as_ref().is_some_and(|g| g.iter().any(|g| g != "authorization_code" && g != "refresh_token")) {
        return Ok(bad("only the authorization_code and refresh_token grants are supported"));
    }
    if b.response_types.as_ref().is_some_and(|r| r.iter().any(|r| r != "code")) { return Ok(bad("only response_type code is supported")); }
    let name = clean_client_name(b.client_name.as_deref());
    // registrations that never led to a token are dropped after a day (DCR clients register on every new connection)
    sqlx::query("DELETE FROM drivelens.oauth_clients c WHERE c.created_at < now() - interval '1 day'
                   AND NOT EXISTS (SELECT 1 FROM drivelens.oauth_tokens t WHERE t.client_id = c.client_id)").execute(&s.db).await?;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM drivelens.oauth_clients").fetch_one(&s.db).await?;
    if n >= MAX_CLIENTS {
        tracing::warn!("MCP OAuth: client registration refused, {n} clients registered");
        return Ok(oauth_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable", "too many registered clients; try again tomorrow"));
    }
    let id = random_token(CLIENT_PREFIX, 16);
    let issued: i64 = sqlx::query_scalar("INSERT INTO drivelens.oauth_clients (client_id, client_name, redirect_uris) VALUES ($1, $2, $3)
        RETURNING floor(extract(epoch FROM created_at))::int8").bind(&id).bind(&name).bind(&uris).fetch_one(&s.db).await?;
    tracing::info!("MCP OAuth: client registered ({name})");
    Ok(json_no_store(StatusCode::CREATED, serde_json::json!({
        "client_id": id, "client_id_issued_at": issued, "client_name": name, "redirect_uris": uris,
        "grant_types": ["authorization_code", "refresh_token"], "response_types": ["code"],
        "token_endpoint_auth_method": "none", "scope": "read",
    })))
}

// ---------------- authorize page ----------------
#[derive(Deserialize, Default, Clone)]
pub struct AuthorizeParams {
    response_type: Option<String>,
    client_id: Option<String>,
    redirect_uri: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    state: Option<String>,
    scope: Option<String>,
    resource: Option<String>,
    // form only
    code: Option<String>,
    action: Option<String>,
}

struct Client { name: String, redirect_uris: Vec<String> }
async fn client(s: &AppState, id: &str) -> Result<Option<Client>, ApiError> {
    let r: Option<(String, Vec<String>)> = sqlx::query_as("SELECT client_name, redirect_uris FROM drivelens.oauth_clients WHERE client_id = $1")
        .bind(id).fetch_optional(&s.db).await?;
    Ok(r.map(|(name, redirect_uris)| Client { name, redirect_uris }))
}

/// Redirect back to the client with `params` (+ state, + iss per RFC 9207).
fn back(redirect: &str, params: &[(&str, &str)], state: Option<&str>, iss: &str) -> Response {
    let Ok(mut u) = Url::parse(redirect) else { return page_error(Lang::En, "invalid redirect_uri") };
    {
        let mut q = u.query_pairs_mut();
        for (k, v) in params { q.append_pair(k, v); }
        if let Some(st) = state { q.append_pair("state", st); }
        q.append_pair("iss", iss);
    }
    (StatusCode::FOUND, [(header::LOCATION, u.to_string()), (header::CACHE_CONTROL, "no-store".to_string())]).into_response()
}

/// Validates the request. `Err` = show an error page (unknown client / redirect URI: never redirect there) or
/// redirect with an OAuth error.
async fn check_request(s: &AppState, h: &HeaderMap, p: &AuthorizeParams, lang: Lang) -> Result<Result<(Client, String), Response>, ApiError> {
    let Some(cid) = p.client_id.as_deref() else { return Ok(Err(page_error(lang, "client_id is missing"))) };
    let Some(c) = client(s, cid).await? else { return Ok(Err(page_error(lang, "unknown client_id; remove the connector and add it again"))) };
    let Some(redirect) = p.redirect_uri.clone().or_else(|| (c.redirect_uris.len() == 1).then(|| c.redirect_uris[0].clone())) else {
        return Ok(Err(page_error(lang, "redirect_uri is missing")));
    };
    if !redirect_matches(&c.redirect_uris, &redirect) { return Ok(Err(page_error(lang, "redirect_uri is not registered for this client"))); }
    let iss = public_base(h);
    let err = |e: &str, d: &str| back(&redirect, &[("error", e), ("error_description", d)], p.state.as_deref(), &iss);
    if p.response_type.as_deref() != Some("code") { return Ok(Err(err("unsupported_response_type", "response_type must be code"))); }
    let ch = p.code_challenge.as_deref().unwrap_or("");
    if ch.len() < 43 || ch.len() > 128 || p.code_challenge_method.as_deref() != Some("S256") {
        return Ok(Err(err("invalid_request", "PKCE with code_challenge_method S256 is required")));
    }
    if !resource_ok(h, p.resource.as_deref()) { return Ok(Err(err("invalid_target", "unknown resource"))); }
    Ok(Ok((c, redirect)))
}

/// GET /oauth/authorize — the consent page with the pairing-code field.
pub async fn authorize_page(State(s): State<AppState>, headers: HeaderMap, Query(p): Query<AuthorizeParams>) -> Result<Response, ApiError> {
    let lang = Lang::from(&headers);
    if !tables_ok(&s).await { return Ok(page_error(lang, SETUP)); }
    Ok(match check_request(&s, &headers, &p, lang).await? {
        Err(r) => r,
        Ok((c, redirect)) => page(lang, &c.name, &redirect, &p, None),
    })
}

/// POST /oauth/authorize — redeem the read-only pairing code, then redirect with an authorization code.
pub async fn authorize_submit(State(s): State<AppState>, ci: Option<Extension<ConnectInfo<SocketAddr>>>, headers: HeaderMap,
                              Form(p): Form<AuthorizeParams>) -> Result<Response, ApiError> {
    let lang = Lang::from(&headers);
    if !tables_ok(&s).await { return Ok(page_error(lang, SETUP)); }
    let (c, redirect) = match check_request(&s, &headers, &p, lang).await? { Err(r) => return Ok(r), Ok(x) => x };
    let iss = public_base(&headers);
    if p.action.as_deref() == Some("deny") {
        return Ok(back(&redirect, &[("error", "access_denied"), ("error_description", "the owner cancelled")], p.state.as_deref(), &iss));
    }
    let a = &s.auth;
    let now = std::time::Instant::now();
    let key = key_of(client_ip(&headers, ci.map(|Extension(c)| c.0.ip()), trust_proxy_headers()));
    if a.pair_blocked(&key, now) {
        a.delay(1000).await;
        return Ok(page(lang, &c.name, &redirect, &p, Some(lang.t(T::RateLimited))));
    }
    let Some(code) = p.code.as_deref().and_then(crate::auth::normalize_code) else {
        a.pair_failed(key, now); a.delay(300).await;
        return Ok(page(lang, &c.name, &redirect, &p, Some(lang.t(T::BadCode))));
    };
    let hash = sha256(&code);
    // a full-access code is not used up here: it is still good for adding a normal device
    let scope: Option<String> = sqlx::query_scalar("SELECT scope FROM drivelens.pairing_codes WHERE code_hash = $1 AND expires_at > now()")
        .bind(&hash[..]).fetch_optional(&s.db).await?;
    if scope.as_deref() == Some("full") { return Ok(page(lang, &c.name, &redirect, &p, Some(lang.t(T::FullCode)))); }
    let ttl: Option<Option<i32>> = sqlx::query_scalar(
        "DELETE FROM drivelens.pairing_codes WHERE code_hash = $1 AND expires_at > now() AND scope = 'read' RETURNING device_ttl_days")
        .bind(&hash[..]).fetch_optional(&s.db).await?;
    let Some(ttl) = ttl else {
        a.pair_failed(key, now); a.delay(300).await;
        return Ok(page(lang, &c.name, &redirect, &p, Some(lang.t(T::BadCode))));
    };
    let auth_code = random_token("", 32);
    sqlx::query("DELETE FROM drivelens.oauth_codes WHERE expires_at <= now()").execute(&s.db).await?;
    sqlx::query("INSERT INTO drivelens.oauth_codes (code_hash, client_id, redirect_uri, code_challenge, device_ttl_days, expires_at)
                 VALUES ($1, $2, $3, $4, $5, now() + make_interval(secs => $6))")
        .bind(&sha256(&auth_code)[..]).bind(p.client_id.as_deref().unwrap_or_default()).bind(&redirect)
        .bind(p.code_challenge.as_deref().unwrap_or_default()).bind(ttl).bind(CODE_TTL_SECS as f64).execute(&s.db).await?;
    tracing::info!("MCP OAuth: pairing code redeemed for {}", c.name);
    Ok(back(&redirect, &[("code", &auth_code)], p.state.as_deref(), &iss))
}

// ---------------- token endpoint ----------------
#[derive(Deserialize)]
pub struct TokenForm {
    grant_type: Option<String>,
    code: Option<String>,
    redirect_uri: Option<String>,
    client_id: Option<String>,
    code_verifier: Option<String>,
    refresh_token: Option<String>,
    resource: Option<String>,
}

/// Issues an access + refresh token pair for the device (refresh never outlives the device).
async fn issue(s: &AppState, device_id: i64, client_id: &str) -> Result<Response, ApiError> {
    let (access, refresh) = (random_token(ACCESS_PREFIX, 32), random_token(REFRESH_PREFIX, 32));
    let mut tx = s.db.begin().await?;
    sqlx::query("DELETE FROM drivelens.oauth_tokens WHERE expires_at <= now()").execute(&mut *tx).await?;
    sqlx::query("INSERT INTO drivelens.oauth_tokens (token_hash, kind, device_id, client_id, expires_at)
                 VALUES ($1, 'access', $2, $3, now() + make_interval(secs => $4))")
        .bind(&sha256(&access)[..]).bind(device_id).bind(client_id).bind(ACCESS_TTL_SECS as f64).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO drivelens.oauth_tokens (token_hash, kind, device_id, client_id, expires_at)
                 SELECT $1, 'refresh', d.id, $3, LEAST(now() + make_interval(days => $4), COALESCE(d.expires_at, 'infinity'))
                 FROM drivelens.devices d WHERE d.id = $2")
        .bind(&sha256(&refresh)[..]).bind(device_id).bind(client_id).bind(REFRESH_TTL_DAYS).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(json_no_store(StatusCode::OK, serde_json::json!({
        "access_token": access, "token_type": "Bearer", "expires_in": ACCESS_TTL_SECS, "refresh_token": refresh, "scope": "read",
    })))
}

/// POST /oauth/token (application/x-www-form-urlencoded): authorization_code (PKCE) and refresh_token (rotating).
pub async fn token(State(s): State<AppState>, headers: HeaderMap, Form(f): Form<TokenForm>) -> Result<Response, ApiError> {
    if !tables_ok(&s).await { return Ok(unavailable()); }
    let grant = |d: &str| oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", d);
    if !resource_ok(&headers, f.resource.as_deref()) { return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_target", "unknown resource")); }
    let Some(client_id) = f.client_id.as_deref().filter(|c| !c.is_empty()) else {
        return Ok(oauth_error(StatusCode::UNAUTHORIZED, "invalid_client", "client_id is required"));
    };
    let Some(c) = client(&s, client_id).await? else { return Ok(oauth_error(StatusCode::UNAUTHORIZED, "invalid_client", "unknown client")) };
    match f.grant_type.as_deref() {
        Some("authorization_code") => {
            let (Some(code), Some(verifier)) = (f.code.as_deref(), f.code_verifier.as_deref()) else {
                return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "code and code_verifier are required"));
            };
            // single use: deleted whatever happens next
            let row: Option<(String, String, String, Option<i32>)> = sqlx::query_as(
                "DELETE FROM drivelens.oauth_codes WHERE code_hash = $1 AND expires_at > now()
                 RETURNING client_id, redirect_uri, code_challenge, device_ttl_days")
                .bind(&sha256(code)[..]).fetch_optional(&s.db).await?;
            let Some((cid, redirect, challenge, ttl)) = row else { return Ok(grant("the authorization code is wrong, used or expired")) };
            if cid != client_id { return Ok(grant("the authorization code belongs to another client")); }
            if f.redirect_uri.as_deref().is_some_and(|r| r != redirect) { return Ok(grant("redirect_uri does not match")); }
            if !pkce_ok(verifier, &challenge) { return Ok(grant("PKCE verification failed")); }
            let Some(device) = crate::auth::create_granted_device(&s, &device_name(&c.name), crate::auth::user_agent_of(&headers), ttl).await? else {
                return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", "at most 50 devices; revoke one in DriveLens Settings › Devices"));
            };
            tracing::info!("MCP OAuth: device {device} created for {}", c.name);
            issue(&s, device, client_id).await
        }
        Some("refresh_token") => {
            let Some(rt) = f.refresh_token.as_deref() else { return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "refresh_token is required")) };
            let row: Option<(i64, String)> = sqlx::query_as(
                "DELETE FROM drivelens.oauth_tokens WHERE token_hash = $1 AND kind = 'refresh' AND expires_at > now() RETURNING device_id, client_id")
                .bind(&sha256(rt)[..]).fetch_optional(&s.db).await?;
            let Some((device, cid)) = row else { return Ok(grant("the refresh token is wrong, used, expired or its device was revoked")) };
            if cid != client_id { return Ok(grant("the refresh token belongs to another client")); }
            if s.auth.mcp_device_by_id(device, None).is_none() { return Ok(grant("the device was revoked or expired")); }
            issue(&s, device, client_id).await
        }
        _ => Ok(oauth_error(StatusCode::BAD_REQUEST, "unsupported_grant_type", "use authorization_code or refresh_token")),
    }
}

#[derive(Deserialize)]
pub struct RevokeForm { token: Option<String> }
/// POST /oauth/revoke (RFC 7009): deletes that token; always 200. (The device stays; revoke it in Settings › Devices.)
pub async fn revoke(State(s): State<AppState>, Form(f): Form<RevokeForm>) -> Result<Response, ApiError> {
    if !tables_ok(&s).await { return Ok(unavailable()); }
    if let Some(t) = f.token.as_deref() {
        sqlx::query("DELETE FROM drivelens.oauth_tokens WHERE token_hash = $1").bind(&sha256(t)[..]).execute(&s.db).await?;
    }
    Ok(StatusCode::OK.into_response())
}

/// The device behind a live `dlm_` access token. `Ok(None)` = unknown or expired; `Err` = tables unusable.
pub async fn access_device(s: &AppState, token: &str) -> Result<Option<i64>, ()> {
    if !tables_ok(s).await { return Err(()); }
    sqlx::query_scalar::<_, i64>("SELECT device_id FROM drivelens.oauth_tokens WHERE token_hash = $1 AND kind = 'access' AND expires_at > now()")
        .bind(&sha256(token)[..]).fetch_optional(&s.db).await.map_err(|_| ())
}

// ---------------- the HTML page (en / zh / ja by Accept-Language) ----------------
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Lang { En, Zh, Ja }
#[derive(Clone, Copy)]
enum T { Title, Intro, Data, Return, Loopback, Code, CodeHint, Device, Connect, Cancel, BadCode, FullCode, RateLimited, Error }
impl Lang {
    pub fn from(h: &HeaderMap) -> Lang {
        let al = h.get(header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
        for part in al.split(',') {
            let tag = part.split(';').next().unwrap_or("").trim();
            if tag.starts_with("zh") { return Lang::Zh; }
            if tag.starts_with("ja") { return Lang::Ja; }
            if tag.starts_with("en") { return Lang::En; }
        }
        Lang::En
    }
    fn t(self, k: T) -> &'static str {
        use T::*;
        match (self, k) {
            (Lang::En, Title) => "Connect {client} to DriveLens",
            (Lang::Zh, Title) => "将 {client} 连接到 DriveLens",
            (Lang::Ja, Title) => "{client} を DriveLens に接続",
            (Lang::En, Intro) => "{client} asks for read-only access to your DriveLens data. It cannot change anything.",
            (Lang::Zh, Intro) => "{client} 请求以只读方式访问你的 DriveLens 数据，无法修改任何内容。",
            (Lang::Ja, Intro) => "{client} が DriveLens のデータへの読み取り専用アクセスを求めています。変更はできません。",
            (Lang::En, Data) => "Drives, charging, battery health, reports and place names are sent to that AI service when you ask about them. GPS tracks and coordinates are never shared.",
            (Lang::Zh, Data) => "当你提问时，行程、充电、电池健康、报告和地点名称会发送给该 AI 服务。GPS 轨迹和坐标不会提供。",
            (Lang::Ja, Data) => "質問すると、走行・充電・バッテリー状態・レポート・場所の名前がその AI サービスに送られます。GPS の軌跡や座標は送られません。",
            (Lang::En, Return) => "After connecting you return to {host}.",
            (Lang::Zh, Return) => "连接后将返回 {host}。",
            (Lang::Ja, Return) => "接続後、{host} に戻ります。",
            (Lang::En, Loopback) => "This app runs on a computer (localhost). Continue only if you started this connection yourself.",
            (Lang::Zh, Loopback) => "该应用运行在电脑上（localhost）。仅当这次连接是你自己发起的才继续。",
            (Lang::Ja, Loopback) => "このアプリはコンピューター上（localhost）で動いています。ご自身で始めた接続の場合のみ続けてください。",
            (Lang::En, Code) => "Connection code",
            (Lang::Zh, Code) => "连接码",
            (Lang::Ja, Code) => "接続コード",
            (Lang::En, CodeHint) => "In the DriveLens web app, open Settings › Connect AI assistant and create a code.",
            (Lang::Zh, CodeHint) => "在 DriveLens Web 应用中打开「设置 › 连接 AI 助手」生成连接码。",
            (Lang::Ja, CodeHint) => "DriveLens Web アプリの「設定 › AI アシスタントと接続」でコードを作成してください。",
            (Lang::En, Device) => "It appears as “{name}” in Settings › Devices, where you can disconnect it at any time.",
            (Lang::Zh, Device) => "它会以「{name}」显示在「设置 › 设备」中，可随时断开。",
            (Lang::Ja, Device) => "「設定 › 端末」に「{name}」として表示され、いつでも接続を解除できます。",
            (Lang::En, Connect) => "Connect",
            (Lang::Zh, Connect) => "连接",
            (Lang::Ja, Connect) => "接続",
            (Lang::En, Cancel) => "Cancel",
            (Lang::Zh, Cancel) => "取消",
            (Lang::Ja, Cancel) => "キャンセル",
            (Lang::En, BadCode) => "The code is wrong, used or expired. Create a new one in the web app.",
            (Lang::Zh, BadCode) => "连接码错误、已使用或已过期。请在 Web 应用中重新生成。",
            (Lang::Ja, BadCode) => "コードが正しくないか、使用済みか期限切れです。Web アプリで新しく作成してください。",
            (Lang::En, FullCode) => "This is a full-access code. Use a code from Settings › Connect AI assistant (read-only).",
            (Lang::Zh, FullCode) => "这是完全访问的配对码。请使用「设置 › 连接 AI 助手」生成的只读连接码。",
            (Lang::Ja, FullCode) => "これはフルアクセスのコードです。「設定 › AI アシスタントと接続」の読み取り専用コードを使ってください。",
            (Lang::En, RateLimited) => "Too many wrong codes. Try again in 10 minutes.",
            (Lang::Zh, RateLimited) => "错误次数过多，请 10 分钟后再试。",
            (Lang::Ja, RateLimited) => "誤りが多すぎます。10 分後にもう一度お試しください。",
            (Lang::En, Error) => "Cannot connect",
            (Lang::Zh, Error) => "无法连接",
            (Lang::Ja, Error) => "接続できません",
        }
    }
    fn code(self) -> &'static str { match self { Lang::En => "en", Lang::Zh => "zh", Lang::Ja => "ja" } }
}

fn esc(s: &str) -> String {
    s.chars().map(|c| match c { '&' => "&amp;".into(), '<' => "&lt;".into(), '>' => "&gt;".into(), '"' => "&quot;".into(), '\'' => "&#39;".into(), c => c.to_string() }).collect()
}

const CSS: &str = ":root{--bg:#f3f4f7;--card:#fff;--line:rgba(15,20,30,.16);--text:#0b0e14;--muted:#5a6272;--accent:#006a9e;--ink:#fff;--red:#c0392b;color-scheme:light dark}
@media (prefers-color-scheme:dark){:root{--bg:#07080a;--card:#0f1116;--line:rgba(255,255,255,.15);--text:#eef0f4;--muted:#8a92a2;--accent:#00e5ff;--ink:#00131a;--red:#ff6b5e}}
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--text);font:15px/1.45 system-ui,-apple-system,'Segoe UI',sans-serif}
main{max-width:420px;margin:0 auto;padding:32px 16px}h1{font-size:19px;margin:0 0 12px}.card{background:var(--card);border:1px solid var(--line);border-radius:12px;padding:16px}
p{margin:0 0 10px}.muted{color:var(--muted);font-size:13px}.warn{border-left:3px solid var(--red);padding-left:8px}.err{color:var(--red);font-weight:600}
label{display:block;font-weight:600;margin:14px 0 6px}input{width:100%;font:600 22px ui-monospace,SFMono-Regular,Menlo,monospace;letter-spacing:.12em;text-align:center;text-transform:uppercase;padding:10px;border:1px solid var(--line);border-radius:8px;background:var(--bg);color:var(--text)}
.btns{display:flex;gap:8px;margin-top:16px}button{flex:1;font:600 15px system-ui,sans-serif;padding:11px;border-radius:8px;border:1px solid var(--line);background:transparent;color:var(--text);cursor:pointer}
button.primary{background:var(--accent);border-color:var(--accent);color:var(--ink)}.brand{font:700 13px ui-monospace,monospace;letter-spacing:.08em;color:var(--accent);margin-bottom:14px}code{font-family:ui-monospace,monospace}";

/// `form_targets`: extra `form-action` sources for the redirect back to the client. Browsers apply `form-action` to
/// the redirect after the form post and to every redirect that follows it, so a client whose callback redirects
/// again (Meta's Muse: agent.meta.ai → muse.ai) needs more than its registered origin; see `form_targets`.
fn html(lang: Lang, title: &str, body: &str, form_targets: Option<&str>) -> Response {
    let doc = format!("<!doctype html><html lang=\"{}\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
        <meta name=\"robots\" content=\"noindex\"><title>{}</title><style>{CSS}</style></head><body><main><div class=\"brand\">DRIVELENS</div>{body}</main></body></html>",
        lang.code(), esc(title));
    let csp = format!("default-src 'none'; style-src 'unsafe-inline'; form-action 'self'{}; frame-ancestors 'none'; base-uri 'none'",
        form_targets.map(|o| format!(" {o}")).unwrap_or_default());
    (StatusCode::OK, [(header::CONTENT_TYPE, "text/html; charset=utf-8".to_string()), (header::CACHE_CONTROL, "no-store".into()),
        (header::X_FRAME_OPTIONS, "DENY".into()), (header::REFERRER_POLICY, "no-referrer".into()), (header::CONTENT_SECURITY_POLICY, csp)],
        doc).into_response()
}

fn page_error(lang: Lang, msg: &str) -> Response {
    let mut r = html(lang, lang.t(T::Error), &format!("<h1>{}</h1><div class=\"card\"><p class=\"err\">{}</p></div>", esc(lang.t(T::Error)), esc(msg)), None);
    *r.status_mut() = StatusCode::BAD_REQUEST;
    r
}

fn page(lang: Lang, client: &str, redirect: &str, p: &AuthorizeParams, error: Option<&str>) -> Response {
    let host = Url::parse(redirect).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_default();
    let is_loop = Url::parse(redirect).is_ok_and(|u| loopback(&u));
    let title = lang.t(T::Title).replace("{client}", client);
    let hidden: String = [("response_type", &p.response_type), ("client_id", &p.client_id), ("redirect_uri", &Some(redirect.to_string())),
        ("code_challenge", &p.code_challenge), ("code_challenge_method", &p.code_challenge_method), ("state", &p.state),
        ("scope", &p.scope), ("resource", &p.resource)].iter()
        .filter_map(|(k, v)| v.as_ref().map(|v| format!("<input type=\"hidden\" name=\"{k}\" value=\"{}\">", esc(v)))).collect();
    let body = format!(
        "<h1>{title}</h1><div class=\"card\"><p>{intro}</p><p class=\"muted\">{data}</p><p class=\"muted\">{ret}</p>{lp}\
         <form method=\"post\" action=\"/oauth/authorize\">{hidden}<label for=\"code\">{code}</label>\
         <input id=\"code\" name=\"code\" autocomplete=\"one-time-code\" autocapitalize=\"characters\" spellcheck=\"false\" maxlength=\"12\" placeholder=\"XXXX-XXXX\" required autofocus>\
         <p class=\"muted\" style=\"margin-top:6px\">{hint}</p>{err}<p class=\"muted\">{device}</p>\
         <div class=\"btns\"><button type=\"submit\" name=\"action\" value=\"deny\" formnovalidate>{cancel}</button>\
         <button type=\"submit\" name=\"action\" value=\"allow\" class=\"primary\">{connect}</button></div></form></div>",
        title = esc(&title), intro = esc(&lang.t(T::Intro).replace("{client}", client)), data = esc(lang.t(T::Data)),
        ret = lang.t(T::Return).replace("{host}", &format!("<b>{}</b>", esc(&host))),
        lp = if is_loop { format!("<p class=\"muted warn\">{}</p>", esc(lang.t(T::Loopback))) } else { String::new() },
        code = esc(lang.t(T::Code)), hint = esc(lang.t(T::CodeHint)),
        err = error.map(|e| format!("<p class=\"err\" role=\"alert\">{}</p>", esc(e))).unwrap_or_default(),
        device = esc(&lang.t(T::Device).replace("{name}", &device_name(client))),
        cancel = esc(lang.t(T::Cancel)), connect = esc(lang.t(T::Connect)));
    html(lang, &title, &body, form_targets(redirect).as_deref())
}

/// `form-action` sources for the redirect after the form post: any https URL for an https redirect URI (its callback
/// may redirect on to another host), only the exact origin for a loopback redirect URI.
fn form_targets(redirect: &str) -> Option<String> {
    let u = Url::parse(redirect).ok()?;
    if u.scheme() == "https" { return Some("https:".into()); }
    Some(u.origin().ascii_serialization()).filter(|o| o != "null")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_action_follows_redirect_chain() {
        assert_eq!(form_targets("https://agent.meta.ai/api/hatch/oauth/callback").as_deref(), Some("https:"), "callback may redirect to another https host");
        assert_eq!(form_targets("http://localhost:3118/callback").as_deref(), Some("http://localhost:3118"));
        assert_eq!(form_targets("not a url"), None);
    }

    #[test]
    fn redirects() {
        assert!(valid_redirect("https://claude.ai/api/mcp/auth_callback"));
        assert!(valid_redirect("http://localhost:3118/callback"));
        assert!(valid_redirect("http://127.0.0.1/callback"));
        assert!(!valid_redirect("http://example.com/callback"), "plain http only on loopback");
        assert!(!valid_redirect("https://claude.ai/cb#frag"));
        assert!(!valid_redirect("javascript:alert(1)"));
        assert!(!valid_redirect("https://user:pw@example.com/cb"));
        let reg = vec!["https://claude.ai/api/mcp/auth_callback".to_string(), "http://localhost/callback".to_string()];
        assert!(redirect_matches(&reg, "https://claude.ai/api/mcp/auth_callback"));
        assert!(!redirect_matches(&reg, "https://claude.ai/api/mcp/auth_callback2"));
        assert!(redirect_matches(&reg, "http://localhost:51234/callback"), "loopback: any port");
        assert!(!redirect_matches(&reg, "http://localhost:51234/other"));
        assert!(!redirect_matches(&reg, "http://127.0.0.1:51234/callback"), "host must match");
    }

    #[test]
    fn pkce() {
        // RFC 7636 appendix B
        assert!(pkce_ok("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
        assert!(!pkce_ok("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXX", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
        assert!(!pkce_ok("short", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
    }

    #[test]
    fn names_and_base() {
        assert_eq!(device_name("Claude"), "Claude (MCP)");
        assert_eq!(clean_client_name(Some("  ")), "AI assistant");
        assert!(device_name(&clean_client_name(Some(&"x".repeat(200)))).chars().count() <= 60);
        let mut h = HeaderMap::new();
        h.insert(header::HOST, "drivelens.example.com".parse().unwrap());
        assert_eq!(public_base(&h), "https://drivelens.example.com");
        h.insert(header::HOST, "localhost:8080".parse().unwrap());
        assert_eq!(public_base(&h), "http://localhost:8080");
        h.insert("x-forwarded-proto", "https".parse().unwrap());
        assert_eq!(public_base(&h), "https://localhost:8080");
    }

    #[test]
    fn languages() {
        let mut h = HeaderMap::new();
        h.insert(header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9,en;q=0.8".parse().unwrap());
        assert_eq!(Lang::from(&h), Lang::Zh);
        h.insert(header::ACCEPT_LANGUAGE, "ja-JP".parse().unwrap());
        assert_eq!(Lang::from(&h), Lang::Ja);
        h.insert(header::ACCEPT_LANGUAGE, "de-DE,en;q=0.5".parse().unwrap());
        assert_eq!(Lang::from(&h), Lang::En);
    }
}
