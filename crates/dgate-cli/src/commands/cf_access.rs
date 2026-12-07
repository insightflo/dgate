//! Cloudflare Access JWT 이중 인증 방어선(`dg serve`용).
//!
//! `dg serve`가 Cloudflare Tunnel(`--public-origin`) 뒤에 놓였을 때, 앞단 Cloudflare Access가
//! 실수로 해제되거나 정책이 넓어져도 백엔드(`dgate serve`)가 직접 `Cf-Access-Jwt-Assertion`의
//! RS256 서명(`ring` + JWKS), `iss`, `aud`, `exp`/`nbf`, (선택) `email` 화이트리스트를 검증한다.
//!
//! - 직접 로컬 루프백(`127.0.0.1`/`localhost` 단일 Host + 프록시 헤더 0개)은 로컬 UX 유지를 위해 통과.
//! - 외부 Host 또는 `Cf-Connecting-Ip`/`Cf-Ray`/`X-Forwarded-*` 등 프록시 헤더가 하나라도 있으면
//!   GET·SSE·POST 구분 없이 모든 요청에 유효한 Cloudflare Access JWT를 강제한다(fail-closed).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::signature::{RsaPublicKeyComponents, RSA_PKCS1_2048_8192_SHA256};
use serde_json::Value;

const MAX_JWT_BYTES: usize = 8192;
const CLOCK_SKEW_SECS: i64 = 60;
const JWKS_TTL: Duration = Duration::from_secs(3600);
const UNKNOWN_KID_REFRESH_COOLDOWN: Duration = Duration::from_secs(30);
const FAILED_FETCH_RETRY_COOLDOWN: Duration = Duration::from_secs(5);
const JWKS_FETCH_TIMEOUT: Duration = Duration::from_secs(5);

