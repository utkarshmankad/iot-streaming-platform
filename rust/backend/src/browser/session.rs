use super::problem::Problem;
use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::{
    collections::HashMap,
    env, io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use uuid::Uuid;

const COOKIE: &str = "IOTSESSION";
const CSRF: &str = "X-CSRF-TOKEN";
const IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const BCRYPT_COST: u32 = 10;

#[derive(Clone)]
pub(super) struct Principal {
    pub operator_id: Uuid,
    username: String,
    pub tenant_id: Uuid,
}

#[derive(Clone)]
struct Session {
    csrf: Uuid,
    principal: Option<Principal>,
    last_seen: Instant,
}

struct Sessions {
    entries: HashMap<Uuid, Session>,
    last_cleanup: Instant,
}

impl Sessions {
    fn prune(&mut self) {
        let now = Instant::now();
        if now.duration_since(self.last_cleanup) >= Duration::from_secs(60) {
            self.entries
                .retain(|_, session| now.duration_since(session.last_seen) < IDLE_TIMEOUT);
            self.last_cleanup = now;
        }
    }
}

pub struct Browser {
    pub pool: PgPool,
    pub restore_hold: bool,
    pub command_ttl_ms: i64,
    sessions: Mutex<Sessions>,
    hashes: HashMap<&'static str, String>,
    unknown_hash: String,
    secure_cookie: bool,
    trend_limit: u64,
    trend_usage: Mutex<HashMap<Uuid, (i64, u64)>>,
}

#[derive(sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Membership {
    #[serde(skip)]
    operator_id: Uuid,
    tenant_id: Uuid,
    display_name: String,
    role: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionView {
    username: String,
    active_tenant_id: Uuid,
    tenants: Vec<Membership>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CsrfView {
    header_name: &'static str,
    token: Uuid,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Credentials {
    username: Option<String>,
    password: Option<String>,
    tenant_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TenantChoice {
    tenant_id: Option<Uuid>,
}

impl Browser {
    pub fn new(pool: PgPool) -> io::Result<Self> {
        let mut hashes = HashMap::new();
        for (name, variable) in [
            ("operator-a", "IOT_OPERATOR_A_PASSWORD"),
            ("operator-b", "IOT_OPERATOR_B_PASSWORD"),
        ] {
            if let Ok(password) = env::var(variable)
                && !password.trim().is_empty()
            {
                if password.len() > 72 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("{variable} must fit BCrypt's 72-byte limit"),
                    ));
                }
                hashes.insert(name, hash(password)?);
            }
        }
        let secure_cookie = boolean_env("IOT_SESSION_SECURE_COOKIE")?;
        let restore_hold = boolean_env("IOT_CONTROL_RESTORE_HOLD")?;
        let command_ttl_ms = env::var("IOT_COMMAND_TTL_MS")
            .unwrap_or_else(|_| "60000".into())
            .parse::<i64>()
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "IOT_COMMAND_TTL_MS must be an integer",
                )
            })?
            .clamp(1000, 60_000);
        let trend_limit = env::var("IOT_TRENDS_PER_TENANT_PER_MINUTE")
            .unwrap_or_else(|_| "120".into())
            .parse::<u64>()
            .ok()
            .filter(|limit| *limit > 0)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "trend query limit must be positive",
                )
            })?;
        Ok(Self {
            pool,
            hashes,
            secure_cookie,
            restore_hold,
            command_ttl_ms,
            trend_limit,
            trend_usage: Mutex::new(HashMap::new()),
            unknown_hash: hash(Uuid::new_v4().to_string())?,
            sessions: Mutex::new(Sessions {
                entries: HashMap::new(),
                last_cleanup: Instant::now(),
            }),
        })
    }

    pub(super) fn principal(
        &self,
        headers: &HeaderMap,
        write: bool,
    ) -> Result<(Uuid, Principal), Problem> {
        let (id, session) = if write {
            self.checked_csrf(headers)?
        } else {
            self.lookup(headers)?.ok_or_else(Problem::unauthenticated)?
        };
        Ok((id, session.principal.ok_or_else(Problem::unauthenticated)?))
    }

    pub(super) fn reserve_trend(&self, tenant: Uuid, minute: i64) -> Result<(), Problem> {
        let mut usage = self
            .trend_usage
            .lock()
            .map_err(|_| Problem::unavailable())?;
        let window = usage.entry(tenant).or_default();
        if window.0 != minute {
            *window = (minute, 0);
        }
        if window.1 >= self.trend_limit {
            return Err(Problem::trend_rate_limit());
        }
        window.1 += 1;
        Ok(())
    }

    async fn verify(&self, username: &str, password: String) -> Result<(), Problem> {
        if password.len() > 72 {
            return Err(Problem::unauthenticated());
        }
        let recognized = self.hashes.get(username);
        let hash = recognized.unwrap_or(&self.unknown_hash).clone();
        let valid = tokio::task::spawn_blocking(move || bcrypt::verify(password, &hash))
            .await
            .map_err(|_| Problem::unavailable())?
            .map_err(|_| Problem::unavailable())?;
        if valid && recognized.is_some() {
            Ok(())
        } else {
            Err(Problem::unauthenticated())
        }
    }

    async fn memberships(&self, username: &str) -> Result<Vec<Membership>, Problem> {
        sqlx::query_as::<_, Membership>(
            "SELECT operator_id,tenant_id,display_name,role FROM registry.browser_memberships($1)",
        )
        .bind(username)
        .fetch_all(&self.pool)
        .await
        .map_err(|_| Problem::unavailable())
    }

    fn lookup(&self, headers: &HeaderMap) -> Result<Option<(Uuid, Session)>, Problem> {
        let Some(id) = session_cookie(headers) else {
            return Ok(None);
        };
        let mut sessions = self.sessions.lock().map_err(|_| Problem::unavailable())?;
        let now = Instant::now();
        sessions.prune();
        match sessions.entries.get_mut(&id) {
            Some(session) if now.duration_since(session.last_seen) < IDLE_TIMEOUT => {
                session.last_seen = now;
                Ok(Some((id, session.clone())))
            }
            _ => {
                sessions.entries.remove(&id);
                Ok(None)
            }
        }
    }

    fn checked_csrf(&self, headers: &HeaderMap) -> Result<(Uuid, Session), Problem> {
        let (id, session) = self.lookup(headers)?.ok_or_else(Problem::invalid_csrf)?;
        let received = headers
            .get(CSRF)
            .and_then(|value| value.to_str().ok())
            .and_then(crate::wire::canonical_uuid)
            .ok_or_else(Problem::invalid_csrf)?;
        if !bool::from(received.as_bytes().ct_eq(session.csrf.as_bytes())) {
            return Err(Problem::invalid_csrf());
        }
        Ok((id, session))
    }

    fn rotate(
        &self,
        previous: Option<Uuid>,
        principal: Option<Principal>,
    ) -> Result<(Uuid, Uuid), Problem> {
        let mut sessions = self.sessions.lock().map_err(|_| Problem::unavailable())?;
        if let Some(id) = previous
            && sessions.entries.remove(&id).is_none()
        {
            return Err(Problem::invalid_csrf());
        }
        sessions.prune();
        let id = Uuid::new_v4();
        let csrf = Uuid::new_v4();
        sessions.entries.insert(
            id,
            Session {
                csrf,
                principal,
                last_seen: Instant::now(),
            },
        );
        Ok((id, csrf))
    }

    fn cookie(&self, id: Option<Uuid>) -> String {
        let value = id.map_or_else(String::new, |id| id.to_string());
        let mut cookie = format!("{COOKIE}={value}; Path=/api/v1; HttpOnly; SameSite=Strict");
        if self.secure_cookie {
            cookie.push_str("; Secure");
        }
        if id.is_none() {
            cookie.push_str("; Max-Age=0");
        }
        cookie
    }
}

