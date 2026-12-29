//! Browser authorization-code flow for the Mailer cookie application.
//!
//! Unlike the legacy WebApp flow, this validates the ID-token signature and
//! issuer/audience/lifetime/nonce before creating a local Mailer session.
use axum::{
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use p256::ecdsa::{
    Signature as P256Signature, VerifyingKey as P256VerifyingKey, signature::Verifier as _,
};
use p384::ecdsa::{Signature as P384Signature, VerifyingKey as P384VerifyingKey};
use p521::ecdsa::{Signature as P521Signature, VerifyingKey as P521VerifyingKey};
use rsa::{
    BigUint, RsaPublicKey,
    pkcs1v15::Pkcs1v15Sign,
    pss::Pss,
    rand_core::RngCore,
    sha2::{Digest as RsaDigest, Sha256 as RsaSha256, Sha384 as RsaSha384, Sha512 as RsaSha512},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;
use url::Url;

const PENDING_TTL_SECONDS: i64 = 600;
const MAX_DOCUMENT: usize = 65_536;
const MAX_STATE_COOKIE: usize = 16_384;
const STATE_PURPOSES: [&str; 4] = ["Mailler.Api", "OpenIdConnect", "AuthorizationState", "v1"];

#[derive(Clone)]
struct Metadata {
    authorization_endpoint: Url,
    token_endpoint: Url,
    userinfo_endpoint: Url,
    jwks_uri: Url,
    id_token_signing_alg_values_supported: Vec<String>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Pending {
    state: String,
    nonce: String,
    verifier: String,
    callback_uri: String,
    remember: bool,
    #[serde(default)]
    silent: bool,
    return_url: String,
    secure: bool,
    expires_at: i64,
}

pub(crate) enum OidcFinishResult {
    Ok(AuthenticatedIdentity),
    SilentFailed { state: String, reason: &'static str },
    Failed { state: Option<String> },
}

pub(crate) struct AuthenticatedIdentity {
    pub(crate) claims: Vec<(String, String)>,
    pub(crate) access_token: String,
    pub(crate) id_token: String,
    pub(crate) refresh_token: Option<String>,
    pub(crate) token_type: String,
    pub(crate) saved_expires_at: Option<String>,
    pub(crate) expires_at: DateTime<Utc>,
    pub(crate) remember: bool,
    pub(crate) return_url: String,
    pub(crate) secure: bool,
    pub(crate) state: String,
}

pub(crate) struct MailerOidc {
    issuer: Url,
    issuer_identifier: String,
    public_issuer: Option<String>,
    client_id: String,
    client_secret: String,
    callback_path: String,
    frontend_url: Url,
    app_base_path: String,
    scopes: Vec<String>,
    resource: Option<String>,
    trust_proxy: bool,
    production: bool,
    allow_loopback_http: bool,
    client: reqwest::Client,
}

impl MailerOidc {
    pub(crate) fn from_environment() -> Result<Option<Self>, &'static str> {
        let issuer = std::env::var("OIDC_ISSUER").ok();
        let client_id = std::env::var("OIDC_CLIENT_ID").ok();
        let client_secret = std::env::var("OIDC_CLIENT_SECRET").ok();
        if issuer.is_none() && client_id.is_none() && client_secret.is_none() {
            return Ok(None);
        }
        let (Some(issuer), Some(client_id), Some(client_secret)) =
            (issuer, client_id, client_secret)
        else {
            return Err("Mailer OIDC requires issuer, client id, and client secret");
        };
        let issuer_identifier = issuer.trim().to_owned();
        let issuer = Url::parse(&issuer_identifier).map_err(|_| "Invalid Mailer OIDC issuer")?;
        let production = std::env::var("NODE_ENV")
            .is_ok_and(|value| value.eq_ignore_ascii_case("production"))
            || std::env::var("PASSI_PRODUCTION").is_ok_and(|value| {
                value.eq_ignore_ascii_case("1") || value.eq_ignore_ascii_case("true")
            });
        let allow_loopback_http = contract_loopback_http_issuer(
            &issuer,
            production,
            std::env::var("PASSI_CONTRACT_MAILLER_OIDC_HTTP").as_deref() == Ok("true"),
            std::env::var("PASSI_CONTRACT_MAILLER_OIDC_PORT")
                .ok()
                .and_then(|value| value.parse::<u16>().ok()),
            std::env::var("PASSI_CONTRACT_MAILLER_RUN_ID")
                .ok()
                .as_deref(),
        );
        if !valid_origin(&issuer) || (issuer.scheme() != "https" && !allow_loopback_http) {
            return Err("Mailer OIDC issuer must be an HTTPS origin or issuer URL");
        }
        if client_id.trim().is_empty()
            || client_id.len() > 200
            || client_id.chars().any(char::is_control)
            || client_secret.is_empty()
            || client_secret.len() > 4096
        {
            return Err("Invalid Mailer OIDC client credentials");
        }
        let mut callback_path = std::env::var("OIDC_CALLBACK_URL")
            .ok()
            .map(|value| {
                Url::parse(&value)
                    .map(|url| url.path().to_owned())
                    .unwrap_or(value)
            })
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "/auth/callback".into());
        if callback_path.starts_with("//")
            || callback_path.contains(['?', '#', '\\'])
            || callback_path.chars().any(char::is_control)
        {
            return Err("Invalid Mailer OIDC callback path");
        }
        let frontend_url = Url::parse(
            std::env::var("FRONTEND_URL")
                .unwrap_or_else(|_| "https://localhost".into())
                .trim_end_matches('/'),
        )
        .map_err(|_| "Invalid Mailer frontend URL")?;
        if !valid_origin(&frontend_url) || !matches!(frontend_url.scheme(), "https" | "http") {
            return Err("Mailer frontend URL must be an HTTP(S) origin");
        }
        let app_base_path = std::env::var("APP_BASE_PATH").unwrap_or_default();
        if !app_base_path.is_empty()
            && (app_base_path.starts_with("//")
                || app_base_path.contains(['?', '#', '\\'])
                || app_base_path.chars().any(char::is_control))
        {
            return Err("Invalid Mailer app base path");
        }
        let app_base_path = normalize_base_path(&app_base_path);
        callback_path = resolve_callback_path(&callback_path, &app_base_path);
        if matches!(
            callback_path.to_ascii_lowercase().as_str(),
            "/auth/login" | "/auth/logout" | "/auth/me" | "/health"
        ) || callback_path.to_ascii_lowercase().starts_with("/api/")
        {
            return Err("Mailer OIDC callback path conflicts with a reserved route");
        }
        let scopes = std::env::var("OIDC_SCOPE")
            .unwrap_or_else(|_| "openid profile email".into())
            .split_ascii_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if scopes.is_empty() || scopes.len() > 32 || !scopes.iter().any(|scope| scope == "openid") {
            return Err("Mailer OIDC scopes must include openid");
        }
        let public_issuer = std::env::var("OIDC_PUBLIC_ISSUER")
            .ok()
            .filter(|value| !value.trim().is_empty());
        if let Some(value) = public_issuer.as_deref() {
            let public = Url::parse(value).map_err(|_| "Invalid public OIDC issuer")?;
            if !valid_origin(&public) || public.scheme() != "https" {
                return Err("Public OIDC issuer must be HTTPS");
            }
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .https_only(!allow_loopback_http)
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| "Cannot create Mailer OIDC transport")?;
        let resource = match std::env::var("OIDC_RESOURCE")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
        {
            Some(value) => {
                let parsed = Url::parse(&value).map_err(|_| "Invalid Mailer OIDC resource")?;
                if !valid_origin(&parsed)
                    || (parsed.scheme() != "https" && !allow_loopback_http)
                    || value.len() > 256
                    || value.chars().any(char::is_control)
                {
                    return Err("Invalid Mailer OIDC resource");
                }
                Some(value)
            }
            None => None,
        };
        Ok(Some(Self {
            issuer,
            issuer_identifier,
            public_issuer,
            client_id: client_id.trim().to_owned(),
            client_secret,
            callback_path,
            frontend_url,
            app_base_path,
            scopes,
            resource,
            trust_proxy: std::env::var("TRUST_PROXY")
                .is_ok_and(|value| value.eq_ignore_ascii_case("true")),
            production,
            allow_loopback_http,
            client,
        }))
    }

    pub(crate) fn matches_callback_path(&self, path: &str) -> bool {
        path.eq_ignore_ascii_case(&self.callback_path)
            || (!self.app_base_path.is_empty()
                && path
                    .eq_ignore_ascii_case(&format!("{}{}", self.app_base_path, self.callback_path)))
    }

    pub(crate) fn route_path<'a>(&self, path: &'a str) -> &'a str {
        if self.app_base_path.is_empty()
            || !path
                .get(..self.app_base_path.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(&self.app_base_path))
            || path
                .as_bytes()
                .get(self.app_base_path.len())
                .is_some_and(|next| *next != b'/')
        {
            return path;
        }
        let stripped = &path[self.app_base_path.len()..];
        if stripped.is_empty() { "/" } else { stripped }
    }

    pub(crate) fn cookie_path(&self) -> &str {
        if self.app_base_path.is_empty() {
            "/"
        } else {
            &self.app_base_path
        }
    }

    pub(crate) fn correlation_cookie_path(&self) -> String {
        format!("{}{}", self.app_base_path, self.callback_path)
    }

    pub(crate) fn callback_uri_for_cookie(
        &self,
        headers: &HeaderMap,
        request_scheme: Option<&str>,
    ) -> bool {
        self.production
            || (self.trust_proxy
                && headers
                    .get("x-forwarded-proto")
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|value| value.eq_ignore_ascii_case("https")))
            || request_scheme.is_some_and(|value| value.eq_ignore_ascii_case("https"))
    }

    fn callback_uri(
        &self,
        headers: &HeaderMap,
        request_scheme: Option<&str>,
    ) -> Option<(String, bool)> {
        let host = headers.get(header::HOST)?.to_str().ok()?;
        if host.is_empty()
            || host
                .bytes()
                .any(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'\\' | b'@' | b'?' | b'#'))
        {
            return None;
        }
        let forwarded = self
            .trust_proxy
            .then(|| {
                headers
                    .get("x-forwarded-proto")
                    .and_then(|v| v.to_str().ok())
            })
            .flatten();
        let scheme = match forwarded {
            Some(value) if value.eq_ignore_ascii_case("https") => "https",
            Some(value) if value.eq_ignore_ascii_case("http") && !self.production => "http",
            Some(_) => return None,
            None => request_scheme
                .filter(|s| matches!(*s, "http" | "https"))
                .unwrap_or("http"),
        };
        let secure = scheme == "https";
        if self.production && !secure {
            return None;
        }
        let origin = Url::parse(&format!("{scheme}://{host}/")).ok()?;
        if origin.host().is_none() || origin.username() != "" || origin.password().is_some() {
            return None;
        }
        Some((
            format!(
                "{}{}{}",
                origin.as_str().trim_end_matches('/'),
                self.app_base_path,
                self.callback_path
            ),
            secure,
        ))
    }

    async fn metadata(&self) -> Option<Metadata> {
        let mut issuer = self.issuer.clone();
        let path = issuer.path().trim_end_matches('/').to_owned();
        issuer.set_path(&format!("{path}/"));
        let document_url = issuer.join(".well-known/openid-configuration").ok()?;
        let document = self.document(document_url).await?;
        if document.get("issuer")?.as_str()? != self.issuer_identifier {
            return None;
        }
        let endpoint = |key: &str| -> Option<Url> {
            let url = Url::parse(document.get(key)?.as_str()?).ok()?;
            let secure_transport = url.scheme() == "https"
                || (self.allow_loopback_http
                    && url.scheme() == "http"
                    && url.host_str() == Some("127.0.0.1")
                    && url.port_or_known_default() == self.issuer.port_or_known_default());
            (secure_transport
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none())
            .then_some(url)
        };
        Some(Metadata {
            authorization_endpoint: endpoint("authorization_endpoint")?,
            token_endpoint: endpoint("token_endpoint")?,
            userinfo_endpoint: endpoint("userinfo_endpoint")?,
            jwks_uri: endpoint("jwks_uri")?,
            id_token_signing_alg_values_supported: document
                .get("id_token_signing_alg_values_supported")?
                .as_array()?
                .iter()
                .map(Value::as_str)
                .collect::<Option<Vec<_>>>()?
                .into_iter()
                .map(str::to_owned)
                .collect(),
        })
    }

    async fn document(&self, url: Url) -> Option<Value> {
        let mut response = self.client.get(url).send().await.ok()?;
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|len| len > MAX_DOCUMENT as u64)
        {
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len().saturating_add(chunk.len()) > MAX_DOCUMENT {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).ok()
    }

    pub(crate) async fn begin(
        &self,
        query: Option<&str>,
        headers: &HeaderMap,
        request_scheme: Option<&str>,
        keys: &crate::admin_cookie::AdminCookieKeys,
    ) -> Response {
        let remember = match query_value(query, "rememberFor30Days") {
            None => false,
            Some(value) if value.eq_ignore_ascii_case("true") => true,
            Some(value) if value.eq_ignore_ascii_case("false") => false,
            Some(_) => return (StatusCode::BAD_REQUEST, [(header::CONTENT_TYPE, "application/problem+json; charset=utf-8")], json!({"title":"One or more validation errors occurred.","status":400,"errors":{"rememberFor30Days":["The value is not valid."]}}).to_string()).into_response(),
        };
        let Some((callback_uri, secure)) = self.callback_uri(headers, request_scheme) else {
            return empty(StatusCode::BAD_REQUEST);
        };
        let Some(metadata) = self.metadata().await else {
            return empty(StatusCode::SERVICE_UNAVAILABLE);
        };
        let (Some(state), Some(nonce), Some(verifier)) = (random(32), random(32), random(32))
        else {
            return empty(StatusCode::INTERNAL_SERVER_ERROR);
        };
        let prompt = match query_value(query, "prompt").as_deref().map(str::trim) {
            Some("none") => Some("none"),
            Some("login") => Some("login"),
            _ => None,
        };
        let return_url = format!(
            "{}{}/inbox",
            self.frontend_url.as_str().trim_end_matches('/'),
            self.app_base_path
        );
        let pending = Pending {
            state: state.clone(),
            nonce: nonce.clone(),
            verifier: verifier.clone(),
            callback_uri: callback_uri.clone(),
            remember,
            silent: prompt == Some("none"),
            return_url,
            secure,
            expires_at: Utc::now().timestamp().saturating_add(PENDING_TTL_SECONDS),
        };
        let Ok(payload) = serde_json::to_vec(&pending) else {
            return empty(StatusCode::INTERNAL_SERVER_ERROR);
        };
        let Ok(state_cookie) = keys.protect_payload(&payload, &STATE_PURPOSES, Utc::now()) else {
            return empty(StatusCode::INTERNAL_SERVER_ERROR);
        };
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let scope = self.scopes.join(" ");
        let mut authorize = metadata.authorization_endpoint.clone();
        authorize.query_pairs_mut().extend_pairs([
            ("client_id", self.client_id.as_str()),
            ("redirect_uri", callback_uri.as_str()),
            ("response_type", "code"),
            ("scope", scope.as_str()),
            ("state", state.as_str()),
            ("nonce", nonce.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
        ]);
        if let Some(prompt) = prompt {
            authorize.query_pairs_mut().append_pair("prompt", prompt);
        }
        if let Some(resource) = self.resource.as_deref() {
            authorize
                .query_pairs_mut()
                .append_pair("resource", resource);
        }
        if let Some(public) = self.public_issuer.as_deref() {
            let url = authorize.as_str().replacen(
                self.issuer.as_str().trim_end_matches('/'),
                public.trim_end_matches('/'),
                1,
            );
            authorize = match Url::parse(&url) {
                Ok(value) if value.scheme() == "https" => value,
                _ => return empty(StatusCode::INTERNAL_SERVER_ERROR),
            };
        }
        let mut response = match header::HeaderValue::from_str(authorize.as_str()) {
            Ok(location) => {
                let mut r = StatusCode::FOUND.into_response();
                r.headers_mut().insert(header::LOCATION, location);
                r
            }
            Err(_) => return empty(StatusCode::INTERNAL_SERVER_ERROR),
        };
        let cookie_name = correlation_name(&state);
        let secure_attribute = if secure { "; Secure" } else { "" };
        let value = format!(
            "{cookie_name}={state_cookie}; Path={}; Max-Age={PENDING_TTL_SECONDS}; HttpOnly; SameSite=Lax{secure_attribute}",
            self.correlation_cookie_path()
        );
        if let Ok(value) = header::HeaderValue::from_str(&value) {
            response.headers_mut().append(header::SET_COOKIE, value);
        } else {
            return empty(StatusCode::INTERNAL_SERVER_ERROR);
        }
        response
    }

    pub(crate) async fn finish_result(
        &self,
        headers: &HeaderMap,
        query: Option<&str>,
        keys: &crate::admin_cookie::AdminCookieKeys,
    ) -> OidcFinishResult {
        let Some(state) = query_value(query, "state") else {
            return OidcFinishResult::Failed { state: None };
        };
        if let Some(err) = query_value(query, "error") {
            let silent = cookie_value(headers, &correlation_name(&state))
                .filter(|v| v.len() <= MAX_STATE_COOKIE)
                .and_then(|v| keys.unprotect_payload(&v, &STATE_PURPOSES))
                .and_then(|p| serde_json::from_slice::<Pending>(&p).ok())
                .is_some_and(|flow| flow.state == state && flow.silent);
            if silent {
                let reason = if err.eq_ignore_ascii_case("access_denied") {
                    "denied"
                } else {
                    "none"
                };
                return OidcFinishResult::SilentFailed { state, reason };
            }
            return OidcFinishResult::Failed { state: Some(state) };
        }
        match self.finish(headers, query, keys).await {
            Some(identity) => OidcFinishResult::Ok(identity),
            None => OidcFinishResult::Failed { state: Some(state) },
        }
    }

    pub(crate) fn sso_redirect_location(&self, reason: &str) -> String {
        format!(
            "{}{}/?sso={reason}",
            self.frontend_url.as_str().trim_end_matches('/'),
            self.app_base_path
        )
    }

    pub(crate) async fn finish(
        &self,
        headers: &HeaderMap,
        query: Option<&str>,
        keys: &crate::admin_cookie::AdminCookieKeys,
    ) -> Option<AuthenticatedIdentity> {
        let state = query_value(query, "state")?;
        let state_cookie = cookie_value(headers, &correlation_name(&state))?;
        if state_cookie.len() > MAX_STATE_COOKIE {
            return None;
        }
        let payload = keys.unprotect_payload(&state_cookie, &STATE_PURPOSES)?;
        let flow: Pending = serde_json::from_slice(&payload).ok()?;
        let now = Utc::now().timestamp();
        if flow.state != state
            || flow.expires_at <= now
            || flow.expires_at > now.saturating_add(PENDING_TTL_SECONDS + 60)
        {
            return None;
        }
        if query_value(query, "error").is_some() {
            return None;
        }
        let code = query_value(query, "code")?.trim().to_owned();
        if code.is_empty() || code.len() > 4096 || code.chars().any(char::is_control) {
            return None;
        }
        let metadata = self.metadata().await?;
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", flow.callback_uri.as_str()),
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.client_secret.as_str()),
            ("code_verifier", flow.verifier.as_str()),
        ];
        if let Some(resource) = self.resource.as_deref() {
            form.push(("resource", resource));
        }
        let response = self
            .client
            .post(metadata.token_endpoint.clone())
            .form(&form)
            .send()
            .await
            .ok()?;
        let tokens = response_json(response).await?;
        if !tokens
            .get("token_type")?
            .as_str()?
            .eq_ignore_ascii_case("bearer")
        {
            return None;
        }
        let access_token = bounded_string(&tokens, "access_token", 16_384)?;
        let id_token = bounded_string(&tokens, "id_token", 65_536)?;
        let refresh_token = tokens
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        if refresh_token
            .as_ref()
            .is_some_and(|value| value.len() > 16_384 || value.chars().any(char::is_control))
        {
            return None;
        }
        let token_type = tokens.get("token_type")?.as_str()?.to_owned();
        let token_expiry = tokens.get("expires_in").and_then(|value| {
            let seconds = match value {
                Value::Number(number) => number.as_i64().and_then(|n| i32::try_from(n).ok()),
                Value::String(text) => text.trim().parse::<i32>().ok(),
                _ => None,
            }?;
            Utc::now()
                .checked_add_signed(chrono::Duration::seconds(i64::from(seconds)))
                .map(dotnet_roundtrip)
        });
        let identity_claims = self
            .validate_id_token(
                &id_token,
                &flow.nonce,
                &metadata.jwks_uri,
                &metadata.id_token_signing_alg_values_supported,
            )
            .await?;
        let response = self
            .client
            .get(metadata.userinfo_endpoint.clone())
            .bearer_auth(&access_token)
            .send()
            .await
            .ok()?;
        let userinfo = response_json(response).await?;
        if userinfo.get("sub")?.as_str()? != identity_claims.get("sub")?.as_str()? {
            return None;
        }
        let mut claims = Vec::new();
        for (name, value) in identity_claims.as_object()? {
            append_claims(&mut claims, name, value);
        }
        for (name, value) in userinfo.as_object()? {
            append_claims(&mut claims, name, value);
        }
        if !claims
            .iter()
            .any(|(name, value)| name == "email" && !value.trim().is_empty())
        {
            return None;
        }
        let expires_at = Utc::now().checked_add_signed(chrono::Duration::days(30))?;
        Some(AuthenticatedIdentity {
            claims,
            access_token,
            id_token,
            refresh_token,
            token_type,
            saved_expires_at: token_expiry,
            expires_at,
            remember: flow.remember,
            return_url: flow.return_url,
            secure: flow.secure,
            state,
        })
    }

    async fn validate_id_token(
        &self,
        token: &str,
        expected_nonce: &str,
        jwks_uri: &Url,
        supported_algorithms: &[String],
    ) -> Option<Value> {
        if token.len() > 65_536 {
            return None;
        }
        let parts = token.split('.').collect::<Vec<_>>();
        if parts.len() != 3 {
            return None;
        }
        let head: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).ok()?).ok()?;
        let algorithm = head.get("alg")?.as_str()?;
        if !matches!(
            algorithm,
            "RS256" | "RS384" | "RS512" | "PS256" | "PS384" | "PS512" | "ES256" | "ES384" | "ES512"
        ) || !supported_algorithms
            .iter()
            .any(|supported| supported == algorithm)
        {
            return None;
        }
        let kid = head.get("kid")?.as_str()?;
        if kid.is_empty() || kid.len() > 256 {
            return None;
        }
        let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).ok()?).ok()?;
        let jwks = self.document(jwks_uri.clone()).await?;
        let keys = jwks.get("keys")?.as_array()?;
        if keys.len() > 32 {
            return None;
        }
        let signature = URL_SAFE_NO_PAD.decode(parts[2]).ok()?;
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        let valid_signature = keys
            .iter()
            .filter(|key| {
                key.get("kid").and_then(Value::as_str) == Some(kid)
                    && key
                        .get("use")
                        .is_none_or(|value| value.as_str() == Some("sig"))
                    && key
                        .get("alg")
                        .is_none_or(|value| value.as_str() == Some(algorithm))
            })
            .any(|key| {
                if algorithm.starts_with("ES") {
                    let (curve, width) = match algorithm {
                        "ES256" => ("P-256", 32),
                        "ES384" => ("P-384", 48),
                        "ES512" => ("P-521", 66),
                        _ => return false,
                    };
                    if key.get("kty").and_then(Value::as_str) != Some("EC")
                        || key.get("crv").and_then(Value::as_str) != Some(curve)
                    {
                        return false;
                    }
                    let Some(x) = key
                        .get("x")
                        .and_then(Value::as_str)
                        .and_then(|value| URL_SAFE_NO_PAD.decode(value).ok())
                    else {
                        return false;
                    };
                    let Some(y) = key
                        .get("y")
                        .and_then(Value::as_str)
                        .and_then(|value| URL_SAFE_NO_PAD.decode(value).ok())
                    else {
                        return false;
                    };
                    if x.len() != width || y.len() != width || signature.len() != width * 2 {
                        return false;
                    }
                    let mut point = Vec::with_capacity(width * 2 + 1);
                    point.push(0x04);
                    point.extend_from_slice(&x);
                    point.extend_from_slice(&y);
                    return match algorithm {
                        "ES256" => {
                            let Ok(public) = P256VerifyingKey::from_sec1_bytes(&point) else {
                                return false;
                            };
                            let Ok(signature) = P256Signature::from_slice(&signature) else {
                                return false;
                            };
                            public.verify(signing_input.as_bytes(), &signature).is_ok()
                        }
                        "ES384" => {
                            let Ok(public) = P384VerifyingKey::from_sec1_bytes(&point) else {
                                return false;
                            };
                            let Ok(signature) = P384Signature::from_slice(&signature) else {
                                return false;
                            };
                            public.verify(signing_input.as_bytes(), &signature).is_ok()
                        }
                        "ES512" => {
                            let Ok(public) = P521VerifyingKey::from_sec1_bytes(&point) else {
                                return false;
                            };
                            let Ok(signature) = P521Signature::from_slice(&signature) else {
                                return false;
                            };
                            public.verify(signing_input.as_bytes(), &signature).is_ok()
                        }
                        _ => false,
                    };
                }
                if key.get("kty").and_then(Value::as_str) != Some("RSA") {
                    return false;
                }
                let Some(n) = key
                    .get("n")
                    .and_then(Value::as_str)
                    .and_then(|value| URL_SAFE_NO_PAD.decode(value).ok())
                else {
                    return false;
                };
                let Some(e) = key
                    .get("e")
                    .and_then(Value::as_str)
                    .and_then(|value| URL_SAFE_NO_PAD.decode(value).ok())
                else {
                    return false;
                };
                if !(256..=1024).contains(&n.len()) || e.is_empty() || e.len() > 8 {
                    return false;
                }
                let Ok(public) =
                    RsaPublicKey::new(BigUint::from_bytes_be(&n), BigUint::from_bytes_be(&e))
                else {
                    return false;
                };
                match algorithm {
                    "RS256" => public
                        .verify(
                            Pkcs1v15Sign::new::<RsaSha256>(),
                            &RsaSha256::digest(signing_input.as_bytes()),
                            &signature,
                        )
                        .is_ok(),
                    "RS384" => public
                        .verify(
                            Pkcs1v15Sign::new::<RsaSha384>(),
                            &RsaSha384::digest(signing_input.as_bytes()),
                            &signature,
                        )
                        .is_ok(),
                    "RS512" => public
                        .verify(
                            Pkcs1v15Sign::new::<RsaSha512>(),
                            &RsaSha512::digest(signing_input.as_bytes()),
                            &signature,
                        )
                        .is_ok(),
                    "PS256" => public
                        .verify(
                            Pss::new::<RsaSha256>(),
                            &RsaSha256::digest(signing_input.as_bytes()),
                            &signature,
                        )
                        .is_ok(),
                    "PS384" => public
                        .verify(
                            Pss::new::<RsaSha384>(),
                            &RsaSha384::digest(signing_input.as_bytes()),
                            &signature,
                        )
                        .is_ok(),
                    "PS512" => public
                        .verify(
                            Pss::new::<RsaSha512>(),
                            &RsaSha512::digest(signing_input.as_bytes()),
                            &signature,
                        )
                        .is_ok(),
                    _ => false,
                }
            });
        if !valid_signature {
            return None;
        }
        let now = Utc::now().timestamp();
        let exp = claims.get("exp")?.as_i64()?;
        let iat = claims.get("iat")?.as_i64()?;
        if exp <= now || iat > now.saturating_add(60) || iat >= exp {
            return None;
        }
        if claims
            .get("nbf")
            .and_then(Value::as_i64)
            .is_some_and(|nbf| nbf > now.saturating_add(60) || nbf >= exp)
        {
            return None;
        }
        if claims.get("iss")?.as_str()? != self.issuer_identifier {
            return None;
        }
        let audience = claims.get("aud")?;
        let contains_client = audience.as_str() == Some(&self.client_id)
            || audience.as_array().is_some_and(|values| {
                values
                    .iter()
                    .any(|value| value.as_str() == Some(&self.client_id))
            });
        if !contains_client {
            return None;
        }
        if audience.as_array().is_some_and(|values| values.len() > 1)
            && claims.get("azp").and_then(Value::as_str) != Some(&self.client_id)
        {
            return None;
        }
        if claims.get("nonce")?.as_str()? != expected_nonce
            || claims.get("sub")?.as_str()?.trim().is_empty()
        {
            return None;
        }
        Some(claims)
    }

    pub(crate) fn failure_location(&self) -> String {
        format!(
            "{}{}/?authError=oidc_remote_failure",
            self.frontend_url.as_str().trim_end_matches('/'),
            self.app_base_path
        )
    }

    pub(crate) fn correlation_cookie_name(state: &str) -> Option<String> {
        (state.len() == 43
            && state
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
        .then(|| correlation_name(state))
    }
}