/// Cloudflare·역방향 프록시가 붙이는 전달 헤더 — 하나라도 있으면 직접 로컬 요청으로 보지 않는다.
const PROXY_HEADERS: [&str; 10] = [
    "cf-connecting-ip",
    "cf-ray",
    "cf-visitor",
    "cdn-loop",
    "cf-access-jwt-assertion",
    "cf-access-authenticated-user-email",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "forwarded",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CfAccessConfig {
    /// 정규화된 issuer URL (끝 `/` 없음, 예: `https://my-team.cloudflareaccess.com`).
    pub issuer: String,
    pub jwks_url: String,
    pub audiences: Vec<String>,
    /// 소문자 정규화된 허용 이메일 목록(비어 있으면 서명·iss·aud·exp만 통과 시 허용).
    pub allowed_emails: Vec<String>,
}

impl CfAccessConfig {
    /// CLI 플래그/환경변수 값으로 설정을 조립한다.
    /// 전부 비어 있으면 `Ok(None)`(비활성), 일부만 지정됐거나 형식이 잘못되면 `Err`(fail-closed).
    pub fn from_inputs(
        team: Option<&str>,
        aud: Option<&str>,
        emails: Option<&str>,
    ) -> Result<Option<Self>, String> {
        let team = team.map(str::trim).filter(|s| !s.is_empty());
        let aud = aud.map(str::trim).filter(|s| !s.is_empty());
        let emails = emails.map(str::trim).filter(|s| !s.is_empty());

        if team.is_none() && aud.is_none() && emails.is_none() {
            return Ok(None);
        }
        let Some(team_raw) = team else {
            return Err(
                "Cloudflare Access 검증에는 --cf-access-team(또는 DGATE_CF_ACCESS_TEAM)이 필요합니다"
                    .to_string(),
            );
        };
        let Some(aud_raw) = aud else {
            return Err(
                "Cloudflare Access 검증에는 --cf-access-aud(또는 DGATE_CF_ACCESS_AUD)가 필요합니다"
                    .to_string(),
            );
        };

        let issuer = normalize_team_issuer(team_raw)?;
        let audiences: Vec<String> = aud_raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if audiences.is_empty() {
            return Err("--cf-access-aud 값이 비어 있습니다".to_string());
        }
        let allowed_emails: Vec<String> = emails
            .map(|raw| {
                raw.split(',')
                    .map(|e| e.trim().to_ascii_lowercase())
                    .filter(|e| !e.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        for email in &allowed_emails {
            if !email.contains('@') || email.chars().any(char::is_whitespace) {
                return Err(format!("invalid --cf-access-email \"{email}\""));
            }
        }
        let jwks_url = format!("{issuer}/cdn-cgi/access/certs");
        Ok(Some(Self {
            issuer,
            jwks_url,
            audiences,
            allowed_emails,
        }))
    }
}

/// `--cf-access-team` 정규화:
/// - `my-team` → `https://my-team.cloudflareaccess.com`
/// - `my-team.cloudflareaccess.com` → `https://my-team.cloudflareaccess.com`
/// - `https://my-team.cloudflareaccess.com/` → `https://my-team.cloudflareaccess.com`
/// 경로·쿼리·userinfo·`http://` 스킴은 SSRF 방지를 위해 거부한다.
pub fn normalize_team_issuer(raw: &str) -> Result<String, String> {
    let s = raw.trim().trim_end_matches('/');
    if s.is_empty() {
        return Err("--cf-access-team 값이 비어 있습니다".to_string());
    }
    if s.chars()
        .any(|c| !c.is_ascii() || c.is_ascii_whitespace() || matches!(c, '@' | '?' | '#' | '\\'))
    {
        return Err(format!("invalid --cf-access-team \"{raw}\""));
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("http://") {
        return Err("--cf-access-team must use https (not http)".to_string());
    }
    let host = if let Some(rest) = lower.strip_prefix("https://") {
        if rest.contains('/') {
            return Err(format!("--cf-access-team must not include a path: \"{raw}\""));
        }
        rest.to_string()
    } else if lower.contains("://") || lower.contains('/') {
        return Err(format!("invalid --cf-access-team \"{raw}\""));
    } else if lower.contains('.') {
        lower
    } else {
        format!("{lower}.cloudflareaccess.com")
    };
    if !is_valid_hostname(&host) {
        return Err(format!("invalid --cf-access-team host \"{host}\""));
    }
    Ok(format!("https://{host}"))
}

fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() || !host.contains('.') || host.contains("..") {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

#[derive(Debug, Clone)]
struct RsaJwk {
    n: Vec<u8>,
    e: Vec<u8>,
}

#[derive(Debug, Default)]
struct JwksCache {
    keys: HashMap<String, RsaJwk>,
    fetched_at: Option<Instant>,
    last_attempt: Option<Instant>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedAccess {
    pub email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessDeny {
    Unauthorized(String),
    Forbidden(String),
    ServiceUnavailable(String),
}

impl AccessDeny {
    pub fn http_status(&self) -> &'static str {
        match self {
            Self::Unauthorized(_) => "401 Unauthorized",
            Self::Forbidden(_) => "403 Forbidden",
            Self::ServiceUnavailable(_) => "503 Service Unavailable",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Unauthorized(m) | Self::Forbidden(m) | Self::ServiceUnavailable(m) => m,
        }
    }
}

pub type JwksFetcher = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

pub struct CfAccessVerifier {
    config: CfAccessConfig,
    cache: Mutex<JwksCache>,
    fetcher: JwksFetcher,
}

impl CfAccessVerifier {
    pub fn new(config: CfAccessConfig) -> Self {
        Self::with_fetcher(config, Arc::new(fetch_jwks_http))
    }

    pub fn with_fetcher(config: CfAccessConfig, fetcher: JwksFetcher) -> Self {
        Self {
            config,
            cache: Mutex::new(JwksCache::default()),
            fetcher,
        }
    }

    pub fn config(&self) -> &CfAccessConfig {
        &self.config
    }

    /// 기동 시 1회 JWKS를 미리 불러온다(실패해도 로컬 모드는 유지, 외부 요청은 fail-closed).
    pub fn warm_up(&self) -> Result<usize, String> {
        let keys = self.fetch_and_parse_jwks()?;
        let count = keys.len();
        let now = Instant::now();
        if let Ok(mut guard) = self.cache.lock() {
            guard.keys = keys;
            guard.fetched_at = Some(now);
            guard.last_attempt = Some(now);
        }
        Ok(count)
    }

    /// HTTP 요청 헤더를 검사한다.
    /// - `Ok(None)`: 프록시 헤더 없는 직접 로컬 루프백 요청(통과).
    /// - `Ok(Some(v))`: 외부/프록시 요청이며 Cloudflare Access JWT 서명·클레임 검증 통과.
    /// - `Err(deny)`: 거부(`401`/`403`/`503`).
    pub fn verify_headers(
        &self,
        headers: &[(String, String)],
        port: u16,
    ) -> Result<Option<VerifiedAccess>, AccessDeny> {
        let now_sec = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        self.verify_headers_at(headers, port, now_sec)
    }

    pub fn verify_headers_at(
        &self,
        headers: &[(String, String)],
        port: u16,
        now_sec: i64,
    ) -> Result<Option<VerifiedAccess>, AccessDeny> {
        let hosts = header_values(headers, "Host");
        if hosts.len() != 1 {
            return Err(AccessDeny::Unauthorized(
                "single Host header required".to_string(),
            ));
        }
        if is_direct_local_request(headers, hosts[0], port) {
            return Ok(None);
        }

        let jwts = header_values(headers, "Cf-Access-Jwt-Assertion");
        if jwts.is_empty() {
            return Err(AccessDeny::Unauthorized(
                "Cloudflare Access JWT header required".to_string(),
            ));
        }
        let token = jwts[0].trim();
        if token.is_empty() || jwts.iter().any(|v| v.trim() != token) {
            return Err(AccessDeny::Unauthorized(
                "invalid Cloudflare Access JWT header".to_string(),
            ));
        }
        if token.len() > MAX_JWT_BYTES {
            return Err(AccessDeny::Unauthorized(
                "Cloudflare Access JWT exceeds size limit".to_string(),
            ));
        }

        let header_emails = header_values(headers, "Cf-Access-Authenticated-User-Email");
        let header_email = if header_emails.is_empty() {
            None
        } else {
            let first = header_emails[0].trim().to_ascii_lowercase();
            if first.is_empty()
                || header_emails
                    .iter()
                    .any(|e| e.trim().to_ascii_lowercase() != first)
            {
                return Err(AccessDeny::Forbidden(
                    "conflicting Cloudflare Access email header".to_string(),
                ));
            }
            Some(first)
        };

        let verified = self.verify_jwt_at(token, header_email.as_deref(), now_sec)?;
        Ok(Some(verified))
    }

    fn verify_jwt_at(
        &self,
        token: &str,
        header_email: Option<&str>,
        now_sec: i64,
    ) -> Result<VerifiedAccess, AccessDeny> {
        let mut parts = token.split('.');
        let (Some(header_b64), Some(payload_b64), Some(sig_b64), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(AccessDeny::Unauthorized(
                "malformed Cloudflare Access JWT".to_string(),
            ));
        };

        let header_bytes = URL_SAFE_NO_PAD
            .decode(header_b64)
            .map_err(|_| AccessDeny::Unauthorized("invalid JWT header encoding".to_string()))?;
        let header_val: Value = serde_json::from_slice(&header_bytes)
            .map_err(|_| AccessDeny::Unauthorized("invalid JWT header JSON".to_string()))?;

        let alg = header_val.get("alg").and_then(Value::as_str).unwrap_or("");
        if alg != "RS256" {
            return Err(AccessDeny::Unauthorized(format!(
                "unsupported JWT alg \"{alg}\" (expected RS256)"
            )));
        }
        let kid = header_val
            .get("kid")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AccessDeny::Unauthorized("missing JWT kid".to_string()))?;

        let key = self.resolve_key(kid)?;
        let sig_bytes = URL_SAFE_NO_PAD
            .decode(sig_b64)
            .map_err(|_| AccessDeny::Unauthorized("invalid JWT signature encoding".to_string()))?;
        let signing_input = format!("{header_b64}.{payload_b64}");
        let public_key = RsaPublicKeyComponents {
            n: key.n.as_slice(),
            e: key.e.as_slice(),
        };
        public_key
            .verify(
                &RSA_PKCS1_2048_8192_SHA256,
                signing_input.as_bytes(),
                &sig_bytes,
            )
            .map_err(|_| AccessDeny::Unauthorized("invalid JWT signature".to_string()))?;

        let payload_bytes = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .map_err(|_| AccessDeny::Unauthorized("invalid JWT payload encoding".to_string()))?;
        let payload: Value = serde_json::from_slice(&payload_bytes)
            .map_err(|_| AccessDeny::Unauthorized("invalid JWT payload JSON".to_string()))?;

        // iss 검증
        let iss = payload
            .get("iss")
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_end_matches('/').to_ascii_lowercase())
            .ok_or_else(|| AccessDeny::Unauthorized("missing JWT iss claim".to_string()))?;
        if iss != self.config.issuer {
            return Err(AccessDeny::Unauthorized(
                "Cloudflare Access JWT issuer mismatch".to_string(),
            ));
        }

        // aud 검증 (배열 또는 단일 문자열 모두 허용)
        let aud_ok = match payload.get("aud") {
            Some(Value::String(s)) => self.config.audiences.iter().any(|a| a == s),
            Some(Value::Array(arr)) => arr
                .iter()
                .filter_map(Value::as_str)
                .any(|s| self.config.audiences.iter().any(|a| a == s)),
            _ => false,
        };
        if !aud_ok {
            return Err(AccessDeny::Unauthorized(
                "Cloudflare Access JWT audience mismatch".to_string(),
            ));
        }

        // exp 검증 (필수)
        let exp = payload
            .get("exp")
            .and_then(Value::as_i64)
            .ok_or_else(|| AccessDeny::Unauthorized("missing JWT exp claim".to_string()))?;
        if now_sec > exp + CLOCK_SKEW_SECS {
            return Err(AccessDeny::Unauthorized(
                "Cloudflare Access JWT expired".to_string(),
            ));
        }

        // nbf 검증 (있으면)
        if let Some(nbf) = payload.get("nbf").and_then(Value::as_i64) {
            if nbf > now_sec + CLOCK_SKEW_SECS {
                return Err(AccessDeny::Unauthorized(
                    "Cloudflare Access JWT not yet valid".to_string(),
                ));
            }
        }

        let jwt_email = payload
            .get("email")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        if let (Some(h_email), Some(j_email)) = (header_email, jwt_email.as_deref()) {
            if h_email != j_email {
                return Err(AccessDeny::Forbidden(
                    "Cloudflare Access email header mismatch".to_string(),
                ));
            }
        }

        if !self.config.allowed_emails.is_empty() {
            let Some(ref email) = jwt_email else {
                return Err(AccessDeny::Forbidden(
                    "Cloudflare Access JWT missing email claim".to_string(),
                ));
            };
            if !self.config.allowed_emails.iter().any(|a| a == email) {
                return Err(AccessDeny::Forbidden(
                    "Cloudflare Access email not allowed".to_string(),
                ));
            }
        }

        Ok(VerifiedAccess { email: jwt_email })
    }

    fn resolve_key(&self, kid: &str) -> Result<RsaJwk, AccessDeny> {
        let now = Instant::now();
        let (cached_key, should_fetch, cache_empty) = {
            let guard = self.cache.lock().map_err(|_| {
                AccessDeny::ServiceUnavailable("JWKS cache lock poisoned".to_string())
            })?;
            let empty = guard.keys.is_empty();
            let fresh = guard
                .fetched_at
                .is_some_and(|t| now.saturating_duration_since(t) < JWKS_TTL);
            if fresh {
                if let Some(k) = guard.keys.get(kid) {
                    return Ok(k.clone());
                }
            }
            let cooldown = if empty {
                FAILED_FETCH_RETRY_COOLDOWN
            } else {
                UNKNOWN_KID_REFRESH_COOLDOWN
            };
            let cooldown_ok = guard
                .last_attempt
                .is_none_or(|t| now.saturating_duration_since(t) >= cooldown);
            let fallback_key = guard.keys.get(kid).cloned();
            // TTL 만료 또는 미등록 kid일 때만 쿨다운을 지켜 재조회한다(스팸 kid DoS 방지).
            let need_refresh = (!fresh || fallback_key.is_none()) && cooldown_ok;
            (fallback_key, need_refresh, empty)
        };

        if should_fetch {
            match self.fetch_and_parse_jwks() {
                Ok(keys) => {
                    let fetched_now = Instant::now();
                    let found = keys.get(kid).cloned();
                    if let Ok(mut guard) = self.cache.lock() {
                        guard.keys = keys;
                        guard.fetched_at = Some(fetched_now);
                        guard.last_attempt = Some(fetched_now);
                    }
                    return found.ok_or_else(|| {
                        AccessDeny::Unauthorized("unknown Cloudflare Access signing key".to_string())
                    });
                }
                Err(err) => {
                    if let Ok(mut guard) = self.cache.lock() {
                        guard.last_attempt = Some(Instant::now());
                    }
                    // 캐시가 비어 있으면 fail-closed 503. 기존 캐시에 키가 있었으면(TTL만 지난 경우) 보수적으로 거부.
                    if cache_empty {
                        return Err(AccessDeny::ServiceUnavailable(format!(
                            "Cloudflare Access JWKS fetch failed: {err}"
                        )));
                    }
                    return cached_key.ok_or_else(|| {
                        AccessDeny::Unauthorized("unknown Cloudflare Access signing key".to_string())
                    });
                }
            }
        }

        if let Some(k) = cached_key {
            return Ok(k);
        }
        if cache_empty {
            return Err(AccessDeny::ServiceUnavailable(
                "Cloudflare Access JWKS not loaded".to_string(),
            ));
        }
        Err(AccessDeny::Unauthorized(
            "unknown Cloudflare Access signing key".to_string(),
        ))
    }

    fn fetch_and_parse_jwks(&self) -> Result<HashMap<String, RsaJwk>, String> {
        let body = (self.fetcher)(&self.config.jwks_url)?;
        parse_jwks_json(&body)
    }
}

fn fetch_jwks_http(url: &str) -> Result<String, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(JWKS_FETCH_TIMEOUT)
        .timeout_read(JWKS_FETCH_TIMEOUT)
        .timeout(JWKS_FETCH_TIMEOUT)
        .build();
    let resp = agent
        .get(url)
        .call()
        .map_err(|e| format!("GET {url} failed: {e}"))?;
    resp.into_string()
        .map_err(|e| format!("read {url} body failed: {e}"))
}

fn parse_jwks_json(raw: &str) -> Result<HashMap<String, RsaJwk>, String> {
    let v: Value = serde_json::from_str(raw).map_err(|e| format!("invalid JWKS JSON: {e}"))?;
    let keys = v
        .get("keys")
        .and_then(Value::as_array)
        .ok_or_else(|| "JWKS missing keys array".to_string())?;
    let mut out = HashMap::new();
    for item in keys {
        let kty = item.get("kty").and_then(Value::as_str).unwrap_or("");
        if kty != "RSA" {
            continue;
        }
        if let Some(u) = item.get("use").and_then(Value::as_str) {
            if u != "sig" {
                continue;
            }
        }
        if let Some(alg) = item.get("alg").and_then(Value::as_str) {
            if alg != "RS256" {
                continue;
            }
        }
        let Some(kid) = item
            .get("kid")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let (Some(n_b64), Some(e_b64)) = (
            item.get("n").and_then(Value::as_str),
            item.get("e").and_then(Value::as_str),
        ) else {
            continue;
        };
        let (Ok(n), Ok(e)) = (URL_SAFE_NO_PAD.decode(n_b64), URL_SAFE_NO_PAD.decode(e_b64)) else {
            continue;
        };
        if n.is_empty() || e.is_empty() {
            continue;
        }
        out.insert(kid.to_string(), RsaJwk { n, e });
    }
    if out.is_empty() {
        return Err("JWKS contained no usable RS256 RSA keys".to_string());
    }
    Ok(out)
}

fn header_values<'a>(headers: &'a [(String, String)], name: &str) -> Vec<&'a str> {
    headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
        .collect()
}

pub fn is_loopback_host(host: &str, port: u16) -> bool {
    let h = host.trim().to_ascii_lowercase();
    h == "127.0.0.1"
        || h == format!("127.0.0.1:{port}")
        || h == "localhost"
        || h == format!("localhost:{port}")
        || h == "[::1]"
        || h == format!("[::1]:{port}")
}

pub fn is_loopback_origin(origin: &str, port: u16) -> bool {
    let o = origin.trim().trim_end_matches('/').to_ascii_lowercase();
    o == "http://127.0.0.1"
        || o == format!("http://127.0.0.1:{port}")
        || o == "http://localhost"
        || o == format!("http://localhost:{port}")
        || o == "http://[::1]"
        || o == format!("http://[::1]:{port}")
}

fn is_direct_local_request(headers: &[(String, String)], host: &str, port: u16) -> bool {
    if !is_loopback_host(host, port) {
        return false;
    }
    if headers
        .iter()
        .any(|(k, _)| PROXY_HEADERS.iter().any(|p| k.eq_ignore_ascii_case(p)))
    {
        return false;
    }
    let origins = header_values(headers, "Origin");
    if origins.len() > 1 {
        return false;
    }
    if let Some(o) = origins.first() {
        if !is_loopback_origin(o, port) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 테스트 전용 공개 JWK와 일회성 키로 사전 서명된 JWT 벡터(개인키는 저장소에 존재하지 않음).
    const TEST_ISSUER: &str = "https://example-team.cloudflareaccess.com";
    const TEST_AUD: &str = "aud-tag-1234567890";
    const TEST_NOW: i64 = 1_800_000_000;

    const JWK_1_JSON: &str = r#"{"keys":[{"kid":"kid-1","kty":"RSA","alg":"RS256","use":"sig","n":"jG_Q9o7AksfVPTfQ2suRe_pBTpxx5vaxITtVtqBJhtooGEOexmJrits48eP6y1EURHrEAd2iX9GATeEnYQLOvq60kDHCyleMQAfBYZjafcGwftKgzOS7OM-iVGflgpSw0bWbWDYsykYRy-nUzSw9YpGFG2ULHamTDhC1sx0GSsc5Wu4DQjLsxYz0_uJ6wgLztBZHv4VY38Y0qm5s7uXLg6MawtnfhoqAiuTcx4xUTNdafTdVGJdjEDe1kGdFXHVwr8QLV3Ra6ISgkP8HnQ6-ubQnggNowq9P_xEB3Q4aNR5Py9P2OkNXAfph7JIBkLsd21nbeOqD1pF8jUGnHabjYw","e":"AQAB"}],"public_cert":{"kid":"kid-1","cert":"unused"},"public_certs":[]}"#;

    const JWK_1_AND_2_JSON: &str = r#"{"keys":[{"kid":"kid-1","kty":"RSA","alg":"RS256","use":"sig","n":"jG_Q9o7AksfVPTfQ2suRe_pBTpxx5vaxITtVtqBJhtooGEOexmJrits48eP6y1EURHrEAd2iX9GATeEnYQLOvq60kDHCyleMQAfBYZjafcGwftKgzOS7OM-iVGflgpSw0bWbWDYsykYRy-nUzSw9YpGFG2ULHamTDhC1sx0GSsc5Wu4DQjLsxYz0_uJ6wgLztBZHv4VY38Y0qm5s7uXLg6MawtnfhoqAiuTcx4xUTNdafTdVGJdjEDe1kGdFXHVwr8QLV3Ra6ISgkP8HnQ6-ubQnggNowq9P_xEB3Q4aNR5Py9P2OkNXAfph7JIBkLsd21nbeOqD1pF8jUGnHabjYw","e":"AQAB"},{"kid":"kid-2","kty":"RSA","alg":"RS256","use":"sig","n":"4_MUhyRassvi_XnCcfc8wbuTe3vzjp5BRyU8tIc3yRF4Np8ej6EE_dnWNIA53b0J1EwWef1CcCGCg5izzulfsns5YfWW8A3_advGe2nFy2715bJ0qISru0DgppltuZ1lh8oViSm0ISV6S1DXV-7ALFRBlNBoXsVBAfYYmquKUSQsBeQqbF7fEuz6LCbu-0KzkFLPZaGxsTs4Eu8f8RwXhOcPFuAYHopz_lN-chg9fmdHHqk_H0BKVjhszxPC2lz5msnujvNd0Jux4Eo-P3LIDVFG3NE4S-r0bOEcGoPhOI_RR3QtuYbUg3CMVTs86uUxv_jDxZIm3pTlcb9egbGp8w","e":"AQAB"}]}"#;

    const JWT_VALID_K1: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6ImtpZC0xIiwidHlwIjoiSldUIn0.eyJpc3MiOiJodHRwczovL2V4YW1wbGUtdGVhbS5jbG91ZGZsYXJlYWNjZXNzLmNvbSIsImF1ZCI6WyJhdWQtdGFnLTEyMzQ1Njc4OTAiXSwiZW1haWwiOiJvd25lckBleGFtcGxlLmNvbSIsImlhdCI6MTc5OTk5OTk0MCwibmJmIjoxNzk5OTk5OTQwLCJleHAiOjE4MDAwMDM2MDAsInR5cGUiOiJhcHAifQ.GSMBbHsVodmbk5z4H4biBOPdkrp5bfJ-F8ljryVvoAl1m-Q6hIm9weVIixae6jWfjKQzthfyRfVM9h6KTXACp__2nGTkbANbRB5CzTw8LnE1xRUhMuyHmsXJCz2oxrl0JCHc8zvePEpaBc9In-Xeg4OW_A9PzSNpr30xro6rp1IIdglni3hG0WxdQyOdeTNtAesOerF9heopL_z7u8G9Oz1duIIhM2LNyGadGVGJbAzkeJcF2-0XQTJ3X49q7tl4Ang9gRhNV-dVFxaCvY9GrJa9MWmlwvem0DNNTqvjZ65CKoT7TwznbLtYSt5bHfnTV3PSUNGMfutsUTuMqbg0qw";
    const JWT_VALID_K1_STR_AUD: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6ImtpZC0xIiwidHlwIjoiSldUIn0.eyJpc3MiOiJodHRwczovL2V4YW1wbGUtdGVhbS5jbG91ZGZsYXJlYWNjZXNzLmNvbS8iLCJhdWQiOiJhdWQtdGFnLTEyMzQ1Njc4OTAiLCJlbWFpbCI6Ik93bmVyQEV4YW1wbGUuQ09NIiwiaWF0IjoxNzk5OTk5OTQwLCJleHAiOjE4MDAwMDM2MDB9.V2sAyFGxrw_g60Xex1rFU1vUrwIe8lPMdfIg-qtqJvd7op5NQzzzkIWLPjl2fcWdSegNuVz90vZJBGyggSqgWu1xmF5KVgMx1IHaiSx8PJxH4siTYHqluXauCFwLc2DaIXepTcPQ1VlvvNjYoQxIuBvRxANyx8huV1I1FpxyMvtDn79V_2up0Qz8xeXberO7dITg_cXDj9NOBA_s_AGPx1sGXzoJx1E1wA7i49TjteHkQtESix8ZEINOk-_uojmzJ-bk1Mv8g201qcUqRl4dx7tsYUcyerhbaiBe4-0R59mgnCSF6I9As1MyLMfb5FGmsSR3SgjmoIp3v11j34TdHw";
    const JWT_VALID_K2: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6ImtpZC0yIiwidHlwIjoiSldUIn0.eyJpc3MiOiJodHRwczovL2V4YW1wbGUtdGVhbS5jbG91ZGZsYXJlYWNjZXNzLmNvbSIsImF1ZCI6WyJhdWQtdGFnLTEyMzQ1Njc4OTAiXSwiZW1haWwiOiJvd25lckBleGFtcGxlLmNvbSIsImlhdCI6MTc5OTk5OTk0MCwiZXhwIjoxODAwMDAzNjAwfQ.wXMctEkInNjsH21hvvl5q49EDfxsmA8VSVLK3jL8S9-Tc1KlfdTiLg1DtFeHJdLRvh93iBK2VfXCWorpygbmvVVyJPsY4Sv7rLM3e5BuX_rY1lZAVniuHpwjFjsIWOwnyz30xHKKrN8qLwQadsJPpV7pbSNBJRzWqZIrM9LPMUXrGTuec6Jj3k72Ue8Fe65jWO_FDTcsRfNg0lK8G70ueKZp7Jo4tTpglhcwv6SvkpWfrk4MHKUfOCK9ob-sofFi0t7ewpwHr4bzAyynaN_Ql8UI7WIULm65cukT4gczZaRvNMftX-jdckbAKH7QtdFzTmOP4oeyc2i04d9dJwKjeQ";
    const JWT_WRONG_EMAIL: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6ImtpZC0xIiwidHlwIjoiSldUIn0.eyJpc3MiOiJodHRwczovL2V4YW1wbGUtdGVhbS5jbG91ZGZsYXJlYWNjZXNzLmNvbSIsImF1ZCI6WyJhdWQtdGFnLTEyMzQ1Njc4OTAiXSwiZW1haWwiOiJpbnRydWRlckBleGFtcGxlLmNvbSIsImlhdCI6MTc5OTk5OTk0MCwiZXhwIjoxODAwMDAzNjAwfQ.DkZwFZFe23UoEK97UH7wp3T9ENFKCQy6EsiQLpBQyelk_XrOLX3FmUCwD0ODzz2b1eSaxvum2U5ceOUAoPDTF6KQJFo89Cuxzn8Y0yq-7OK_Ausx5QdkeJN0aoIvZNuRG87uMbQ8KJ3eazC3VZaQcaoJb0rxduHFlTzR_6GqxWIPqKAnC5zu9SJSNKaTzOWmGZNAtYAi7T3FVVoe3QqK0_3wLqK5aKUyitO2c_ONJx6AqQ5q0e59DNGR6JIi8jT5C0lWZDbUULaW2_UWzQOhW2cds9yB2Ffmw0Zp3uSBDbzlC-Xo-J6pO1znW8_D6CNk9zv8b8lWuKRISf2GKNze-A";
    const JWT_WRONG_AUD: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6ImtpZC0xIiwidHlwIjoiSldUIn0.eyJpc3MiOiJodHRwczovL2V4YW1wbGUtdGVhbS5jbG91ZGZsYXJlYWNjZXNzLmNvbSIsImF1ZCI6WyJvdGhlci1hdWQiXSwiZW1haWwiOiJvd25lckBleGFtcGxlLmNvbSIsImlhdCI6MTc5OTk5OTk0MCwiZXhwIjoxODAwMDAzNjAwfQ.OWCCJxThXxL3e-lmze7sECU2roPinOO6DYf_lL501ULa3QiYl43VbSylf6ADqTF4CUaPdVI1-I1y7gex3mYflyV9pZCleMTRUxwpzEqDA1k4WaoPIEpbUvc0ksA1e95VdubSROlsAp-Ff24MCU6bHOmXbQANXNSlQSBKFAPEAl1IGNNfws9UsKYES-qFz121TITN87Tx5X_H9oHOmhmO6ybtbYVbxEWVgBMuIR100Un8Qs_Apl_h22Kv5k9YqVbgSox9XWpZxZD1anFbHKWAvXGTanQlTKtFxYfjLBJw5KRqyHIaBG3Apl-7-yxl32M3KlmPvhdR2YmjgcpTldFMNw";
    const JWT_WRONG_ISS: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6ImtpZC0xIiwidHlwIjoiSldUIn0.eyJpc3MiOiJodHRwczovL290aGVyLXRlYW0uY2xvdWRmbGFyZWFjY2Vzcy5jb20iLCJhdWQiOlsiYXVkLXRhZy0xMjM0NTY3ODkwIl0sImVtYWlsIjoib3duZXJAZXhhbXBsZS5jb20iLCJpYXQiOjE3OTk5OTk5NDAsImV4cCI6MTgwMDAwMzYwMH0.JUPq27f6Q3vBA_o5dNsy_f-_dCosXKqHtgoQ83DAtZBJHwOCjsjopZSamlyrXxheuRLu619GaEYaXMIrjNGF4pHy01JSzZLCasK1DZ91NhsjCPdR-Z1leTO-ff0C_h39jypUQNm37uWrzlO9gNd2Zhr6Y41QcYI46n8ul9iCfyjOHt1FsbKSxzWHfNvY4vJ0Mv7tLr3hDu4jAd6vZIcnzs_deMdHwYqBTPOfNOWYyShxugICnt3rmYjWylN5oKB1d63e4C-NQKGg245pywmiCZZDjS3lFeushMWcqsSQU5l9dQ1e7a0fyDuD8IfkfUOPK_W9TQ4rkEfMrEvJxAQJnA";
    const JWT_FUTURE_NBF: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6ImtpZC0xIiwidHlwIjoiSldUIn0.eyJpc3MiOiJodHRwczovL2V4YW1wbGUtdGVhbS5jbG91ZGZsYXJlYWNjZXNzLmNvbSIsImF1ZCI6WyJhdWQtdGFnLTEyMzQ1Njc4OTAiXSwiZW1haWwiOiJvd25lckBleGFtcGxlLmNvbSIsIm5iZiI6MTgwMDAwMDYwMCwiZXhwIjoxODAwMDAzNjAwfQ.FXcfH6kZFPffXyZIxJXYtWnkRPA7lwN88x2a_6e3KzsgX-UPy0NfQdF5KRMzes5ei8CEAdLMPbbLAbWhgkzySKMd0IrIfGE8HOvovTX-ZKqyzS0uSTqLGr3cjG4WaH9pXerUjLYxnoXeAnEhjO-KYRTX0k3joWkX7l51DS_IAaBDZVTL__Km7HzEADdgthNFgBVEPnVzLDxZA5XCw6Xytzp3neQlsUqcTgNFwpUv6rv6IEbwGeBQF0nFzNyyEav-T5Yw7KEq69AJA3Nahyf7zCL-r9KDBCyi2PZuNqPQD4QvlFx3TP8qXn7RX_8yZ_c4_Faz17L37SnqwAfHp_nX8A";
    const JWT_UNKNOWN_KID: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6ImtpZC11bmtub3duIiwidHlwIjoiSldUIn0.eyJpc3MiOiJodHRwczovL2V4YW1wbGUtdGVhbS5jbG91ZGZsYXJlYWNjZXNzLmNvbSIsImF1ZCI6WyJhdWQtdGFnLTEyMzQ1Njc4OTAiXSwiZW1haWwiOiJvd25lckBleGFtcGxlLmNvbSIsImV4cCI6MTgwMDAwMzYwMH0.OuUP3pOrk0dD__CHOAowEOP2x1x4Aocn953YzE-hzsQIiIw6lxSK1Al2PrGFgRV_LCBiggqK34DMW9byKjBSASuPj7Xvi5MK4yzhFFSasXlvl73sthdmibTnjEBpBz9dg7nEni7jXkXWaMWYLvUIdVkHotkBYG-8j99Wx7nIrAVoJZ6KIo8XJYFah0ycAOvuu6qeMsOd0bc513i-Zx0WW7bgmKJT3iCjomkvjNcNYJEPf11q59i-pxb27gxu-3CPM44QIAwgMhvJ3PWpBQbkj6pGOWXWF3HMO_XGqqRVw1WynIzuKwS0UdjnqKs7eySKqluIzhrq40XtdKmZNXmfVg";

    fn mk_verifier(jwks_body: &'static str, emails: Option<&str>) -> CfAccessVerifier {
        let cfg = CfAccessConfig::from_inputs(Some("example-team"), Some(TEST_AUD), emails)
            .expect("valid cfg")
            .expect("enabled");
        CfAccessVerifier::with_fetcher(cfg, Arc::new(move |_| Ok(jwks_body.to_string())))
    }

    fn hdrs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn config_normalizes_team_and_enforces_required_pairs() {
        assert_eq!(CfAccessConfig::from_inputs(None, None, None).unwrap(), None);
        assert!(CfAccessConfig::from_inputs(Some("my-team"), None, None).is_err());
        assert!(CfAccessConfig::from_inputs(None, Some("aud1"), None).is_err());
        assert!(CfAccessConfig::from_inputs(None, None, Some("a@b.com")).is_err());
        assert!(CfAccessConfig::from_inputs(Some("http://evil.com"), Some("aud1"), None).is_err());
        assert!(
            CfAccessConfig::from_inputs(Some("https://a.cloudflareaccess.com/path"), Some("aud1"), None)
                .is_err()
        );

        let c1 = CfAccessConfig::from_inputs(Some("my-team"), Some("aud1, aud2"), Some("Owner@Example.com"))
            .unwrap()
            .unwrap();
        assert_eq!(c1.issuer, "https://my-team.cloudflareaccess.com");
        assert_eq!(c1.jwks_url, "https://my-team.cloudflareaccess.com/cdn-cgi/access/certs");
        assert_eq!(c1.audiences, vec!["aud1", "aud2"]);
        assert_eq!(c1.allowed_emails, vec!["owner@example.com"]);

        let c2 = CfAccessConfig::from_inputs(
            Some("https://my-team.cloudflareaccess.com/"),
            Some("aud1"),
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(c2.issuer, "https://my-team.cloudflareaccess.com");
        assert!(c2.allowed_emails.is_empty());
    }

    #[test]
    fn direct_loopback_bypasses_while_proxied_or_public_requires_jwt() {
        let v = mk_verifier(JWK_1_JSON, Some("owner@example.com"));
        // 순수 로컬 루프백 요청은 통과.
        assert_eq!(
            v.verify_headers_at(&hdrs(&[("Host", "127.0.0.1:4747")]), 4747, TEST_NOW),
            Ok(None)
        );
        assert_eq!(
            v.verify_headers_at(
                &hdrs(&[("Host", "localhost:4747"), ("Origin", "http://localhost:4747")]),
                4747,
                TEST_NOW
            ),
            Ok(None)
        );
        // 중복 Host 헤더는 거부.
        assert!(matches!(
            v.verify_headers_at(
                &hdrs(&[("Host", "127.0.0.1:4747"), ("Host", "dg.example.com")]),
                4747,
                TEST_NOW
            ),
            Err(AccessDeny::Unauthorized(_))
        ));
        // Host가 127.0.0.1이어도 Cf-Connecting-Ip / X-Forwarded-For가 있으면 JWT 필수.
        assert!(matches!(
            v.verify_headers_at(
                &hdrs(&[("Host", "127.0.0.1:4747"), ("Cf-Connecting-Ip", "203.0.113.10")]),
                4747,
                TEST_NOW
            ),
            Err(AccessDeny::Unauthorized(_))
        ));
        assert!(matches!(
            v.verify_headers_at(
                &hdrs(&[("Host", "127.0.0.1:4747"), ("X-Forwarded-For", "203.0.113.10")]),
                4747,
                TEST_NOW
            ),
            Err(AccessDeny::Unauthorized(_))
        ));
        // 외부 Host에 JWT 누락 → 401.
        assert!(matches!(
            v.verify_headers_at(&hdrs(&[("Host", "dg.example.com")]), 4747, TEST_NOW),
            Err(AccessDeny::Unauthorized(_))
        ));
    }

    #[test]
    fn rs256_signature_and_claims_verification() {
        let v = mk_verifier(JWK_1_JSON, Some("owner@example.com"));
        // 정상 서명 + iss/aud/exp/email 일치 → 통과.
        let ok = v
            .verify_headers_at(
                &hdrs(&[
                    ("Host", "dg.example.com"),
                    ("Cf-Connecting-Ip", "198.51.100.1"),
                    ("Cf-Access-Jwt-Assertion", JWT_VALID_K1),
                    ("Cf-Access-Authenticated-User-Email", "owner@example.com"),
                ]),
                4747,
                TEST_NOW,
            )
            .expect("valid jwt should pass");
        assert_eq!(ok, Some(VerifiedAccess { email: Some("owner@example.com".to_string()) }));

        // 단일 문자열 aud + 대소문자 혼합 이메일 + 끝 슬래시 iss도 정규화되어 통과.
        let ok2 = v
            .verify_headers_at(
                &hdrs(&[
                    ("Host", "dg.example.com"),
                    ("Cf-Access-Jwt-Assertion", JWT_VALID_K1_STR_AUD),
                ]),
                4747,
                TEST_NOW,
            )
            .expect("string aud jwt should pass");
        assert_eq!(ok2, Some(VerifiedAccess { email: Some("owner@example.com".to_string()) }));

        // 서명 변조 → 401.
        let mut tampered_sig = JWT_VALID_K1.to_string();
        let last = tampered_sig.pop().unwrap();
        tampered_sig.push(if last == 'A' { 'B' } else { 'A' });
        assert!(matches!(
            v.verify_headers_at(
                &hdrs(&[("Host", "dg.example.com"), ("Cf-Access-Jwt-Assertion", &tampered_sig)]),
                4747,
                TEST_NOW
            ),
            Err(AccessDeny::Unauthorized(_))
        ));

        // alg: none 위조 → 401.
        let parts: Vec<&str> = JWT_VALID_K1.split('.').collect();
        let none_hdr = URL_SAFE_NO_PAD.encode(r#"{"alg":"none","kid":"kid-1","typ":"JWT"}"#);
        let forged_none = format!("{none_hdr}.{}.{}", parts[1], parts[2]);
        assert!(matches!(
            v.verify_headers_at(
                &hdrs(&[("Host", "dg.example.com"), ("Cf-Access-Jwt-Assertion", &forged_none)]),
                4747,
                TEST_NOW
            ),
            Err(AccessDeny::Unauthorized(_))
        ));

        // 만료(exp + skew 초과) → 401.
        assert!(matches!(
            v.verify_headers_at(
                &hdrs(&[("Host", "dg.example.com"), ("Cf-Access-Jwt-Assertion", JWT_VALID_K1)]),
                4747,
                TEST_NOW + 3600 + CLOCK_SKEW_SECS + 1
            ),
            Err(AccessDeny::Unauthorized(_))
        ));

        // 미래 nbf → 401.
        assert!(matches!(
            v.verify_headers_at(
                &hdrs(&[("Host", "dg.example.com"), ("Cf-Access-Jwt-Assertion", JWT_FUTURE_NBF)]),
                4747,
                TEST_NOW
            ),
            Err(AccessDeny::Unauthorized(_))
        ));

        // aud 불일치 → 401.
        assert!(matches!(
            v.verify_headers_at(
                &hdrs(&[("Host", "dg.example.com"), ("Cf-Access-Jwt-Assertion", JWT_WRONG_AUD)]),
                4747,
                TEST_NOW
            ),
            Err(AccessDeny::Unauthorized(_))
        ));

        // iss 불일치 → 401.
        assert!(matches!(
            v.verify_headers_at(
                &hdrs(&[("Host", "dg.example.com"), ("Cf-Access-Jwt-Assertion", JWT_WRONG_ISS)]),
                4747,
                TEST_NOW
            ),
            Err(AccessDeny::Unauthorized(_))
        ));

        // 이메일 화이트리스트 불일치 → 403.
        assert!(matches!(
            v.verify_headers_at(
                &hdrs(&[("Host", "dg.example.com"), ("Cf-Access-Jwt-Assertion", JWT_WRONG_EMAIL)]),
                4747,
                TEST_NOW
            ),
            Err(AccessDeny::Forbidden(_))
        ));

        // 이메일 헤더와 JWT 이메일 클레임 불일치 → 403.
        assert!(matches!(
            v.verify_headers_at(
                &hdrs(&[
                    ("Host", "dg.example.com"),
                    ("Cf-Access-Jwt-Assertion", JWT_VALID_K1),
                    ("Cf-Access-Authenticated-User-Email", "spoofed@example.com"),
                ]),
                4747,
                TEST_NOW
            ),
            Err(AccessDeny::Forbidden(_))
        ));
    }

    #[test]
    fn key_rotation_refreshes_jwks_and_throttles_unknown_kid_flood() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let cfg = CfAccessConfig::from_inputs(Some(TEST_ISSUER), Some(TEST_AUD), None)
            .unwrap()
            .unwrap();
        let v = CfAccessVerifier::with_fetcher(
            cfg,
            Arc::new(move |_| {
                let n = calls_ref.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Ok(JWK_1_JSON.to_string())
                } else {
                    Ok(JWK_1_AND_2_JSON.to_string())
                }
            }),
        );

        // 첫 호출: kid-1 로드(fetch 1회).
        assert_eq!(v.warm_up().unwrap(), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // 쿨다운 시뮬레이션: last_attempt를 60초 전으로 되돌려 키 로테이션(kid-2) 재조회 허용.
        v.cache.lock().unwrap().last_attempt = Some(Instant::now() - Duration::from_secs(60));
        let ok = v
            .verify_headers_at(
                &hdrs(&[("Host", "dg.example.com"), ("Cf-Access-Jwt-Assertion", JWT_VALID_K2)]),
                4747,
                TEST_NOW,
            )
            .expect("rotated kid-2 should pass after refresh");
        assert!(ok.is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // 직후 미등록 kid 스팸이 와도 쿨다운 내에서는 JWKS 재조회하지 않는다.
        assert!(matches!(
            v.verify_headers_at(
                &hdrs(&[("Host", "dg.example.com"), ("Cf-Access-Jwt-Assertion", JWT_UNKNOWN_KID)]),
                4747,
                TEST_NOW
            ),
            Err(AccessDeny::Unauthorized(_))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn jwks_fetch_outage_fails_closed_with_503() {
        let cfg = CfAccessConfig::from_inputs(Some(TEST_ISSUER), Some(TEST_AUD), None)
            .unwrap()
            .unwrap();
        let v = CfAccessVerifier::with_fetcher(
            cfg,
            Arc::new(|_| Err("network unreachable".to_string())),
        );
        // 캐시가 비어 있고 JWKS 조회 실패 → 503 fail-closed.
        assert!(matches!(
            v.verify_headers_at(
                &hdrs(&[("Host", "dg.example.com"), ("Cf-Access-Jwt-Assertion", JWT_VALID_K1)]),
                4747,
                TEST_NOW
            ),
            Err(AccessDeny::ServiceUnavailable(_))
        ));
        // 같은 상태에서 직접 로컬 루프백은 영향 없이 계속 동작.
        assert_eq!(
            v.verify_headers_at(&hdrs(&[("Host", "127.0.0.1:4747")]), 4747, TEST_NOW),
            Ok(None)
        );
    }
}