fn boolean_env(name: &str) -> io::Result<bool> {
    match env::var(name).as_deref() {
        Ok("true") => Ok(true),
        Ok("false") | Err(_) => Ok(false),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} must be true or false"),
        )),
    }
}

fn hash(password: String) -> io::Result<String> {
    bcrypt::hash(password, BCRYPT_COST).map_err(|_| io::Error::other("could not configure BCrypt"))
}

fn session_cookie(headers: &HeaderMap) -> Option<Uuid> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(name, value)| {
            (name == COOKIE)
                .then(|| crate::wire::canonical_uuid(value))
                .flatten()
        })
}

pub async fn csrf(
    State(browser): State<Arc<Browser>>,
    headers: HeaderMap,
) -> Result<Response, Problem> {
    if let Some((_, session)) = browser.lookup(&headers)? {
        return Ok(reply(CsrfView {
            header_name: CSRF,
            token: session.csrf,
        }));
    }
    let (id, token) = browser.rotate(None, None)?;
    Ok(with_cookie(
        reply(CsrfView {
            header_name: CSRF,
            token,
        }),
        browser.cookie(Some(id)),
    ))
}

pub async fn login(
    State(browser): State<Arc<Browser>>,
    headers: HeaderMap,
    input: Result<Json<Credentials>, JsonRejection>,
) -> Result<Response, Problem> {
    let (old, _) = browser.checked_csrf(&headers)?;
    let Json(input) = input.map_err(|_| Problem::invalid_request())?;
    let username = input
        .username
        .filter(|name| !name.trim().is_empty() && name.encode_utf16().count() <= 64);
    let password = input
        .password
        .filter(|password| !password.trim().is_empty());
    let (Some(username), Some(password)) = (username, password) else {
        return Err(Problem::bad(
            "INVALID_CREDENTIALS",
            "Provide a username and password.",
        ));
    };
    browser.verify(&username, password).await?;
    let choices = browser.memberships(&username).await?;
    if choices.is_empty() {
        return Err(Problem::unauthenticated());
    }
    let selected = choices
        .iter()
        .find(|member| {
            input
                .tenant_id
                .is_none_or(|tenant| member.tenant_id == tenant)
        })
        .ok_or_else(Problem::forbidden)?;
    let principal = Principal {
        operator_id: selected.operator_id,
        username,
        tenant_id: selected.tenant_id,
    };
    let (new, _) = browser.rotate(Some(old), Some(principal.clone()))?;
    Ok(with_cookie(
        reply(view(principal, choices)),
        browser.cookie(Some(new)),
    ))
}