fn dotnet_roundtrip(value: DateTime<Utc>) -> String {
    // DateTime.ToString("o", InvariantCulture) emits seven fractional digits.
    let ticks = value.timestamp_subsec_nanos() / 100;
    format!("{}.{ticks:07}Z", value.format("%Y-%m-%dT%H:%M:%S"))
}

fn valid_origin(url: &Url) -> bool {
    url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

fn contract_loopback_http_issuer(
    issuer: &Url,
    production: bool,
    contract_http_enabled: bool,
    expected_port: Option<u16>,
    run: Option<&str>,
) -> bool {
    if production
        || !contract_http_enabled
        || issuer.scheme() != "http"
        || issuer.host_str() != Some("127.0.0.1")
        || issuer.port().is_none_or(|port| port <= 1024)
        || expected_port != issuer.port()
    {
        return false;
    }
    let Some(run) = run else {
        return false;
    };
    run.len() == 32
        && run
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod configuration_tests {
    use super::contract_loopback_http_issuer;
    use url::Url;

    const RUN: &str = "0123456789abcdef0123456789abcdef";

    fn issuer(value: &str) -> Url {
        Url::parse(value).expect("test issuer URL is valid")
    }

    #[test]
    fn loopback_http_is_enabled_only_by_complete_nonproduction_contract_config() {
        let local = issuer("http://127.0.0.1:49199");
        assert!(contract_loopback_http_issuer(
            &local,
            false,
            true,
            Some(49199),
            Some(RUN)
        ));

        assert!(!contract_loopback_http_issuer(
            &local,
            true,
            true,
            Some(49199),
            Some(RUN)
        ));
        assert!(!contract_loopback_http_issuer(
            &local,
            false,
            false,
            Some(49199),
            Some(RUN)
        ));
        assert!(!contract_loopback_http_issuer(
            &local,
            false,
            true,
            Some(49200),
            Some(RUN)
        ));
        assert!(!contract_loopback_http_issuer(
            &local,
            false,
            true,
            Some(49199),
            None
        ));
        assert!(!contract_loopback_http_issuer(
            &issuer("http://localhost:49199"),
            false,
            true,
            Some(49199),
            Some(RUN)
        ));
        assert!(!contract_loopback_http_issuer(
            &issuer("https://127.0.0.1:49199"),
            false,
            true,
            Some(49199),
            Some(RUN)
        ));
        assert!(!contract_loopback_http_issuer(
            &issuer("http://127.0.0.1:1024"),
            false,
            true,
            Some(1024),
            Some(RUN)
        ));
        assert!(!contract_loopback_http_issuer(
            &local,
            false,
            true,
            Some(49199),
            Some("not-a-run-id")
        ));
    }
}
fn query_value(query: Option<&str>, name: &str) -> Option<String> {
    url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.into_owned())
}
fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|value| value.trim().split_once('='))
        .rfind(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim_matches('"').to_owned())
}
fn bounded_string(value: &Value, name: &str, max: usize) -> Option<String> {
    value
        .get(name)?
        .as_str()
        .filter(|value| {
            !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
        })
        .map(str::to_owned)
}
async fn response_json(mut response: reqwest::Response) -> Option<Value> {
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|len| len > MAX_DOCUMENT as u64)
    {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len().saturating_add(chunk.len()) > MAX_DOCUMENT {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).ok()
}
fn append_claims(output: &mut Vec<(String, String)>, name: &str, value: &Value) {
    if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
        return;
    }
    match value {
        Value::String(value) => {
            if value.len() > 8192 || value.chars().any(char::is_control) {
                return;
            }
            output.push((name.to_owned(), value.clone()));
        }
        Value::Bool(_) | Value::Number(_) => output.push((name.to_owned(), value.to_string())),
        Value::Array(values) => {
            for value in values {
                append_claims(output, name, value);
            }
        }
        Value::Null | Value::Object(_) => return,
    }
    if output.len() > 512 {
        output.truncate(512);
    }
}