pub async fn current(
    State(browser): State<Arc<Browser>>,
    headers: HeaderMap,
) -> Result<Response, Problem> {
    let principal = browser
        .lookup(&headers)?
        .and_then(|(_, session)| session.principal)
        .ok_or_else(Problem::unauthenticated)?;
    let choices = active_choices(&browser, &principal).await?;
    if !choices
        .iter()
        .any(|member| member.tenant_id == principal.tenant_id)
    {
        return Err(Problem::forbidden());
    }
    Ok(reply(view(principal, choices)))
}

pub async fn switch_tenant(
    State(browser): State<Arc<Browser>>,
    headers: HeaderMap,
    input: Result<Json<TenantChoice>, JsonRejection>,
) -> Result<Response, Problem> {
    let (old, session) = browser.checked_csrf(&headers)?;
    let mut principal = session.principal.ok_or_else(Problem::unauthenticated)?;
    let Json(input) = input.map_err(|_| Problem::invalid_request())?;
    let requested = input
        .tenant_id
        .ok_or_else(|| Problem::bad("INVALID_TENANT", "Provide a tenant ID."))?;
    let choices = active_choices(&browser, &principal).await?;
    if !choices.iter().any(|member| member.tenant_id == requested) {
        return Err(Problem::forbidden());
    }
    principal.tenant_id = requested;
    let (new, _) = browser.rotate(Some(old), Some(principal.clone()))?;
    Ok(with_cookie(
        reply(view(principal, choices)),
        browser.cookie(Some(new)),
    ))
}

pub async fn logout(
    State(browser): State<Arc<Browser>>,
    headers: HeaderMap,
) -> Result<Response, Problem> {
    let (id, session) = browser.checked_csrf(&headers)?;
    session.principal.ok_or_else(Problem::unauthenticated)?;
    browser
        .sessions
        .lock()
        .map_err(|_| Problem::unavailable())?
        .entries
        .remove(&id);
    let response = (
        StatusCode::NO_CONTENT,
        [(header::CACHE_CONTROL, "no-store")],
    )
        .into_response();
    Ok(with_cookie(response, browser.cookie(None)))
}

async fn active_choices(
    browser: &Browser,
    principal: &Principal,
) -> Result<Vec<Membership>, Problem> {
    Ok(browser
        .memberships(&principal.username)
        .await?
        .into_iter()
        .filter(|member| member.operator_id == principal.operator_id)
        .collect())
}

fn view(principal: Principal, tenants: Vec<Membership>) -> SessionView {
    SessionView {
        username: principal.username,
        active_tenant_id: principal.tenant_id,
        tenants,
    }
}

pub(super) fn reply(body: impl Serialize) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn with_cookie(mut response: Response, cookie: String) -> Response {
    if let Ok(value) = cookie.parse() {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}