fn normalize_base_path(value: &str) -> String {
    if value.trim().is_empty() || value == "/" {
        return String::new();
    }
    let prefixed = if value.starts_with('/') {
        value.to_owned()
    } else {
        format!("/{value}")
    };
    prefixed.trim_end_matches('/').to_owned()
}

fn resolve_callback_path(value: &str, app_base_path: &str) -> String {
    let raw = Url::parse(value)
        .map(|url| url.path().to_owned())
        .unwrap_or_else(|_| value.to_owned());
    let stripped = if !app_base_path.is_empty()
        && raw
            .get(..app_base_path.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(app_base_path))
        && raw
            .as_bytes()
            .get(app_base_path.len())
            .is_none_or(|next| *next == b'/')
    {
        &raw[app_base_path.len()..]
    } else {
        &raw
    };
    if stripped.is_empty() || stripped == "/" {
        "/auth/callback".to_owned()
    } else if stripped.starts_with('/') {
        stripped.to_owned()
    } else {
        format!("/{stripped}")
    }
}
fn random(size: usize) -> Option<String> {
    let mut bytes = vec![0u8; size];
    rsa::rand_core::OsRng.try_fill_bytes(&mut bytes).ok()?;
    Some(URL_SAFE_NO_PAD.encode(bytes))
}
fn correlation_name(state: &str) -> String {
    format!(".Passi.Mail.Oidc.{state}")
}
fn empty(status: StatusCode) -> Response {
    (status, "").into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_path_matches_dotnet_path_base_resolution() {
        assert_eq!(normalize_base_path("mailler/"), "/mailler");
        assert_eq!(normalize_base_path("/"), "");
        assert_eq!(
            resolve_callback_path("https://example.test/mailler/oauth2/authorize", "/mailler"),
            "/oauth2/authorize"
        );
        assert_eq!(
            resolve_callback_path("/mailler/oauth2/authorize", "/mailler"),
            "/oauth2/authorize"
        );
        assert_eq!(
            resolve_callback_path("https://example.test/maillerish/callback", "/mailler"),
            "/maillerish/callback"
        );
        assert_eq!(resolve_callback_path("/", "/mailler"), "/auth/callback");
    }

    #[test]
    fn optional_structured_claims_do_not_abort_a_valid_identity() {
        let mut claims = Vec::new();
        append_claims(&mut claims, "sub", &Value::String("subject-1".into()));
        append_claims(
            &mut claims,
            "email",
            &Value::String("user@example.test".into()),
        );
        append_claims(&mut claims, "name", &Value::Null);
        append_claims(&mut claims, "preferences", &json!({"theme":"dark"}));
        append_claims(
            &mut claims,
            "roles",
            &json!(["owner", {"nested":true}, null]),
        );
        assert_eq!(
            claims,
            vec![
                ("sub".into(), "subject-1".into()),
                ("email".into(), "user@example.test".into()),
                ("roles".into(), "owner".into()),
            ]
        );
    }
}
