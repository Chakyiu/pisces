//! HTTP routes. Docker control requires the session cookie. Health and login do not.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

use crate::access::{self, Principal};
use crate::audit::{self, ActorKind, AuditEvent, ExecutionMode, Outcome};
use crate::auth::{self, AuthConfig};
use crate::docker;
use crate::error::ApiError;
use crate::k8s;
use crate::notifications;
use crate::page::{self, ListPage};
use crate::stacks;
use crate::store::{self, Endpoint, Store};

mod immediate;
#[cfg(all(test, unix))]
mod immediate_tests;
use immediate::{completion_unverified, unverified_target};

#[derive(Clone)]
pub struct AppState {
    pub auth: AuthConfig,
    pub store: Arc<Mutex<Store>>,
    pub stack_apply: Arc<StackApplyLocks>,
    /// Every Docker endpoint here points to the same local daemon. An Immediate
    /// dispatch must exclude even a browser write via a different alias or stack.
    pub docker_writes: Arc<tokio::sync::RwLock<()>>,
    /// Endpoint list, agent credential, AI policy and proposals all live here.
    pub data_dir: std::path::PathBuf,
}

type StackApplyLock = tokio::sync::Mutex<()>;
type StackApplyLockMap = HashMap<(String, String), Weak<StackApplyLock>>;

#[derive(Default)]
pub struct StackApplyLocks {
    locks: tokio::sync::Mutex<StackApplyLockMap>,
}

impl StackApplyLocks {
    async fn lock(&self, endpoint_id: &str, project: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let key = (endpoint_id.to_string(), project.to_string());
        let lock = {
            let mut locks = self.locks.lock().await;
            locks.retain(|_, lock| lock.strong_count() > 0);
            if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
                lock
            } else {
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                locks.insert(key, Arc::downgrade(&lock));
                lock
            }
        };
        lock.lock_owned().await
    }
}

#[derive(Deserialize)]
struct LoginBody {
    username: String,
    password: String,
}

#[derive(Serialize)]
struct SessionOut {
    username: String,
}

#[derive(Deserialize)]
struct CreateEndpointBody {
    kind: String,
    name: String,
    context: Option<String>,
}

#[derive(Serialize)]
struct EndpointOut {
    id: String,
    name: String,
    kind: String,
    status: String,
}

#[derive(Serialize)]
struct Items<T> {
    items: Vec<T>,
}

#[derive(Serialize)]
struct NameOut {
    name: String,
}

#[derive(Deserialize)]
struct ListQuery {
    q: Option<String>,
    state: Option<String>,
    limit: Option<String>,
    cursor: Option<String>,
    tail: Option<String>,
}

#[derive(Deserialize)]
struct NotificationQuery {
    q: Option<String>,
    severity: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    limit: Option<String>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct ClearNotificationBody {
    reason: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NotificationSummary {
    failures: usize,
    warnings: usize,
    action_results: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NotificationPage {
    items: Vec<notifications::Notification>,
    total: usize,
    unfiltered_total: usize,
    next_cursor: Option<String>,
    summary: NotificationSummary,
}

#[derive(Deserialize)]
struct AuditQuery {
    q: Option<String>,
    kind: Option<String>,
    action: Option<String>,
    from: Option<String>,
    to: Option<String>,
    limit: Option<String>,
    cursor: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AuditPage {
    items: Vec<AuditEvent>,
    total: usize,
    unfiltered_total: usize,
    next_cursor: Option<String>,
    actions: Vec<&'static str>,
}

#[derive(Deserialize)]
struct ConsoleQuery {
    shell: Option<String>,
    user: Option<String>,
}

#[derive(Deserialize)]
struct FilesQuery {
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ConsoleMessage {
    Input { data: String },
    Resize { width: u16, height: u16 },
}

#[derive(Deserialize, Serialize)]
struct RunBody {
    image: String,
    name: Option<String>,
    ports: Option<Vec<RunPortBody>>,
}

#[derive(Deserialize, Serialize)]
struct RunPortBody {
    host: u16,
    container: u16,
    protocol: Option<String>,
}

#[derive(Deserialize)]
struct VolumeBody {
    name: String,
    driver: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct ContainerSettingsBody {
    name: String,
    restart_policy: String,
    restart_maximum_retry_count: Option<i64>,
}

#[derive(Clone, Deserialize, Serialize)]
struct DuplicateBody {
    name: String,
    image: Option<String>,
    command: Option<Vec<String>>,
    entrypoint: Option<Vec<String>>,
    env: Option<Vec<docker::EnvOut>>,
    labels: Option<Vec<docker::LabelOut>>,
    ports: Option<Vec<String>>,
    mounts: Option<Vec<docker::MountEdit>>,
    restart_policy: Option<String>,
    #[serde(default)]
    repull: bool,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct StackRepullBody {
    #[serde(default)]
    repull: bool,
}

#[derive(Deserialize)]
struct NetworkBody {
    name: String,
    driver: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct StackBody {
    project: String,
    compose: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    env: Option<Vec<docker::EnvOut>>,
    #[serde(default)]
    repull: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StackView {
    project: String,
    origin: &'static str,
    has_file: bool,
    running: usize,
    total: usize,
    state: &'static str,
    containers: Vec<docker::StackContainerOut>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    container_details: Vec<docker::ContainerOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    compose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    env: Option<Vec<docker::EnvOut>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ai_access: Option<docker::AiAccessLabel>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CredentialOut {
    id: String,
    issued_at: u64,
    expires_at: u64,
    revoked_at: Option<u64>,
    last_used_at: Option<u64>,
    ttl_secs: u64,
    idle_secs: u64,
    idle_deadline: Option<u64>,
    access_tier: access::AccessTier,
    state: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct IssuedCredentialOut {
    /// Shown once, at issue time. It is not stored anywhere.
    secret: String,
    #[serde(flatten)]
    credential: CredentialOut,
}

#[derive(Deserialize)]
struct AiAccessBody {
    state: access::State,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AiAccessOut {
    state: &'static str,
    forced_locked: bool,
    reason: String,
    mount: Option<String>,
    readable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<&'static str>,
}

fn credential_out(view: access::CredentialView) -> CredentialOut {
    CredentialOut {
        id: view.id,
        issued_at: view.issued_at,
        expires_at: view.expires_at,
        revoked_at: view.revoked_at,
        last_used_at: view.last_used_at,
        ttl_secs: view.ttl_secs,
        idle_secs: view.idle_secs,
        idle_deadline: view.idle_deadline,
        access_tier: view.access_tier,
        state: view.state,
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IssueBody {
    #[serde(default)]
    ttl_secs: Option<u64>,
    #[serde(default)]
    idle_secs: Option<u64>,
    #[serde(default)]
    capability: Option<String>,
}

fn issue_params_from_body(body: &[u8]) -> Result<access::IssueParams, ApiError> {
    if body.iter().all(|byte| byte.is_ascii_whitespace()) {
        return Ok(access::IssueParams::default());
    }
    let parsed: IssueBody = serde_json::from_slice(body)
        .map_err(|_| ApiError::validation("The request body is not valid."))?;
    let ttl_secs = parsed.ttl_secs.unwrap_or(access::AGENT_CRED_SECS);
    let idle_secs = parsed.idle_secs.unwrap_or(access::DEFAULT_IDLE_SECS);
    let ttl_secs = access::validate_ttl_secs(ttl_secs).map_err(ApiError::validation)?;
    let idle_secs = access::validate_idle_secs(idle_secs).map_err(ApiError::validation)?;
    let capability = match parsed.capability.as_deref().unwrap_or("operate") {
        "locked" => access::AccessTier::Locked,
        "read" => access::AccessTier::Read,
        "operate" => access::AccessTier::Operate,
        "immediate" => access::AccessTier::Immediate,
        _ => {
            return Err(ApiError::validation(
                "Capability must be locked, read, operate or immediate.",
            ))
        }
    };
    Ok(access::IssueParams {
        ttl_secs,
        idle_secs,
        capability,
    })
}

fn take_json<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    body.map(|Json(value)| value)
        .map_err(|_| ApiError::validation("The request body is not valid."))
}

fn safe_container_edit_error(error: ApiError) -> ApiError {
    if error.message_is_safe
        || error.message == "Recreate recovery incomplete: inspect container state before retrying."
    {
        return error;
    }
    match error.status {
        axum::http::StatusCode::BAD_REQUEST => ApiError::validation(
            "Container configuration is invalid. Environment values are excluded from errors.",
        ),
        axum::http::StatusCode::NOT_FOUND => ApiError::not_found("Container not found."),
        axum::http::StatusCode::CONFLICT => {
            ApiError::conflict("Container edit conflicts with an existing Docker resource.")
        }
        _ => ApiError::daemon(
            "Container edit failed. Check container state before retrying; environment values are excluded from errors.",
        ),
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/session", post(login).get(session).delete(logout))
        .route("/api/kubernetes/contexts", get(contexts))
        .route("/api/endpoints", get(list_endpoints).post(create_endpoint))
        .route(
            "/api/endpoints/{id}",
            axum::routing::delete(delete_endpoint),
        )
        .route("/api/endpoints/{id}/overview", get(overview))
        .route(
            "/api/endpoints/{id}/containers",
            get(list_containers).post(create_container),
        )
        .route(
            "/api/endpoints/{id}/stacks",
            get(list_stacks).post(create_stack),
        )
        .route(
            "/api/endpoints/{id}/stacks/{project}",
            get(get_stack).put(update_stack).delete(delete_stack),
        )
        .route(
            "/api/endpoints/{id}/stacks/{project}/start",
            post(stack_start),
        )
        .route(
            "/api/endpoints/{id}/stacks/{project}/stop",
            post(stack_stop),
        )
        .route(
            "/api/endpoints/{id}/stacks/{project}/restart",
            post(stack_restart),
        )
        .route(
            "/api/endpoints/{id}/containers/{container_id}",
            get(container_detail).delete(delete_container),
        )
        .route(
            "/api/endpoints/{id}/containers/{container_id}/files",
            get(container_files),
        )
        .route(
            "/api/endpoints/{id}/containers/{container_id}/logs",
            get(container_logs),
        )
        .route(
            "/api/endpoints/{id}/containers/{container_id}/logs/stream",
            get(container_logs_stream),
        )
        .route(
            "/api/endpoints/{id}/containers/{container_id}/stats/stream",
            get(container_stats_stream),
        )
        .route(
            "/api/endpoints/{id}/containers/{container_id}/console",
            get(container_console),
        )
        .route(
            "/api/endpoints/{id}/containers/{container_id}/attach",
            get(container_attach),
        )
        .route(
            "/api/endpoints/{id}/containers/{container_id}/start",
            post(start_container),
        )
        .route(
            "/api/endpoints/{id}/containers/{container_id}/stop",
            post(stop_container),
        )
        .route(
            "/api/endpoints/{id}/containers/{container_id}/restart",
            post(restart_container),
        )
        .route(
            "/api/endpoints/{id}/containers/{container_id}/config",
            get(container_config),
        )
        .route(
            "/api/endpoints/{id}/containers/{container_id}/settings",
            axum::routing::put(update_container_settings),
        )
        .route(
            "/api/endpoints/{id}/containers/{container_id}/duplicate",
            post(duplicate_container),
        )
        .route(
            "/api/endpoints/{id}/containers/{container_id}/recreate",
            post(recreate_container),
        )
        .route("/api/endpoints/{id}/images", get(list_images))
        .route(
            "/api/endpoints/{id}/images/{image_ref}",
            axum::routing::delete(delete_image),
        )
        .route(
            "/api/endpoints/{id}/volumes",
            get(list_volumes).post(create_volume),
        )
        .route(
            "/api/endpoints/{id}/volumes/{name}",
            axum::routing::delete(delete_volume),
        )
        .route(
            "/api/endpoints/{id}/networks",
            get(list_networks).post(create_network),
        )
        .route(
            "/api/endpoints/{id}/networks/{name}",
            axum::routing::delete(delete_network),
        )
        .route(
            "/api/agent/credential",
            get(get_credential).post(issue_credential),
        )
        .route(
            "/api/agent/credentials",
            get(list_credentials).post(issue_credential),
        )
        .route(
            "/api/agent/credentials/{id}",
            axum::routing::delete(revoke_credential),
        )
        .route(
            "/api/ai-access/{id}/{container_id}",
            get(get_ai_access).put(put_ai_access),
        )
        .route(
            "/api/ai-access/stacks/{id}/{project}",
            get(get_stack_ai_access).put(put_stack_ai_access),
        )
        .route("/api/ai-access/stacks/{id}", get(list_stack_ai_access))
        .route("/api/ai-access/{id}", get(list_ai_access))
        .route("/api/audit-log", get(list_audit_log))
        .route("/api/notifications", get(list_notifications))
        .route("/api/notifications/active", get(active_notifications))
        .route("/api/notifications/{id}/clear", post(clear_notification))
        .route("/api/proposals", get(list_proposals))
        .route("/api/proposals/{id}/confirm", post(confirm_proposal))
        .route("/api/proposals/{id}/reject", post(reject_proposal))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            require_auth,
        ))
        .layer(axum::middleware::from_fn(no_store))
        .with_state(state)
}

async fn no_store(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    if let Ok(value) = HeaderValue::from_str("no-store") {
        response.headers_mut().insert(header::CACHE_CONTROL, value);
    }
    response
}

/// Set only by the queue or after an actual dispatch. A generic 2xx is
/// insufficient evidence of execution.
#[derive(Clone)]
struct AgentWrite {
    mode: ExecutionMode,
    outcome: Outcome,
    target: String,
}

fn audit_request(
    state: &AppState,
    principal: &Principal,
    method: &str,
    path: &str,
    response: &Response,
) {
    let Some(mut request) = audit::classify(method, path) else {
        return;
    };
    let (actor, actor_kind) = match principal {
        Principal::Browser { username } => (username.clone(), ActorKind::Human),
        Principal::Agent { credential_id } => (credential_id.clone(), ActorKind::Ai),
    };
    if request.action.starts_with("proposal.") {
        if let Ok(proposals) = access::load_proposals(&state.data_dir) {
            if let Some(proposal) = proposals
                .iter()
                .find(|proposal| proposal.id == request.target)
            {
                request.endpoint_id = Some(audit::identifier(&proposal.endpoint_id));
                request.target_type = Some(if proposal.project.is_some() {
                    "stack"
                } else {
                    "container"
                });
                request.target = proposal_target(proposal);
            }
        }
    }
    let (mode, outcome) = if let Some(write) = response.extensions().get::<AgentWrite>() {
        request.target = write.target.clone();
        (write.mode, write.outcome)
    } else if principal.is_agent() {
        request.target = audit::identifier(&request.target);
        (ExecutionMode::Denied, Outcome::Failure)
    } else if response.status().is_success() {
        (ExecutionMode::Operator, Outcome::Success)
    } else {
        (ExecutionMode::Operator, Outcome::Failure)
    };
    if let Err(message) = audit::record(
        &state.data_dir,
        access::now(),
        actor,
        actor_kind,
        &request,
        mode,
        outcome,
    ) {
        eprintln!("audit log: {message}");
    }
    // A queued or refused request is not a Docker action-result notice.
    if matches!(mode, ExecutionMode::Proposal | ExecutionMode::Denied)
        || outcome == Outcome::Unknown
    {
        return;
    }
    let endpoints: Vec<(String, String)> = lock(state)
        .list()
        .into_iter()
        .map(|endpoint| (endpoint.id, endpoint.name))
        .collect();
    if let Some(notice) =
        notifications::action_notice(request.action, &request.target, outcome, path, &endpoints)
    {
        if let Err(message) = notifications::record(&state.data_dir, notice, access::now()) {
            eprintln!("notifications: {message}");
        }
    }
}

async fn run_audited(
    state: &AppState,
    req: Request,
    next: Next,
    principal: &Principal,
    path: &str,
) -> Response {
    let method = req.method().as_str().to_string();
    let _browser_write = if principal.is_browser()
        && path.starts_with("/api/endpoints/")
        && matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE")
    {
        Some(state.docker_writes.read().await)
    } else {
        None
    };
    let response = next.run(req).await;
    audit_request(state, principal, &method, path, &response);
    response
}

fn audit_login(state: &AppState, actor: &str, outcome: Outcome) {
    if let Err(message) = audit::record(
        &state.data_dir,
        access::now(),
        actor.to_string(),
        ActorKind::Human,
        &audit::RequestAction {
            action: "auth.login",
            target: "session".into(),
            endpoint_id: None,
            target_type: None,
        },
        ExecutionMode::Operator,
        outcome,
    ) {
        eprintln!("audit log: {message}");
    }
}

async fn require_auth(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let public = path == "/api/health"
        || (path == "/api/session" && req.method() == axum::http::Method::POST);
    if public {
        return next.run(req).await;
    }

    let cookie = auth::token_from_headers(req.headers());
    let authorization = req
        .headers()
        .get(header::AUTHORIZATION)
        .map(|value| value.to_str().unwrap_or_default().to_string());
    if cookie.is_some() && authorization.is_some() {
        return ApiError::unauthorized(
            "Send either the session cookie or the agent credential, not both.",
        )
        .into_response();
    }

    if let Some(value) = authorization {
        // Contract: strip a case-sensitive `Bearer ` prefix, then the token must
        // carry the agent prefix. Nothing else is accepted on this header.
        let token = value.strip_prefix("Bearer ").unwrap_or_default().trim();
        if !token.starts_with(access::AGENT_PREFIX) {
            return ApiError::unauthorized("Those credentials were rejected.").into_response();
        }
        let credential_id = match access::verify_credential(&state.data_dir, token) {
            Ok(record) => {
                access::touch_credential(&state.data_dir, &record);
                if let Some(message) =
                    access::agent_call_block(req.method().as_str(), &path, &record)
                {
                    let response = ApiError::forbidden(message).into_response();
                    audit_request(
                        &state,
                        &Principal::Agent {
                            credential_id: record.id.clone(),
                        },
                        req.method().as_str(),
                        &path,
                        &response,
                    );
                    return response;
                }
                record.id
            }
            Err(access::CredentialError::Revoked) => {
                return ApiError::unauthorized(
                    "This agent credential was revoked. Issue a new one.",
                )
                .into_response();
            }
            Err(access::CredentialError::Expired) => {
                return ApiError::unauthorized("This agent credential expired. Issue a new one.")
                    .into_response();
            }
            Err(access::CredentialError::Idle) => {
                return ApiError::unauthorized(
                    "This agent credential was unused past its idle deadline. Issue a new one.",
                )
                .into_response();
            }
            Err(access::CredentialError::Rejected) => {
                return ApiError::unauthorized("Those credentials were rejected.").into_response();
            }
        };
        let principal = Principal::Agent { credential_id };
        req.extensions_mut().insert(principal.clone());
        if access::agent_route(req.method().as_str(), &path) == access::RouteAccess::Mutate {
            // Keep the lock and record the actual result even if an MCP client
            // times out or the HTTP connection closes during execution.
            return tokio::spawn(
                async move { run_audited(&state, req, next, &principal, &path).await },
            )
            .await
            .unwrap_or_else(|_| completion_unverified().into_response());
        }
        return run_audited(&state, req, next, &principal, &path).await;
    }

    let Some(token) = cookie else {
        return ApiError::unauthorized("Sign in required.").into_response();
    };
    let Some(username) = auth::username_from_token(&state.auth, &token) else {
        return ApiError::unauthorized("Your session ended. Sign in again.").into_response();
    };
    let principal = Principal::Browser { username };
    req.extensions_mut().insert(principal.clone());
    run_audited(&state, req, next, &principal, &path).await
}

fn browser_only(principal: &Principal) -> Result<(), ApiError> {
    if principal.is_browser() {
        Ok(())
    } else {
        Err(ApiError::forbidden(
            "That is a browser-only route for the AI agent.",
        ))
    }
}

/// CSRF guard for cookie-authenticated writes. The Next proxy forwards the
/// browser's Origin and its own `x-forwarded-host`, so a same-origin call
/// compares equal while a cross-site one does not. Requests without an Origin
/// are server-to-server and never carry the cookie.
fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<Uri>().ok())
    else {
        return true;
    };
    if !matches!(origin.scheme_str(), Some("http" | "https")) {
        return false;
    }
    if origin
        .path_and_query()
        .is_some_and(|path| path.as_str() != "/")
    {
        return false;
    }
    let Some(authority) = origin.authority() else {
        return false;
    };
    let matches = |candidate: Option<&str>| {
        candidate.is_some_and(|host| authority.as_str().eq_ignore_ascii_case(host))
    };
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    let forwarded = headers
        .get("x-forwarded-host")
        .and_then(|value| value.to_str().ok());
    matches(host) || matches(forwarded)
}

fn same_origin_guard(headers: &HeaderMap) -> Result<(), ApiError> {
    if same_origin(headers) {
        Ok(())
    } else {
        Err(ApiError::forbidden("Cross-origin request rejected."))
    }
}

// --- AI access ----------------------------------------------------------

struct AccessState {
    state: access::State,
    forced: bool,
    reason: String,
    mount: Option<String>,
    readable: bool,
}

fn locked_access_error(value: &AccessState) -> ApiError {
    let reason = if value.reason.is_empty() {
        "This container is locked for the agent.".to_string()
    } else {
        format!(
            "This container is locked for the agent because {}.",
            value.reason
        )
    };
    ApiError::forbidden(format!("The agent has no access. {reason}"))
}

fn require_access_read(value: &AccessState) -> Result<(), ApiError> {
    if value.state.allows_read() {
        Ok(())
    } else {
        Err(locked_access_error(value))
    }
}

fn require_access_operate(value: &AccessState) -> Result<(), ApiError> {
    if value.state.allows_operate() {
        Ok(())
    } else if value.state.allows_read() {
        Err(ApiError::forbidden(
            "This container is read-only for the agent. Change the policy to Operate first.",
        ))
    } else {
        Err(locked_access_error(value))
    }
}

fn ai_access_out(value: AccessState) -> AiAccessOut {
    AiAccessOut {
        state: value.state.as_str(),
        forced_locked: value.forced,
        reason: value.reason,
        mount: value.mount,
        readable: value.readable,
        scope: None,
    }
}

fn agent_access_label(
    state: &AppState,
    principal: &Principal,
    value: &AccessState,
) -> docker::AiAccessLabel {
    let mut label = docker::AiAccessLabel {
        state: value.state.as_str().to_string(),
        forced_locked: value.forced,
        reason: String::new(),
        mount: None,
        credential: None,
        lifecycle: None,
        limit: None,
    };
    if let Some(credential_id) = principal.agent_id() {
        if let Some(credential) = access::active_tier(&state.data_dir, credential_id) {
            label.credential = Some(credential.as_str().to_string());
            label.lifecycle =
                Some(access::lifecycle_decision(credential, value.state).to_string());
            label.limit = Some(
                access::lifecycle_limit(credential, value.state, value.forced).to_string(),
            );
        }
    }
    label
}

/// Policy plus live forced lock. Forced lock always wins over the stored state.
async fn access_for(
    state: &AppState,
    endpoint_id: &str,
    id: &str,
    live: &access::LiveAccess,
) -> AccessState {
    let policy = access::load_policy(&state.data_dir);
    let forced = access::forced_lock(&state.data_dir, live);
    if forced.locked {
        return AccessState {
            state: access::State::Locked,
            forced: true,
            reason: forced.reason,
            mount: forced.mount,
            readable: policy.readable,
        };
    }
    let mut value = access::policy_state(&policy, endpoint_id, live.canonical_id(id));
    let mut reason = String::new();
    if value.allows_read() {
        if let Some(shared) = shared_reference_reason(state, endpoint_id, live).await {
            value = access::State::Locked;
            reason = shared;
        }
    }
    AccessState {
        state: value,
        forced: false,
        reason,
        mount: None,
        readable: policy.readable,
    }
}

async fn container_access(
    state: &AppState,
    endpoint_id: &str,
    id: &str,
) -> Result<AccessState, ApiError> {
    let live = docker::live_access(id).await?;
    Ok(access_for(state, endpoint_id, id, &live).await)
}

/// `network_mode: container:x`, `volumes_from` and `links` inherit whatever the
/// target can do. One level only: the target's own forced lock plus its policy.
async fn shared_reference_reason(
    state: &AppState,
    endpoint_id: &str,
    live: &access::LiveAccess,
) -> Option<String> {
    let mut targets: Vec<String> = Vec::new();
    for mode in [live.network_mode.as_deref(), live.pid_mode.as_deref()]
        .into_iter()
        .flatten()
    {
        if let Some(target) = mode.strip_prefix("container:") {
            targets.push(target.to_string());
        }
    }
    targets.extend(live.volumes_from.iter().cloned());
    targets.extend(live.links.iter().cloned());
    for target in targets {
        let Some(value) = reference_state(state, endpoint_id, &target).await else {
            return Some("it shares resources with a container the agent cannot resolve".into());
        };
        if !value.allows_operate() {
            return Some(format!(
                "it shares resources with {target}, which is {} for the agent",
                value.as_str()
            ));
        }
    }
    None
}

async fn reference_state(
    state: &AppState,
    endpoint_id: &str,
    target: &str,
) -> Option<access::State> {
    let target = target.split(':').next().unwrap_or(target);
    let listed = docker::list_containers("", "").await.ok()?;
    let found = listed.into_iter().find(|container| {
        container.name == target || container.id == target || container.id.starts_with(target)
    })?;
    let live = docker::live_access(&found.id).await.ok()?;
    let forced = access::forced_lock(&state.data_dir, &live);
    if forced.locked {
        return Some(access::State::Locked);
    }
    let policy = access::load_policy(&state.data_dir);
    Some(access::policy_state(
        &policy,
        endpoint_id,
        live.canonical_id(&found.id),
    ))
}

fn locked_stack_access_error(value: &AccessState) -> ApiError {
    let reason = if value.reason.is_empty() {
        "This stack is locked for the agent.".to_string()
    } else {
        format!(
            "This stack is locked for the agent because {}.",
            value.reason
        )
    };
    ApiError::forbidden(format!("The agent has no access. {reason}"))
}

fn require_stack_access_read(value: &AccessState) -> Result<(), ApiError> {
    if value.state.allows_read() {
        Ok(())
    } else {
        Err(locked_stack_access_error(value))
    }
}

fn require_stack_access_operate(value: &AccessState) -> Result<(), ApiError> {
    if value.state.allows_operate() {
        Ok(())
    } else if value.state.allows_read() {
        Err(ApiError::forbidden(
            "This stack is read-only for the agent. Change the policy to Operate first.",
        ))
    } else {
        Err(locked_stack_access_error(value))
    }
}

/// A high-risk service force-locks the whole stack, just as it force-locks
/// that service as a container. Ordinary per-container policies still govern
/// container-scoped routes; the stack policy governs stack-scoped routes.
async fn stack_access_for(
    state: &AppState,
    policy: &access::StackPolicyFile,
    endpoint_id: &str,
    project: &str,
    containers: &[docker::StackContainerOut],
) -> Result<AccessState, ApiError> {
    for container in containers {
        docker::object_ref(&container.id)?;
        let live = docker::live_access(&container.id).await?;
        if live.id != container.id {
            return Err(unverified_target());
        }
        let forced = access::forced_lock(&state.data_dir, &live);
        if forced.locked {
            return Ok(AccessState {
                state: access::State::Locked,
                forced: true,
                reason: forced.reason,
                mount: forced.mount,
                readable: policy.readable,
            });
        }
    }
    let ids = member_ids(containers);
    let state_value = access::stack_policy_state(policy, endpoint_id, project, &ids);
    let reason = if access::stack_immediate_unbound(policy, endpoint_id, project, &ids) {
        "the stack member identities changed".to_string()
    } else {
        String::new()
    };
    Ok(AccessState {
        state: state_value,
        forced: false,
        reason,
        mount: None,
        readable: policy.readable,
    })
}

fn member_ids(containers: &[docker::StackContainerOut]) -> Vec<String> {
    let mut ids: Vec<_> = containers.iter().map(|item| item.id.clone()).collect();
    ids.sort_unstable();
    ids
}

async fn stack_members(project: &str) -> Result<Vec<docker::StackContainerOut>, ApiError> {
    Ok(docker::list_stacks("")
        .await?
        .into_iter()
        .find(|stack| stack.project == project)
        .map(|stack| stack.containers)
        .unwrap_or_default())
}

async fn stack_access(
    state: &AppState,
    endpoint_id: &str,
    project: &str,
) -> Result<AccessState, ApiError> {
    let containers = stack_members(project).await?;
    let policy = access::load_stack_policy(&state.data_dir);
    stack_access_for(state, &policy, endpoint_id, project, &containers).await
}

async fn require_stack_read(
    state: &AppState,
    endpoint_id: &str,
    project: &str,
) -> Result<(), ApiError> {
    let value = stack_access(state, endpoint_id, project).await?;
    require_stack_access_read(&value)
}

async fn require_stack_operate(
    state: &AppState,
    endpoint_id: &str,
    project: &str,
) -> Result<(), ApiError> {
    let value = stack_access(state, endpoint_id, project).await?;
    require_stack_access_operate(&value)
}

fn refusal_for(
    state: &AppState,
    mutation: &access::Mutation,
    reachable: &std::collections::HashMap<String, access::State>,
) -> Result<(), ApiError> {
    let lookup = |target: &str| {
        let key = target.split(':').next().unwrap_or(target);
        reachable.get(key).copied().unwrap_or(access::State::Locked)
    };
    match access::refusal(&state.data_dir, mutation, &lookup) {
        None => Ok(()),
        Some(message) => Err(ApiError::forbidden(message)),
    }
}

async fn reachable_map(
    state: &AppState,
    endpoint_id: &str,
) -> std::collections::HashMap<String, access::State> {
    let mut map = std::collections::HashMap::new();
    let Ok(listed) = docker::list_containers("", "").await else {
        return map;
    };
    for container in listed {
        let Ok(live) = docker::live_access(&container.id).await else {
            continue;
        };
        let value = access_for(state, endpoint_id, &container.id, &live).await;
        map.insert(container.name.clone(), value.state);
        map.insert(container.id.clone(), value.state);
    }
    map
}

async fn access_labels(
    state: &AppState,
    endpoint_id: &str,
    items: &[docker::ContainerOut],
) -> Vec<Option<docker::AiAccessLabel>> {
    let mut labels = Vec::with_capacity(items.len());
    for item in items {
        let label = match docker::live_access(&item.id).await {
            Ok(live) => {
                let out = ai_access_out(access_for(state, endpoint_id, &item.id, &live).await);
                Some(docker::AiAccessLabel {
                    state: out.state.to_string(),
                    forced_locked: out.forced_locked,
                    reason: out.reason,
                    mount: out.mount,
                    credential: None,
                    lifecycle: None,
                    limit: None,
                })
            }
            Err(_) => None,
        };
        labels.push(label);
    }
    labels
}

async fn list_credentials(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Items<CredentialOut>>, ApiError> {
    browser_only(&principal)?;
    let items = access::credential_views(&state.data_dir, access::now())
        .into_iter()
        .map(credential_out)
        .collect();
    Ok(Json(Items { items }))
}

async fn get_credential(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<CredentialOut>, ApiError> {
    browser_only(&principal)?;
    Ok(Json(credential_out(access::credential_view(
        &state.data_dir,
        access::now(),
    ))))
}

/// Issue one credential without replacing the others. Each stored record
/// carries its own Locked, Read, or Operate capability.
async fn issue_credential(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: String,
) -> Result<(StatusCode, Json<IssuedCredentialOut>), ApiError> {
    browser_only(&principal)?;
    same_origin_guard(&headers)?;
    let params = issue_params_from_body(body.as_bytes())?;
    let issued_by = match &principal {
        Principal::Browser { username } => username.clone(),
        Principal::Agent { .. } => String::new(),
    };
    let issued = access::issue_credential(&state.data_dir, &issued_by, access::now(), params)
        .map_err(|error| match error {
            access::IssueError::Invalid(message) => ApiError::validation(message),
            access::IssueError::Store(message) => ApiError::daemon(message),
        })?;
    Ok((
        StatusCode::CREATED,
        Json(IssuedCredentialOut {
            secret: issued.secret,
            credential: credential_out(issued.view),
        }),
    ))
}

async fn revoke_credential(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    browser_only(&principal)?;
    same_origin_guard(&headers)?;
    let now = access::now();
    let revoked = access::revoke_credential(&state.data_dir, &id, now).map_err(ApiError::daemon)?;
    if !revoked {
        return Err(ApiError::not_found(
            "There is no agent credential to revoke.",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn get_ai_access(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, container_id)): Path<(String, String)>,
) -> Result<Json<AiAccessOut>, ApiError> {
    browser_only(&principal)?;
    let endpoint = require_docker(&state, &id)?;
    let container_id = docker::object_ref(&container_id)?;
    let value = container_access(&state, &endpoint.id, container_id).await?;
    let mut out = ai_access_out(value);
    out.scope = Some("container");
    Ok(Json(out))
}

async fn put_ai_access(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, container_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<AiAccessBody>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    browser_only(&principal)?;
    same_origin_guard(&headers)?;
    let requested = take_json(body)?.state;
    let username = match &principal {
        Principal::Browser { username } => username.clone(),
        Principal::Agent { .. } => String::new(),
    };
    let endpoint = require_docker(&state, &id)?;
    let container_id = docker::object_ref(&container_id)?.to_string();
    let live = docker::live_access(&container_id).await?;
    let forced = access::forced_lock(&state.data_dir, &live);
    if forced.locked {
        return Err(ApiError::conflict(format!(
            "Forced lock: {}. Revoke the access on the host; the policy cannot override it.",
            forced.reason
        )));
    }
    access::remember_policy(
        &state.data_dir,
        access::PolicyEntry {
            // The engine's id, not the form the caller used: one container
            // must not end up with a short-id and a full-id entry.
            container_id: live.canonical_id(&container_id).to_string(),
            endpoint_id: endpoint.id.clone(),
            container_name: live.name.clone(),
            state: requested,
            updated_at: access::now(),
            updated_by: username,
        },
    )
    .map_err(ApiError::daemon)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn stack_known(state: &AppState, endpoint_id: &str, project: &str) -> Result<bool, ApiError> {
    if lock(state).stack_exists(endpoint_id, project) {
        return Ok(true);
    }
    Ok(docker::list_stacks("")
        .await?
        .into_iter()
        .any(|stack| stack.project == project))
}

async fn get_stack_ai_access(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, project)): Path<(String, String)>,
) -> Result<Json<AiAccessOut>, ApiError> {
    browser_only(&principal)?;
    let endpoint = require_docker(&state, &id)?;
    stacks::validate_project_name(&project)?;
    if !stack_known(&state, &endpoint.id, &project).await? {
        return Err(ApiError::not_found(format!("{project} was not found.")));
    }
    let value = stack_access(&state, &endpoint.id, &project).await?;
    let mut out = ai_access_out(value);
    out.scope = Some("stack");
    Ok(Json(out))
}

async fn put_stack_ai_access(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, project)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<AiAccessBody>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    browser_only(&principal)?;
    same_origin_guard(&headers)?;
    let requested = take_json(body)?.state;
    let username = match &principal {
        Principal::Browser { username } => username.clone(),
        Principal::Agent { .. } => String::new(),
    };
    let endpoint = require_docker(&state, &id)?;
    stacks::validate_project_name(&project)?;
    let members = stack_members(&project).await?;
    if members.is_empty() && !lock(&state).stack_exists(&endpoint.id, &project) {
        return Err(ApiError::not_found(format!("{project} was not found.")));
    }
    let policy = access::load_stack_policy(&state.data_dir);
    let value = stack_access_for(&state, &policy, &endpoint.id, &project, &members).await?;
    if value.forced {
        return Err(ApiError::conflict(format!(
            "Forced lock: {}. Revoke the access on the host; the policy cannot override it.",
            value.reason
        )));
    }
    access::remember_stack_policy(
        &state.data_dir,
        access::StackPolicyEntry {
            endpoint_id: endpoint.id.clone(),
            project,
            member_ids: (requested == access::State::Immediate).then(|| member_ids(&members)),
            state: requested,
            updated_at: access::now(),
            updated_by: username,
        },
    )
    .map_err(ApiError::daemon)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StackAiAccessItem {
    project: String,
    state: &'static str,
    forced_locked: bool,
    reason: String,
    mount: Option<String>,
}

async fn list_stack_ai_access(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> Result<Json<Items<StackAiAccessItem>>, ApiError> {
    browser_only(&principal)?;
    let endpoint = require_docker(&state, &id)?;
    let stacks = stack_views(&state, &endpoint.id, docker::list_stacks("").await?, "");
    let policy = access::load_stack_policy(&state.data_dir);
    let mut items = Vec::with_capacity(stacks.len());
    for stack in stacks {
        let value = stack_access_for(
            &state,
            &policy,
            &endpoint.id,
            &stack.project,
            &stack.containers,
        )
        .await?;
        let out = ai_access_out(value);
        items.push(StackAiAccessItem {
            project: stack.project,
            state: out.state,
            forced_locked: out.forced_locked,
            reason: out.reason,
            mount: out.mount,
        });
    }
    Ok(Json(Items { items }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AiAccessItem {
    container_id: String,
    container_name: String,
    state: &'static str,
    forced_locked: bool,
    reason: String,
    mount: Option<String>,
}

async fn list_ai_access(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> Result<Json<Items<AiAccessItem>>, ApiError> {
    browser_only(&principal)?;
    let endpoint = require_docker(&state, &id)?;
    let containers = docker::list_containers("", "").await?;
    let mut items = Vec::new();
    for container in containers {
        let Ok(live) = docker::live_access(&container.id).await else {
            continue;
        };
        let value = access_for(&state, &endpoint.id, &container.id, &live).await;
        let out = ai_access_out(value);
        items.push(AiAccessItem {
            container_id: container.id.clone(),
            container_name: container.name.clone(),
            state: out.state,
            forced_locked: out.forced_locked,
            reason: out.reason,
            mount: out.mount,
        });
    }
    Ok(Json(Items { items }))
}

async fn list_audit_log(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<AuditQuery>,
) -> Result<Json<AuditPage>, ApiError> {
    browser_only(&principal)?;
    let kind = match query.kind.as_deref().unwrap_or("all") {
        "" | "all" => None,
        "human" => Some(ActorKind::Human),
        "ai" => Some(ActorKind::Ai),
        _ => return Err(ApiError::validation("Actor kind must be human or ai.")),
    };
    let action = query.action.unwrap_or_default();
    if !action.is_empty() && !audit::ACTIONS.contains(&action.as_str()) {
        return Err(ApiError::validation("That audit action is not known."));
    }
    let from = audit_time_bound(query.from.as_deref(), "From")?;
    let to = audit_time_bound(query.to.as_deref(), "To")?;
    if from.zip(to).is_some_and(|(from, to)| from > to) {
        return Err(ApiError::validation("From must be before To."));
    }
    let q = query.q.unwrap_or_default().trim().to_ascii_lowercase();
    let mut items = audit::load_events(&state.data_dir).map_err(ApiError::unavailable)?;
    let unfiltered_total = items.len();
    items.retain(|item| {
        if kind.is_some_and(|kind| item.actor_kind != kind) {
            return false;
        }
        if !action.is_empty() && item.action != action {
            return false;
        }
        if from.is_some_and(|from| item.timestamp < from) {
            return false;
        }
        if to.is_some_and(|to| item.timestamp > to) {
            return false;
        }
        if !q.is_empty() {
            let haystack = format!(
                "{} {} {} {} {}",
                item.actor,
                item.action,
                item.target,
                item.endpoint_id.as_deref().unwrap_or_default(),
                item.target_type.as_deref().unwrap_or_default(),
            )
            .to_ascii_lowercase();
            if !haystack.contains(&q) {
                return false;
            }
        }
        true
    });
    items.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then_with(|| b.id.cmp(&a.id)));
    let list_query = ListQuery {
        q: None,
        state: None,
        limit: query.limit,
        cursor: query.cursor,
        tail: None,
    };
    let page = page_of(items, &list_query)?;
    Ok(Json(AuditPage {
        items: page.items,
        total: page.total,
        unfiltered_total,
        next_cursor: page.next_cursor,
        actions: audit::ACTIONS.to_vec(),
    }))
}

async fn list_notifications(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<NotificationQuery>,
) -> Result<Json<NotificationPage>, ApiError> {
    browser_only(&principal)?;
    let severity = match query.severity.as_deref().unwrap_or("all") {
        "" | "all" => None,
        "success" => Some(notifications::Severity::Success),
        "info" => Some(notifications::Severity::Info),
        "warning" => Some(notifications::Severity::Warning),
        "error" => Some(notifications::Severity::Error),
        _ => return Err(ApiError::validation("Severity must be success, info, warning, or error.")),
    };
    let kind = match query.kind.as_deref().unwrap_or("all") {
        "" | "all" => None,
        "action_result" => Some(notifications::NoticeType::ActionResult),
        "docker_state" => Some(notifications::NoticeType::DockerState),
        _ => return Err(ApiError::validation("Type must be action_result or docker_state.")),
    };
    let q = query.q.unwrap_or_default().trim().to_ascii_lowercase();
    let all = notifications::list(&state.data_dir, access::now()).map_err(ApiError::unavailable)?;
    let unfiltered_total = all.len();
    let summary = NotificationSummary {
        failures: all.iter().filter(|item| item.severity == notifications::Severity::Error).count(),
        warnings: all.iter().filter(|item| item.severity == notifications::Severity::Warning).count(),
        action_results: all
            .iter()
            .filter(|item| item.kind == notifications::NoticeType::ActionResult)
            .count(),
    };
    let filtered: Vec<notifications::Notification> = all
        .into_iter()
        .filter(|item| {
            if severity.is_some_and(|severity| item.severity != severity) {
                return false;
            }
            if kind.is_some_and(|kind| item.kind != kind) {
                return false;
            }
            if !q.is_empty() {
                let haystack = format!(
                    "{} {} {} {}",
                    item.title, item.body, item.endpoint_name, item.resource_name
                )
                .to_ascii_lowercase();
                if !haystack.contains(&q) {
                    return false;
                }
            }
            true
        })
        .collect();
    let list_query = ListQuery {
        q: None,
        state: None,
        limit: query.limit,
        cursor: query.cursor,
        tail: None,
    };
    let page = page_of(filtered, &list_query)?;
    Ok(Json(NotificationPage {
        items: page.items,
        total: page.total,
        unfiltered_total,
        next_cursor: page.next_cursor,
        summary,
    }))
}

async fn active_notifications(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Items<notifications::Notification>>, ApiError> {
    browser_only(&principal)?;
    let items = notifications::list(&state.data_dir, access::now())
        .map_err(ApiError::unavailable)?
        .into_iter()
        .filter(|item| item.cleared_at.is_none())
        .collect();
    Ok(Json(Items { items }))
}

async fn clear_notification(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<ClearNotificationBody>, JsonRejection>,
) -> Result<Json<notifications::Notification>, ApiError> {
    browser_only(&principal)?;
    same_origin_guard(&headers)?;
    let body = take_json(body)?;
    let reason = match body.reason.trim() {
        "manual" => notifications::ClearReason::Manual,
        "expired" => notifications::ClearReason::Expired,
        "opened" => notifications::ClearReason::Opened,
        _ => return Err(ApiError::validation("Reason must be manual, expired, or opened.")),
    };
    let item = notifications::clear(&state.data_dir, &id, reason, access::now())
        .map_err(ApiError::unavailable)?
        .ok_or_else(|| ApiError::not_found("That notification was not found."))?;
    Ok(Json(item))
}

fn audit_time_bound(value: Option<&str>, label: &str) -> Result<Option<u64>, ApiError> {
    let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
        return Ok(None);
    };
    value
        .parse::<u64>()
        .map(Some)
        .map_err(|_| ApiError::validation(format!("{label} must be a unix timestamp.")))
}

async fn list_proposals(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Items<access::Proposal>>, ApiError> {
    browser_only(&principal)?;
    access::expire_proposals(&state.data_dir, access::now());
    let mut items = access::load_proposals(&state.data_dir).map_err(ApiError::unavailable)?;
    items.sort_by_key(|item| std::cmp::Reverse(item.created_at));
    Ok(Json(Items { items }))
}

fn decide_error(error: access::DecideError) -> ApiError {
    match error {
        access::DecideError::Missing => ApiError::not_found("That proposal was not found."),
        access::DecideError::Expired => {
            ApiError::gone("That proposal expired before it was decided.")
        }
        access::DecideError::Conflict => ApiError::conflict("That proposal was already decided."),
        access::DecideError::Unavailable => ApiError::unavailable(
            "The proposal queue could not be read or saved, so nothing was decided. Try again.",
        ),
    }
}

async fn confirm_proposal(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    browser_only(&principal)?;
    same_origin_guard(&headers)?;
    let _write = state.docker_writes.write().await;
    let username = match &principal {
        Principal::Browser { username } => username.clone(),
        Principal::Agent { .. } => String::new(),
    };
    let proposal = access::decide_proposal(
        &state.data_dir,
        &id,
        access::ProposalStatus::Confirmed,
        &username,
        access::now(),
        None,
    )
    .map_err(decide_error)?;
    match execute_proposal(&state, &proposal).await {
        Ok(()) => {
            if access::finish_proposal(
                &state.data_dir,
                &proposal.id,
                access::ProposalStatus::Applied,
                None,
            )
            .is_err()
            {
                return Err(ApiError::unavailable(
                    "The action ran, but the proposal queue could not be updated. Check the container state before doing anything else.",
                ));
            }
            Ok(Json(serde_json::json!({ "status": "applied" })))
        }
        Err(error) => {
            if access::finish_proposal(
                &state.data_dir,
                &proposal.id,
                access::ProposalStatus::Failed,
                Some(error.message.clone()),
            )
            .is_err()
            {
                return Err(ApiError::unavailable(
                    "The action failed and the proposal queue could not be updated. Check the container state before doing anything else.",
                ));
            }
            Err(error)
        }
    }
}

async fn reject_proposal(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    browser_only(&principal)?;
    same_origin_guard(&headers)?;
    let username = match &principal {
        Principal::Browser { username } => username.clone(),
        Principal::Agent { .. } => String::new(),
    };
    let proposal = access::decide_proposal(
        &state.data_dir,
        &id,
        access::ProposalStatus::Rejected,
        &username,
        access::now(),
        None,
    )
    .map_err(decide_error)?;
    drop(proposal);
    Ok(StatusCode::NO_CONTENT)
}

fn proposal_target(proposal: &access::Proposal) -> String {
    proposal
        .container_id
        .as_deref()
        .or(proposal.project.as_deref())
        .or(proposal.container_name.as_deref())
        .map(audit::identifier)
        .unwrap_or_else(|| proposal.id.clone())
}

async fn propose(
    state: &AppState,
    principal: &Principal,
    request: access::ProposalRequest,
) -> Result<Response, ApiError> {
    if !principal.is_agent() {
        return Err(ApiError::forbidden(
            "Only the agent credential creates proposals.",
        ));
    }
    let issuer = match principal {
        Principal::Agent { credential_id } => {
            access::ensure_can_propose(&state.data_dir, credential_id)
                .map_err(ApiError::forbidden)?;
            Some(credential_id.as_str())
        }
        Principal::Browser { .. } => None,
    };
    let proposal = access::create_proposal(&state.data_dir, request, issuer, access::now())
        .map_err(ApiError::unavailable)?;
    let write = AgentWrite {
        mode: ExecutionMode::Proposal,
        outcome: Outcome::Queued,
        target: proposal_target(&proposal),
    };
    Ok((StatusCode::ACCEPTED, Extension(write), Json(proposal)).into_response())
}

/// Re-run every check against live state, then (and only then) act. An agent
/// proposal is a request, not an authorization.
async fn execute_proposal(state: &AppState, proposal: &access::Proposal) -> Result<(), ApiError> {
    let endpoint = require_docker(state, &proposal.endpoint_id)?;
    let container_id = proposal.container_id.clone().unwrap_or_default();
    match proposal.action.as_str() {
        "start" | "stop" | "restart" => {
            let container_id = docker::object_ref(&container_id)?.to_string();
            let live = docker::live_access(&container_id).await?;
            let value = access_for(state, &endpoint.id, &container_id, &live).await;
            require_access_operate(&value)?;
            match proposal.action.as_str() {
                "start" => docker::start_container(&container_id).await,
                "stop" => docker::stop_container(&container_id).await,
                _ => docker::restart_container(&container_id).await,
            }
        }
        "run" => {
            let body: RunBody = serde_json::from_value(proposal.payload.clone())
                .map_err(|_| ApiError::validation("The proposed container is not valid."))?;
            let created = apply_run(state, body).await?;
            access::remember_policy(
                &state.data_dir,
                access::PolicyEntry {
                    container_id: created.id,
                    endpoint_id: endpoint.id.clone(),
                    container_name: created.name,
                    state: access::State::Locked,
                    updated_at: access::now(),
                    updated_by: "agent".to_string(),
                },
            )
            .map_err(ApiError::daemon)
        }
        "settings" => {
            let body: ContainerSettingsBody = serde_json::from_value(proposal.payload.clone())
                .map_err(|_| ApiError::validation("The proposed settings are not valid."))?;
            let container_id = docker::object_ref(&container_id)?.to_string();
            let live = docker::live_access(&container_id).await?;
            let value = access_for(state, &endpoint.id, &container_id, &live).await;
            require_access_operate(&value)?;
            docker::update_container_settings(
                &container_id,
                Some(&body.name),
                Some(&body.restart_policy),
                body.restart_maximum_retry_count,
            )
            .await?;
            access::rename_policy(
                &state.data_dir,
                &endpoint.id,
                &container_id,
                &live.name,
                &body.name,
            );
            Ok(())
        }
        "duplicate" => {
            let body: DuplicateBody = serde_json::from_value(proposal.payload.clone())
                .map_err(|_| ApiError::validation("The proposed duplicate is not valid."))?;
            let source = docker::object_ref(&container_id)?.to_string();
            let live = docker::live_access(&source).await?;
            let value = access_for(state, &endpoint.id, &source, &live).await;
            require_access_operate(&value)?;
            let reachable = reachable_map(state, &endpoint.id).await;
            // The proposal keeps no values, so the live source is the authority
            // for what the copy inherits and for the refusal set.
            let source_config = docker::container_config(&source).await?;
            let mutation = access::Mutation::from_edits(
                &source_config.env,
                &source_config.labels,
                &source_config.mounts,
            );
            refusal_for(state, &mutation, &reachable)?;
            let name = docker::checked_container_name(&body.name)?;
            let edits = docker::ContainerEdits {
                image: body.image.clone(),
                command: body.command.clone(),
                entrypoint: body.entrypoint.clone(),
                env: None,
                labels: None,
                ports: body.ports.clone(),
                mounts: None,
                restart: body.restart_policy.clone(),
            };
            if body.repull {
                let image = docker::image_for_edits(&source, &edits).await?;
                docker::pull_image(&image).await?;
            }
            let created = docker::duplicate_or_replace(&source, &name, &edits).await?;
            if live.name.eq_ignore_ascii_case(&created.name) {
                access::forget_policy(&state.data_dir, &endpoint.id, &source, &live.name);
            }
            Ok(())
        }
        "recreate" => {
            let source = docker::object_ref(&container_id)?.to_string();
            let live = docker::live_access(&source).await?;
            let value = access_for(state, &endpoint.id, &source, &live).await;
            require_access_operate(&value)?;
            docker::recreate_container(&source, None).await?;
            access::forget_policy(&state.data_dir, &endpoint.id, &source, &live.name);
            Ok(())
        }
        "stack-create" => {
            let body: StackBody = serde_json::from_value(proposal.payload.clone())
                .map_err(|_| ApiError::validation("The proposed stack is not valid."))?;
            let reachable = reachable_map(state, &endpoint.id).await;
            let mutation = access::mutation_from_compose(&body.compose);
            refusal_for(state, &mutation, &reachable)?;
            apply_stack_create(state, &endpoint, body).await
        }
        "stack-update" => {
            let body: StackBody = serde_json::from_value(proposal.payload.clone())
                .map_err(|_| ApiError::validation("The proposed stack is not valid."))?;
            let project = proposal
                .project
                .clone()
                .unwrap_or_else(|| body.project.clone());
            require_stack_operate(state, &endpoint.id, &project).await?;
            let reachable = reachable_map(state, &endpoint.id).await;
            let mutation = access::mutation_from_compose(&body.compose);
            refusal_for(state, &mutation, &reachable)?;
            apply_stack_update(state, &endpoint, project, body).await
        }
        "stack-delete" => {
            let project = proposal.project.as_deref().unwrap_or_default();
            stacks::validate_project_name(project)?;
            let _apply = state.stack_apply.lock(&endpoint.id, project).await;
            require_stack_operate(state, &endpoint.id, project).await?;
            apply_stack_delete(state, &endpoint, project).await
        }
        "stack-start" | "stack-stop" | "stack-restart" => {
            let project = proposal.project.clone().unwrap_or_default();
            stacks::validate_project_name(&project)?;
            require_stack_operate(state, &endpoint.id, &project).await?;
            let action = proposal.action.trim_start_matches("stack-");
            let repull = proposal
                .payload
                .get("repull")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            apply_stack_lifecycle(state, &endpoint, &project, action, repull).await
        }
        _ => Err(ApiError::validation("Unknown proposal action.")),
    }
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "docker": docker::describe(),
        "kubernetes": k8s::describe().await,
    }))
}

async fn login(
    State(state): State<AppState>,
    body: Result<Json<LoginBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let body = take_json(body)?;
    let actor = body.username.trim().to_string();
    if actor.is_empty() {
        audit_login(&state, "unknown", Outcome::Failure);
        return Err(ApiError::validation("Enter a username."));
    }
    if body.password.is_empty() {
        audit_login(&state, &actor, Outcome::Failure);
        return Err(ApiError::validation("Enter a password."));
    }
    let password_ok = auth::verify_password(&body.password, &state.auth.password_hash);
    let username_ok = actor == state.auth.username;
    if !password_ok || !username_ok {
        audit_login(&state, &actor, Outcome::Failure);
        return Err(ApiError::unauthorized("Those credentials were rejected."));
    }
    let token = auth::issue_token(&state.auth).map_err(ApiError::validation)?;
    audit_login(&state, &actor, Outcome::Success);
    Ok(session_response(
        state.auth.username.clone(),
        auth::set_cookie(&token),
        StatusCode::OK,
    ))
}

async fn session(State(state): State<AppState>) -> Json<SessionOut> {
    Json(SessionOut {
        username: state.auth.username.clone(),
    })
}

async fn logout() -> Response {
    session_response(String::new(), auth::clear_cookie(), StatusCode::NO_CONTENT)
}

fn session_response(username: String, cookie: String, status: StatusCode) -> Response {
    let mut response = if status == StatusCode::NO_CONTENT {
        status.into_response()
    } else {
        (status, Json(SessionOut { username })).into_response()
    };
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

async fn contexts() -> Result<Json<Items<NameOut>>, ApiError> {
    let names = k8s::context_names().map_err(ApiError::cluster)?;
    Ok(Json(Items {
        items: names.into_iter().map(|name| NameOut { name }).collect(),
    }))
}

async fn list_endpoints(State(state): State<AppState>) -> Json<Items<EndpointOut>> {
    let endpoints = lock(&state).list();
    let docker_up = if endpoints.iter().any(|endpoint| endpoint.kind == "docker") {
        docker::engine_up().await
    } else {
        false
    };
    Json(Items {
        items: endpoints
            .into_iter()
            .map(|endpoint| endpoint_out(endpoint, docker_up))
            .collect(),
    })
}

async fn create_endpoint(
    State(state): State<AppState>,
    body: Result<Json<CreateEndpointBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let body = take_json(body)?;
    let name = body.name.trim();
    if name.is_empty() {
        return Err(ApiError::validation("Enter an endpoint name."));
    }
    docker::object_ref(name)?;
    let kind = body.kind.trim();
    let context = match kind {
        "docker" => None,
        "kubernetes" => {
            let context = body.context.unwrap_or_default();
            let context = context.trim();
            if context.is_empty() {
                return Err(ApiError::validation("Choose a Kubernetes context."));
            }
            let known = k8s::context_names().map_err(ApiError::cluster)?;
            if !known.iter().any(|name| name == context) {
                return Err(ApiError::validation(
                    "That Kubernetes context is not visible to the server.",
                ));
            }
            Some(context.to_string())
        }
        _ => return Err(ApiError::validation("Kind must be docker or kubernetes.")),
    };
    let endpoint = Endpoint {
        id: store::new_id(),
        name: name.to_string(),
        kind: kind.to_string(),
        context,
    };
    {
        let mut guard = lock(&state);
        match guard.insert(endpoint.clone()) {
            Ok(()) => {}
            Err(message) if message.contains("already exists") => {
                return Err(ApiError::conflict(message));
            }
            Err(message) => return Err(ApiError::daemon(message)),
        }
    }
    let docker_up = endpoint.kind == "docker" && docker::engine_up().await;
    Ok((StatusCode::CREATED, Json(endpoint_out(endpoint, docker_up))).into_response())
}

async fn delete_endpoint(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let removed = lock(&state).remove(&id).map_err(ApiError::daemon)?;
    if !removed {
        return Err(ApiError::not_found("Endpoint was not found."));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn overview(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<docker::Overview>, ApiError> {
    let endpoint = load_endpoint(&state, &id)?;
    if endpoint.kind == "kubernetes" {
        return Err(ApiError::cluster(
            "Kubernetes control is not in this build.",
        ));
    }
    require_docker_kind(&endpoint)?;
    Ok(Json(docker::overview().await?))
}

async fn list_containers(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    Query(query): Query<ListQuery>,
) -> Result<Json<ListPage<docker::ContainerOut>>, ApiError> {
    let endpoint = require_docker(&state, &id)?;
    let items = docker::list_containers(
        query.q.as_deref().unwrap_or(""),
        query.state.as_deref().unwrap_or(""),
    )
    .await?;
    let mut page = page_of(items, &query)?;
    let labels = access_labels(&state, &endpoint.id, &page.items).await;
    for (item, mut label) in page.items.iter_mut().zip(labels) {
        if principal.is_agent() {
            if let Some(value) = &mut label {
                value.mount = None;
                value.reason.clear();
                if let Some(credential_id) = principal.agent_id() {
                    if let Some(credential) = access::active_tier(&state.data_dir, credential_id) {
                        let resource = match value.state.as_str() {
                            "read" => access::State::Read,
                            "operate" => access::State::Operate,
                            "immediate" => access::State::Immediate,
                            _ => access::State::Locked,
                        };
                        value.credential = Some(credential.as_str().to_string());
                        value.lifecycle =
                            Some(access::lifecycle_decision(credential, resource).to_string());
                        value.limit = Some(
                            access::lifecycle_limit(credential, resource, value.forced_locked)
                                .to_string(),
                        );
                    }
                }
            }
        }
        item.ai_access = label;
    }
    Ok(Json(page))
}

async fn list_stacks(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    Query(query): Query<ListQuery>,
) -> Result<Json<ListPage<StackView>>, ApiError> {
    let endpoint = require_docker(&state, &id)?;
    let live = docker::list_stacks(query.q.as_deref().unwrap_or("")).await?;
    let q = query.q.as_deref().unwrap_or("").trim().to_ascii_lowercase();
    // The store lock is taken and released inside this helper so it never
    // lives across an await (a MutexGuard is not Send).
    let mut items = stack_views(&state, &endpoint.id, live, &q);
    if principal.is_agent() {
        // Locked means no stack content at all, not even a list row.
        let policy = access::load_stack_policy(&state.data_dir);
        let mut allowed = Vec::with_capacity(items.len());
        for stack in items {
            let value = stack_access_for(
                &state,
                &policy,
                &endpoint.id,
                &stack.project,
                &stack.containers,
            )
            .await?;
            if value.state.allows_read() {
                let mut stack = stack;
                stack.ai_access = Some(agent_access_label(&state, &principal, &value));
                allowed.push(stack);
            }
        }
        items = allowed;
    }
    Ok(Json(page_of(items, &query)?))
}

fn stack_views(
    state: &AppState,
    endpoint_id: &str,
    live: Vec<docker::StackOut>,
    q: &str,
) -> Vec<StackView> {
    let guard = lock(state);
    let managed = guard.stack_projects(endpoint_id);
    let mut items: Vec<StackView> = live
        .into_iter()
        .map(|stack| {
            let has_file = guard.stack_file(endpoint_id, &stack.project).is_some();
            let is_managed = guard.stack_exists(endpoint_id, &stack.project);
            StackView {
                project: stack.project,
                origin: if is_managed { "managed" } else { "discovered" },
                has_file,
                running: stack.running,
                total: stack.total,
                state: stack.state,
                containers: stack.containers,
                container_details: Vec::new(),
                compose: None,
                env: None,
                ai_access: None,
            }
        })
        .collect();
    for project in managed {
        if !items.iter().any(|stack| stack.project == project) {
            let compose = guard.stack_file(endpoint_id, &project);
            items.push(StackView {
                project,
                origin: "managed",
                has_file: compose.is_some(),
                running: 0,
                total: 0,
                state: "Stopped",
                containers: Vec::new(),
                container_details: Vec::new(),
                compose: None,
                env: None,
                ai_access: None,
            });
        }
    }
    drop(guard);
    items.retain(|stack| q.is_empty() || stack.project.to_ascii_lowercase().contains(q));
    items.sort_by(|a, b| a.project.cmp(&b.project));
    items
}

async fn create_stack(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<StackBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let body = take_json(body)?;
    let endpoint = require_docker(&state, &id)?;
    if principal.is_agent() {
        let reachable = reachable_map(&state, &endpoint.id).await;
        let mutation = access::mutation_from_compose(&body.compose);
        refusal_for(&state, &mutation, &reachable)?;
        return propose(
            &state,
            &principal,
            access::ProposalRequest {
                action: "stack-create".into(),
                endpoint_id: endpoint.id,
                container_id: None,
                container_name: None,
                project: Some(body.project.clone()),
                payload: serde_json::to_value(&body).unwrap_or_default(),
            },
        )
        .await;
    }
    same_origin_guard(&headers)?;
    let project = body.project.clone();
    apply_stack_create(&state, &endpoint, body).await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "project": project })),
    )
        .into_response())
}

fn stack_env_for_apply(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let staged = stacks::staged_env_file(dir);
    if staged.is_file() {
        return Some(staged);
    }
    let committed = stacks::committed_env_file(dir);
    committed.is_file().then_some(committed)
}

fn stage_stack_env_from_body(
    state: &AppState,
    endpoint_id: &str,
    project: &str,
    env: &[docker::EnvOut],
) -> Result<(), ApiError> {
    stacks::validate_stack_env(env)?;
    let text = stacks::format_stack_env(env);
    lock(state)
        .stage_stack_env(endpoint_id, project, &text)
        .map_err(ApiError::daemon)
}

async fn apply_stack_create(
    state: &AppState,
    endpoint: &Endpoint,
    body: StackBody,
) -> Result<(), ApiError> {
    stacks::validate_project_name(&body.project)?;
    stacks::validate_compose(&body.compose)?;
    let _apply = state.stack_apply.lock(&endpoint.id, &body.project).await;
    let managed_exists = lock(state).stack_exists(&endpoint.id, &body.project);
    let live_exists = docker::list_stacks("")
        .await?
        .iter()
        .any(|stack| stack.project == body.project);
    if managed_exists || live_exists {
        return Err(ApiError::conflict(format!(
            "A stack named {} already exists.",
            body.project
        )));
    }
    // The project name may have been used by a now-removed external stack.
    access::forget_stack_policy(&state.data_dir, &endpoint.id, &body.project);
    let dir = lock(state)
        .create_stack_dir(&endpoint.id, &body.project)
        .map_err(ApiError::daemon)?;
    lock(state)
        .stage_stack_file(&endpoint.id, &body.project, &body.compose)
        .map_err(ApiError::daemon)?;
    stage_stack_env_from_body(
        state,
        &endpoint.id,
        &body.project,
        body.env.as_deref().unwrap_or_default(),
    )?;
    let candidate = dir.join("compose.yaml.new");
    let env_file = stack_env_for_apply(&dir);
    if let Err(error) =
        stacks::up(&body.project, &dir, &candidate, env_file.as_deref(), false).await
    {
        lock(state).keep_failed_create(&endpoint.id, &body.project, &error.message);
        return Err(error);
    }
    lock(state)
        .commit_stack_file(&endpoint.id, &body.project, true)
        .map_err(ApiError::deploy)?;
    Ok(())
}

async fn get_stack(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, project)): Path<(String, String)>,
) -> Result<Json<StackView>, ApiError> {
    let endpoint = require_docker(&state, &id)?;
    stacks::validate_project_name(&project)?;
    let mut live = docker::list_stacks("").await?;
    let stack = live
        .iter()
        .position(|stack| stack.project == project)
        .map(|index| live.remove(index));
    let (compose, stack_env, is_managed) = {
        let guard = lock(&state);
        (
            guard.stack_file(&endpoint.id, &project),
            guard.stack_env_file(&endpoint.id, &project),
            guard.stack_exists(&endpoint.id, &project),
        )
    };
    let stored_env = stack_env
        .as_deref()
        .map(stacks::parse_stack_env)
        .filter(|entries| !entries.is_empty());
    let exists = is_managed;
    if stack.is_none() && !exists {
        return Err(ApiError::not_found(format!("{project} was not found.")));
    }
    if principal.is_agent() {
        require_stack_read(&state, &endpoint.id, &project).await?;
    }
    let mut view = if let Some(stack) = stack {
        let ids: std::collections::HashSet<String> = stack
            .containers
            .iter()
            .map(|container| container.id.clone())
            .collect();
        let container_details = docker::list_containers("", "")
            .await?
            .into_iter()
            .filter(|container| ids.contains(&container.id))
            .collect();
        StackView {
            project: stack.project,
            origin: if is_managed { "managed" } else { "discovered" },
            has_file: compose.is_some(),
            running: stack.running,
            total: stack.total,
            state: stack.state,
            containers: stack.containers,
            container_details,
            compose,
            env: stored_env.clone(),
            ai_access: None,
        }
    } else {
        StackView {
            project,
            origin: "managed",
            has_file: compose.is_some(),
            running: 0,
            total: 0,
            state: "Stopped",
            containers: Vec::new(),
            container_details: Vec::new(),
            compose,
            env: stored_env,
            ai_access: None,
        }
    };
    if principal.is_agent() {
        if let Some(compose) = view.compose.take() {
            view.compose = Some(access::redact_compose(&compose));
        }
        if let Some(env) = view.env.as_mut() {
            for entry in env {
                entry.value.clear();
            }
        }
        let value = stack_access(&state, &endpoint.id, &view.project).await?;
        view.ai_access = Some(agent_access_label(&state, &principal, &value));
    }
    Ok(Json(view))
}

async fn update_stack(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, project)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<StackBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let endpoint = require_docker(&state, &id)?;
    let body = take_json(body)?;
    if principal.is_agent() {
        stacks::validate_project_name(&project)?;
        stacks::validate_compose(&body.compose)?;
        if body.project != project {
            return Err(ApiError::validation("The stack name cannot be changed."));
        }
        require_stack_operate(&state, &endpoint.id, &project).await?;
        let reachable = reachable_map(&state, &endpoint.id).await;
        let mutation = access::mutation_from_compose(&body.compose);
        refusal_for(&state, &mutation, &reachable)?;
        return propose(
            &state,
            &principal,
            access::ProposalRequest {
                action: "stack-update".into(),
                endpoint_id: endpoint.id,
                container_id: None,
                container_name: None,
                project: Some(project),
                payload: serde_json::to_value(&body).unwrap_or_default(),
            },
        )
        .await;
    }
    same_origin_guard(&headers)?;
    apply_stack_update(&state, &endpoint, project, body).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn update_compose_up(
    project: &str,
    dir: &std::path::Path,
    candidate: &std::path::Path,
    env_file: Option<&std::path::Path>,
    repull: bool,
    apply_changes: bool,
) -> Result<(), ApiError> {
    if repull {
        stacks::pull(project, dir, candidate, env_file).await?;
    }
    stacks::up_without_pull(project, dir, candidate, env_file, apply_changes).await
}

fn same_compose_definition(stored: &str, candidate: &str) -> bool {
    match (
        serde_yaml::from_str::<serde_yaml::Value>(stored),
        serde_yaml::from_str::<serde_yaml::Value>(candidate),
    ) {
        (Ok(stored), Ok(candidate)) => stored == candidate,
        _ => false,
    }
}

fn same_stack_env(stored: Option<&str>, candidate: Option<&[docker::EnvOut]>) -> bool {
    let Some(candidate) = candidate else {
        return true;
    };
    let stored_entries = stored.map(stacks::parse_stack_env).unwrap_or_default();
    let candidate_entries = candidate
        .iter()
        .filter(|entry| !entry.key.trim().is_empty())
        .cloned()
        .collect::<Vec<_>>();
    stored_entries == candidate_entries
}

fn unchanged_stack_definition(
    stored_compose: &str,
    stored_env: Option<&str>,
    body: &StackBody,
) -> bool {
    same_compose_definition(stored_compose, &body.compose)
        && same_stack_env(stored_env, body.env.as_deref())
}

fn stack_env_for_update(
    state: &AppState,
    endpoint_id: &str,
    dir: &std::path::Path,
    body: &StackBody,
) -> Result<Option<std::path::PathBuf>, ApiError> {
    if let Some(env) = &body.env {
        stage_stack_env_from_body(state, endpoint_id, &body.project, env)?;
    } else {
        // A Compose-only proposal must use the current file even if an earlier
        // interrupted edit left a staged environment alongside it.
        let current = stacks::committed_env_file(dir);
        if current.is_file() {
            return Ok(Some(current));
        }
    }
    Ok(stack_env_for_apply(dir))
}

async fn apply_stack_update(
    state: &AppState,
    endpoint: &Endpoint,
    project: String,
    body: StackBody,
) -> Result<(), ApiError> {
    stacks::validate_project_name(&project)?;
    stacks::validate_compose(&body.compose)?;
    if body.project != project {
        return Err(ApiError::validation("The stack name cannot be changed."));
    }
    let _apply = state.stack_apply.lock(&endpoint.id, &project).await;
    let (managed_exists, stored_compose, stored_env) = {
        let guard = lock(state);
        (
            guard.stack_exists(&endpoint.id, &project),
            guard.stack_file(&endpoint.id, &project),
            guard.stack_env_file(&endpoint.id, &project),
        )
    };
    let has_file = stored_compose.is_some();
    if !has_file {
        let live_exists = docker::list_stacks("")
            .await?
            .iter()
            .any(|stack| stack.project == project);
        if !managed_exists && !live_exists {
            return Err(ApiError::not_found(format!("{project} was not found.")));
        }
        let dir = lock(state)
            .create_stack_dir(&endpoint.id, &project)
            .map_err(ApiError::daemon)?;
        lock(state)
            .stage_stack_file(&endpoint.id, &project, &body.compose)
            .map_err(ApiError::daemon)?;
        let env_file = stack_env_for_update(state, &endpoint.id, &dir, &body)?;
        let candidate = dir.join("compose.yaml.new");
        if let Err(error) = update_compose_up(
            &project,
            &dir,
            &candidate,
            env_file.as_deref(),
            body.repull,
            false,
        )
        .await
        {
            lock(state).keep_failed_create(&endpoint.id, &project, &error.message);
            return Err(error);
        }
        lock(state)
            .commit_stack_file(&endpoint.id, &project, body.env.is_some())
            .map_err(ApiError::deploy)?;
        return Ok(());
    }
    if let Some(stored_compose) = stored_compose.as_deref() {
        if unchanged_stack_definition(stored_compose, stored_env.as_deref(), &body) {
            return Err(ApiError::validation("The stack definition is unchanged."));
        }
    }
    let dir = lock(state)
        .create_stack_dir(&endpoint.id, &project)
        .map_err(ApiError::daemon)?;
    lock(state)
        .stage_stack_file(&endpoint.id, &project, &body.compose)
        .map_err(ApiError::daemon)?;
    let env_file = stack_env_for_update(state, &endpoint.id, &dir, &body)?;
    let candidate = dir.join("compose.yaml.new");
    let apply_result = match update_compose_up(
        &project,
        &dir,
        &candidate,
        env_file.as_deref(),
        body.repull,
        true,
    )
    .await
    {
        Err(error) => Err(error),
        Ok(()) => {
            confirm_update_stayed_up(&project, &dir, &candidate, env_file.as_deref()).await
        }
    };
    if let Err(error) = lock(state).commit_stack_file(&endpoint.id, &project, body.env.is_some()) {
        return Err(ApiError::deploy(error));
    }
    if let Err(error) = apply_result {
        let message = format!("{} The Compose file was saved.", error.message);
        lock(state).record_stack_error(&endpoint.id, &project, &message);
        return Err(ApiError::deploy(message));
    }
    Ok(())
}

const UPDATE_CONFIRM_SETTLE: Duration = Duration::from_secs(1);
const UPDATE_CONFIRM_GRACE: Duration = Duration::from_secs(15);
const UPDATE_CONFIRM_POLL: Duration = Duration::from_millis(500);
const UPDATE_CONFIRM_CLEAN_READS: usize = 3;

async fn update_failure_status(
    project: &str,
    dir: &std::path::Path,
    candidate: &std::path::Path,
    env_file: Option<&std::path::Path>,
) -> Result<Option<String>, String> {
    match stacks::compose_ps(project, dir, candidate, env_file).await {
        Ok(output) => match stacks::services_that_did_not_stay_up(&output) {
            Ok(failed) if failed.is_empty() => Ok(None),
            Ok(failed) => Ok(Some(format!(
                "Compose finished, but {}.",
                failed.join("; ")
            ))),
            Err(()) => Err("Could not read Compose status.".to_string()),
        },
        Err(error) => Err(error.message),
    }
}

async fn wait_for_update_to_stay_up<F, Fut>(
    mut probe: F,
    settle: Duration,
    grace: Duration,
    poll: Duration,
) -> Result<(), String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Option<String>, String>>,
{
    tokio::time::sleep(settle).await;
    let deadline = tokio::time::Instant::now() + grace;
    let mut clean_reads = 0;
    let mut last_reason = None;
    loop {
        match probe().await {
            Ok(None) => {
                clean_reads += 1;
                if clean_reads >= UPDATE_CONFIRM_CLEAN_READS {
                    return Ok(());
                }
            }
            Ok(Some(reason)) => {
                clean_reads = 0;
                last_reason = Some(reason);
            }
            Err(reason) => {
                clean_reads = 0;
                last_reason = Some(reason);
            }
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(
                last_reason.unwrap_or_else(|| "Could not read Compose status.".to_string()),
            );
        }
        tokio::time::sleep(poll.min(deadline.duration_since(now))).await;
    }
}

/// `up --detach` can return success after replacing containers that then exit.
/// Surface that as an update error; the caller still commits the edited file.
async fn confirm_update_stayed_up(
    project: &str,
    dir: &std::path::Path,
    candidate: &std::path::Path,
    env_file: Option<&std::path::Path>,
) -> Result<(), ApiError> {
    wait_for_update_to_stay_up(
        || update_failure_status(project, dir, candidate, env_file),
        UPDATE_CONFIRM_SETTLE,
        UPDATE_CONFIRM_GRACE,
        UPDATE_CONFIRM_POLL,
    )
    .await
    .map_err(ApiError::deploy)
}

async fn stack_compose_lifecycle(
    state: &AppState,
    endpoint: &Endpoint,
    project: &str,
    action: &str,
    repull: bool,
) -> Result<(), ApiError> {
    stacks::validate_project_name(project)?;
    let _apply = state.stack_apply.lock(&endpoint.id, project).await;
    run_compose_lifecycle(state, endpoint, project, action, repull).await
}

// The caller holds the project lock through validation and execution.
async fn run_compose_lifecycle(
    state: &AppState,
    endpoint: &Endpoint,
    project: &str,
    action: &str,
    repull: bool,
) -> Result<(), ApiError> {
    let has_file = lock(state).stack_file(&endpoint.id, project).is_some();
    if !has_file {
        return Err(ApiError::validation(
            "Pisces does not have a Compose file for this stack, so Compose cannot run the whole stack. Restart the containers instead.",
        ));
    }
    let dir = lock(state)
        .create_stack_dir(&endpoint.id, project)
        .map_err(ApiError::daemon)?;
    let compose_file = dir.join("compose.yaml");
    // Lifecycle runs the committed compose.yaml, so interpolation reads the
    // committed stack.env as well; without it Compose cannot resolve required
    // variables the user already set.
    let committed_env = stacks::committed_env_file(&dir);
    let env_file = committed_env.is_file().then_some(committed_env);
    match action {
        "start" => stacks::start(project, &dir, &compose_file, env_file.as_deref()).await,
        "stop" => stacks::stop(project, &dir, &compose_file, env_file.as_deref()).await,
        "restart" => {
            stacks::restart(project, &dir, &compose_file, env_file.as_deref(), repull).await
        }
        _ => Err(ApiError::validation("Unknown stack action.")),
    }
}

/// Confirmation of a stack lifecycle proposal mirrors the console: a stored
/// Compose file drives the whole project, while a discovered stack acts on the
/// containers currently labelled with that project.
async fn apply_stack_lifecycle(
    state: &AppState,
    endpoint: &Endpoint,
    project: &str,
    action: &str,
    repull: bool,
) -> Result<(), ApiError> {
    if lock(state).stack_file(&endpoint.id, project).is_some() {
        return stack_compose_lifecycle(state, endpoint, project, action, repull).await;
    }
    let stack = docker::list_stacks("")
        .await?
        .into_iter()
        .find(|stack| stack.project == project)
        .ok_or_else(|| ApiError::not_found(format!("{project} was not found.")))?;
    let up = |state: &str| matches!(state, "running" | "restarting");
    let targets: Vec<_> = stack
        .containers
        .into_iter()
        .filter(|container| match action {
            "start" => !up(&container.state),
            "stop" => up(&container.state),
            _ => true,
        })
        .collect();
    for container in targets {
        match action {
            "start" => docker::start_container(&container.id).await?,
            "stop" => docker::stop_container(&container.id).await?,
            "restart" => docker::restart_container(&container.id).await?,
            _ => return Err(ApiError::validation("Unknown stack action.")),
        }
    }
    Ok(())
}

async fn stack_start(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, project)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    stack_action_route(&state, &principal, &id, &project, "start", false, &headers).await
}

async fn stack_stop(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, project)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    stack_action_route(&state, &principal, &id, &project, "stop", false, &headers).await
}

async fn stack_restart(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, project)): Path<(String, String)>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    // An omitted body means ordinary restart. Invalid JSON or a misspelled
    // repull option must never silently become an Immediate operation.
    let repull = if body.is_empty() {
        false
    } else {
        serde_json::from_slice::<StackRepullBody>(&body)
            .map_err(|_| ApiError::validation("The restart options are not valid."))?
            .repull
    };
    stack_action_route(
        &state, &principal, &id, &project, "restart", repull, &headers,
    )
    .await
}

async fn stack_action_route(
    state: &AppState,
    principal: &Principal,
    endpoint_id: &str,
    project: &str,
    action: &str,
    repull: bool,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let endpoint = require_docker(state, endpoint_id)?;
    stacks::validate_project_name(project)?;
    if let Principal::Agent { credential_id } = principal {
        let members = stack_members(project)
            .await
            .map_err(|_| unverified_target())?;
        if members.is_empty() && !lock(state).stack_exists(&endpoint.id, project) {
            return Err(unverified_target());
        }
        let policy = access::load_stack_policy(&state.data_dir);
        let value = stack_access_for(state, &policy, &endpoint.id, project, &members)
            .await
            .map_err(|_| unverified_target())?;
        require_stack_access_operate(&value)?;
        if !members.is_empty()
            && immediate::eligible(state, credential_id, value.state, action, repull)?
        {
            return immediate::stack(
                state,
                credential_id,
                &endpoint,
                project,
                action,
                &member_ids(&members),
            )
            .await;
        }
        return propose(
            state,
            principal,
            access::ProposalRequest {
                action: format!("stack-{action}"),
                endpoint_id: endpoint.id,
                container_id: None,
                container_name: None,
                project: Some(project.to_string()),
                payload: serde_json::json!({ "action": action, "repull": repull }),
            },
        )
        .await;
    }
    same_origin_guard(headers)?;
    stack_compose_lifecycle(state, &endpoint, project, action, repull).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn delete_stack(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, project)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let endpoint = require_docker(&state, &id)?;
    stacks::validate_project_name(&project)?;
    if principal.is_agent() {
        require_stack_operate(&state, &endpoint.id, &project).await?;
        return propose(
            &state,
            &principal,
            access::ProposalRequest {
                action: "stack-delete".into(),
                endpoint_id: endpoint.id,
                container_id: None,
                container_name: None,
                project: Some(project),
                payload: serde_json::json!({ "action": "delete" }),
            },
        )
        .await;
    }
    let _apply = state.stack_apply.lock(&endpoint.id, &project).await;
    apply_stack_delete(&state, &endpoint, &project).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Both callers hold the project lock, including during the proposal's policy recheck.
async fn apply_stack_delete(
    state: &AppState,
    endpoint: &Endpoint,
    project: &str,
) -> Result<(), ApiError> {
    let managed = lock(state).stack_exists(&endpoint.id, project);
    if managed && lock(state).stack_file(&endpoint.id, project).is_some() {
        let dir = lock(state)
            .create_stack_dir(&endpoint.id, project)
            .map_err(ApiError::daemon)?;
        let env_file = stack_env_for_apply(&dir);
        stacks::down(
            project,
            &dir,
            &dir.join("compose.yaml"),
            env_file.as_deref(),
        )
        .await?;
    } else if let Some(stack) = docker::list_stacks("")
        .await?
        .into_iter()
        .find(|stack| stack.project == project)
    {
        for container in stack.containers {
            docker::remove_container(&container.id).await?;
        }
    } else if !managed {
        return Err(ApiError::not_found(format!("{project} was not found.")));
    }
    if managed {
        lock(state)
            .remove_stack(&endpoint.id, project)
            .map_err(ApiError::daemon)?;
    }
    access::forget_stack_policy(&state.data_dir, &endpoint.id, project);
    Ok(())
}

/// The agent never receives environment values, label values or mount sources,
/// whatever state it holds: Operate adds proposals, not a view of secrets.
fn redact_detail_for_agent(principal: &Principal, detail: &mut docker::ContainerDetail) {
    if principal.is_agent() {
        access::redact_detail(detail);
    }
}

fn redact_config_for_agent(principal: &Principal, config: &mut docker::ContainerConfigOut) {
    if principal.is_agent() {
        access::redact_config(config);
    }
}

/// A volume mountpoint is a host filesystem path, so the agent does not see it.
fn redact_volumes_for_agent(principal: &Principal, items: &mut [docker::VolumeOut]) {
    if principal.is_agent() {
        for item in items {
            item.mountpoint.clear();
        }
    }
}

async fn container_detail(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, container_id)): Path<(String, String)>,
) -> Result<Json<docker::ContainerDetail>, ApiError> {
    let endpoint = require_docker(&state, &id)?;
    let container_id = docker::object_ref(&container_id)?;
    let mut detail = docker::inspect_container(container_id).await?;
    if principal.is_agent() {
        let value = container_access(&state, &endpoint.id, container_id).await?;
        require_access_read(&value)?;
        detail.ai_access = Some(agent_access_label(&state, &principal, &value));
    }
    redact_detail_for_agent(&principal, &mut detail);
    Ok(Json(detail))
}

async fn container_files(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, container_id)): Path<(String, String)>,
    Query(query): Query<FilesQuery>,
) -> Result<Json<docker::FileListOut>, ApiError> {
    let endpoint = require_docker(&state, &id)?;
    let container_id = docker::object_ref(&container_id)?;
    if principal.is_agent() {
        let value = container_access(&state, &endpoint.id, container_id).await?;
        require_access_read(&value)?;
    }
    let path = docker::files_path(query.path.as_deref())?;
    let files = docker::list_files(container_id, &path).await?;
    Ok(Json(files))
}

async fn container_logs(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, container_id)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let endpoint = require_docker(&state, &id)?;
    let container_id = docker::object_ref(&container_id)?;
    if principal.is_agent() {
        let value = container_access(&state, &endpoint.id, container_id).await?;
        require_access_read(&value)?;
    }
    let tail = query
        .tail
        .as_deref()
        .unwrap_or("200")
        .parse::<usize>()
        .unwrap_or(200);
    let lines = docker::logs(container_id, tail).await?;
    Ok(Json(serde_json::json!({ "lines": lines })))
}

/// NDJSON follow stream. Deliberately not under any collection timeout, and the
/// Next proxy exempts it from its 10 s abort (`frontend/app/api/[...path]/route.ts`).
async fn container_logs_stream(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, container_id)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
) -> Result<Response, ApiError> {
    let endpoint = require_docker(&state, &id)?;
    let container_id = docker::object_ref(&container_id)?;
    if principal.is_agent() {
        let value = container_access(&state, &endpoint.id, container_id).await?;
        require_access_read(&value)?;
    }
    let tail = query
        .tail
        .as_deref()
        .unwrap_or("0")
        .parse::<usize>()
        .unwrap_or(0);
    let lines = docker::follow_logs(container_id, tail)?;
    let body = Body::from_stream(lines.map(|item| {
        Ok::<_, std::io::Error>(format!(
            "{}
",
            docker::encode_event(item)
        ))
    }));
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-accel-buffering", "no")
        .body(body)
        .map_err(|_| ApiError::daemon("The log stream could not be opened."))
}

/// NDJSON stats follow. Same proxy exemption as logs: a quiet container still
/// sends a sample about once a second, and the stream stays open until it stops.
async fn container_stats_stream(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, container_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let endpoint = require_docker(&state, &id)?;
    let container_id = docker::object_ref(&container_id)?;
    if principal.is_agent() {
        let value = container_access(&state, &endpoint.id, container_id).await?;
        require_access_read(&value)?;
    }
    let samples = docker::follow_stats(container_id)?;
    let body = Body::from_stream(
        samples.map(|item| Ok::<_, std::io::Error>(format!("{}\n", docker::encode_event(item)))),
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-accel-buffering", "no")
        .body(body)
        .map_err(|_| ApiError::daemon("The stats stream could not be opened."))
}

async fn container_console(
    State(state): State<AppState>,
    Path((id, container_id)): Path<(String, String)>,
    Query(query): Query<ConsoleQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    require_docker(&state, &id)?;
    let container_id = docker::object_ref(&container_id)?.to_string();
    if !websocket_same_origin(&headers) {
        return Err(ApiError::unauthorized(
            "Cross-origin WebSocket request rejected.",
        ));
    }
    let command = docker::console_command(query.shell.as_deref())?;
    let user = docker::console_user(query.user.as_deref())?;
    Ok(ws
        .max_message_size(64 * 1024)
        .max_frame_size(64 * 1024)
        .on_upgrade(move |socket| console_socket(socket, container_id, command, user)))
}

async fn container_attach(
    State(state): State<AppState>,
    Path((id, container_id)): Path<(String, String)>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    require_docker(&state, &id)?;
    let container_id = docker::object_ref(&container_id)?.to_string();
    if !websocket_same_origin(&headers) {
        return Err(ApiError::unauthorized(
            "Cross-origin WebSocket request rejected.",
        ));
    }
    Ok(ws
        .max_message_size(64 * 1024)
        .max_frame_size(64 * 1024)
        .on_upgrade(move |socket| attach_socket(socket, container_id)))
}

fn websocket_same_origin(headers: &HeaderMap) -> bool {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<Uri>().ok());
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    origin.as_ref().is_some_and(|origin| {
        matches!(origin.scheme_str(), Some("http" | "https"))
            && origin
                .path_and_query()
                .is_none_or(|path| path.as_str() == "/")
            && origin.authority().is_some_and(|authority| {
                host.is_some_and(|host| authority.as_str().eq_ignore_ascii_case(host))
            })
    })
}

async fn console_socket(
    mut socket: WebSocket,
    container_id: String,
    command: docker::ConsoleCommand,
    user: Option<&'static str>,
) {
    let (docker, exec_id) = match docker::create_console_exec(&container_id, &command, user).await {
        Ok(exec) => exec,
        Err(_) => {
            send_console_error(
                &mut socket,
                format!("Could not start {}. Confirm the container is running and that shell is installed.", command.label),
            )
            .await;
            return;
        }
    };
    let (mut output, mut input) = match docker::start_console_exec(&docker, &exec_id).await {
        Ok(bollard::exec::StartExecResults::Attached { output, input }) => (output, input),
        Ok(bollard::exec::StartExecResults::Detached) => {
            send_console_error(&mut socket, "Docker did not attach the console.".into()).await;
            return;
        }
        Err(_) => {
            send_console_error(
                &mut socket,
                format!("Could not start {}. Confirm the container is running and that shell is installed.", command.label),
            )
            .await;
            return;
        }
    };

    let mut disconnected = false;
    let mut first_output = true;
    loop {
        tokio::select! {
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    if let Ok(message) = serde_json::from_str::<ConsoleMessage>(&text) {
                        match message {
                            ConsoleMessage::Input { data } if data.len() <= 32 * 1024 => {
                                if input.write_all(data.as_bytes()).await.is_err() { break; }
                                let _ = input.flush().await;
                            }
                            ConsoleMessage::Resize { width, height }
                                if (1..=500).contains(&width) && (1..=500).contains(&height) => {
                                docker::resize_console_exec(&docker, &exec_id, width, height).await;
                            }
                            _ => {}
                        }
                    }
                }
                Some(Ok(Message::Ping(data))) => {
                    if socket.send(Message::Pong(data)).await.is_err() { break; }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                    disconnected = true;
                    break;
                }
                _ => {}
            },
            outgoing = output.next() => match outgoing {
                Some(Ok(line)) => {
                    let bytes = line.into_bytes();
                    if first_output {
                        first_output = false;
                        if missing_console_shell(&bytes, command.probe) {
                            send_console_error(
                                &mut socket,
                                format!("The selected shell {} is not installed in this container. Choose another shell.", command.probe),
                            )
                            .await;
                            break;
                        }
                    }
                    if socket.send(Message::Binary(bytes)).await.is_err() {
                        disconnected = true;
                        break;
                    }
                }
                Some(Err(_)) | None => break,
            }
        }
    }

    // Ctrl-C stops a foreground command; EOF then exits the interactive shell.
    // Closing both halves also releases the Docker hijacked connection.
    let _ = tokio::time::timeout(Duration::from_secs(1), input.write_all(b"\x03\x04")).await;
    let _ = tokio::time::timeout(Duration::from_secs(1), input.flush()).await;
    let _ = tokio::time::timeout(Duration::from_secs(1), input.shutdown()).await;
    if disconnected {
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while output.next().await.is_some() {}
        })
        .await;
    }
    let _ = socket.close().await;
}

async fn attach_socket(mut socket: WebSocket, container_id: String) {
    let (docker, attached) = match docker::attach_container(&container_id).await {
        Ok(attached) => attached,
        Err(_) => {
            send_console_error(
                &mut socket,
                "Could not attach. Confirm the container is running.".into(),
            )
            .await;
            return;
        }
    };
    let mut output = attached.output;
    let mut input = attached.input;

    let mut disconnected = false;
    loop {
        tokio::select! {
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    if let Ok(message) = serde_json::from_str::<ConsoleMessage>(&text) {
                        match message {
                            ConsoleMessage::Input { data } if data.len() <= 32 * 1024 => {
                                if input.write_all(data.as_bytes()).await.is_err() { break; }
                                let _ = input.flush().await;
                            }
                            ConsoleMessage::Resize { width, height }
                                if (1..=500).contains(&width) && (1..=500).contains(&height) => {
                                docker::resize_container_tty(&docker, &container_id, width, height).await;
                            }
                            _ => {}
                        }
                    }
                }
                Some(Ok(Message::Ping(data))) => {
                    if socket.send(Message::Pong(data)).await.is_err() { break; }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                    disconnected = true;
                    break;
                }
                _ => {}
            },
            outgoing = output.next() => match outgoing {
                Some(Ok(bollard::container::LogOutput::StdIn { .. })) => {}
                Some(Ok(line)) => {
                    if socket.send(Message::Binary(line.into_bytes())).await.is_err() {
                        disconnected = true;
                        break;
                    }
                }
                Some(Err(_)) | None => break,
            }
        }
    }

    // Detach only. Ctrl-C would signal the main process; closing the hijack does not.
    let _ = tokio::time::timeout(Duration::from_secs(1), input.shutdown()).await;
    if disconnected {
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while output.next().await.is_some() {}
        })
        .await;
    }
    let _ = socket.close().await;
}

fn missing_console_shell(output: &[u8], command: &str) -> bool {
    let output = String::from_utf8_lossy(output);
    output.contains(command) && output.contains("no such file or directory")
}

async fn send_console_error(socket: &mut WebSocket, message: String) {
    let _ = socket
        .send(Message::Text(format!("{message}\r\n").into()))
        .await;
    let _ = socket.close().await;
}

async fn start_container(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, container_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    action_route(&state, &principal, &id, &container_id, "start", &headers).await
}

async fn stop_container(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, container_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    action_route(&state, &principal, &id, &container_id, "stop", &headers).await
}

async fn restart_container(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, container_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    action_route(&state, &principal, &id, &container_id, "restart", &headers).await
}

async fn action_route(
    state: &AppState,
    principal: &Principal,
    endpoint_id: &str,
    container_id: &str,
    action: &str,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let endpoint = require_docker(state, endpoint_id)?;
    let container_id = docker::object_ref(container_id)?.to_string();
    if let Principal::Agent { credential_id } = principal {
        let live = docker::live_access(&container_id)
            .await
            .map_err(|_| unverified_target())?;
        let value = access_for(state, &endpoint.id, &container_id, &live).await;
        require_access_operate(&value)?;
        if immediate::eligible(state, credential_id, value.state, action, false)? {
            return immediate::container(
                state,
                credential_id,
                &endpoint,
                &container_id,
                &live.id,
                action,
            )
            .await;
        }
        return propose(
            state,
            principal,
            access::ProposalRequest {
                action: action.to_string(),
                endpoint_id: endpoint.id,
                container_id: Some(live.id),
                container_name: Some(live.name),
                project: None,
                payload: serde_json::json!({ "action": action }),
            },
        )
        .await;
    }
    same_origin_guard(headers)?;
    act(state, &endpoint.id, &container_id, action).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn delete_container(
    State(state): State<AppState>,
    Path((id, container_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let endpoint = require_docker(&state, &id)?;
    let container_id = docker::object_ref(&container_id)?.to_string();
    let live = docker::live_access(&container_id).await.ok();
    docker::remove_container(&container_id).await?;
    access::forget_policy(
        &state.data_dir,
        &endpoint.id,
        &container_id,
        live.as_ref().map(|value| value.name.as_str()).unwrap_or(""),
    );
    Ok(StatusCode::NO_CONTENT)
}

async fn create_container(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<RunBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let body = take_json(body)?;
    let endpoint = require_docker(&state, &id)?;
    if principal.is_agent() {
        return propose(
            &state,
            &principal,
            access::ProposalRequest {
                action: "run".into(),
                endpoint_id: endpoint.id,
                container_id: None,
                container_name: body.name.clone(),
                project: None,
                payload: serde_json::to_value(&body).unwrap_or_default(),
            },
        )
        .await;
    }
    same_origin_guard(&headers)?;
    let created = apply_run(&state, body).await?;
    Ok((StatusCode::CREATED, Json(created)).into_response())
}

async fn apply_run(state: &AppState, body: RunBody) -> Result<docker::CreatedContainer, ApiError> {
    let _ = state;
    if let Some(name) = body.name.as_deref().filter(|name| !name.trim().is_empty()) {
        docker::object_ref(name)?;
    }
    docker::run_container(docker::RunRequest {
        image: body.image,
        name: body.name,
        ports: body
            .ports
            .unwrap_or_default()
            .into_iter()
            .map(|port| docker::RunPort {
                host: port.host,
                container: port.container,
                protocol: port.protocol.unwrap_or_else(|| "tcp".into()),
            })
            .collect(),
    })
    .await
}

async fn list_images(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<ListQuery>,
) -> Result<Json<ListPage<docker::ImageOut>>, ApiError> {
    require_docker(&state, &id)?;
    Ok(Json(page_of(docker::list_images().await?, &query)?))
}

async fn delete_image(
    State(state): State<AppState>,
    Path((id, image_ref)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    require_docker(&state, &id)?;
    let image_ref = docker::object_ref(&image_ref)?;
    docker::remove_image(image_ref).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn container_config(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, container_id)): Path<(String, String)>,
) -> Result<Json<docker::ContainerConfigOut>, ApiError> {
    let endpoint = require_docker(&state, &id)?;
    let container_id = docker::object_ref(&container_id)?;
    let mut config = docker::container_config(container_id).await?;
    if principal.is_agent() {
        let value = container_access(&state, &endpoint.id, container_id).await?;
        require_access_read(&value)?;
    }
    redact_config_for_agent(&principal, &mut config);
    Ok(Json(config))
}

async fn update_container_settings(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, container_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<ContainerSettingsBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let body = take_json(body)?;
    let endpoint = require_docker(&state, &id)?;
    let container_id = docker::object_ref(&container_id)?.to_string();
    if principal.is_agent() {
        let live = docker::live_access(&container_id).await?;
        let value = access_for(&state, &endpoint.id, &container_id, &live).await;
        require_access_operate(&value)?;
        return propose(
            &state,
            &principal,
            access::ProposalRequest {
                action: "settings".into(),
                endpoint_id: endpoint.id,
                container_id: Some(live.id),
                container_name: Some(live.name),
                project: None,
                payload: serde_json::to_value(&body).unwrap_or_default(),
            },
        )
        .await;
    }
    same_origin_guard(&headers)?;
    let live = docker::live_access(&container_id).await?;
    apply_settings(&state, &endpoint.id, &container_id, &live.name, body).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn apply_settings(
    state: &AppState,
    endpoint_id: &str,
    container_id: &str,
    old_name: &str,
    body: ContainerSettingsBody,
) -> Result<(), ApiError> {
    docker::update_container_settings(
        container_id,
        Some(&body.name),
        Some(&body.restart_policy),
        body.restart_maximum_retry_count,
    )
    .await?;
    access::rename_policy(
        &state.data_dir,
        endpoint_id,
        container_id,
        old_name,
        &body.name,
    );
    Ok(())
}

async fn duplicate_container(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, container_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<DuplicateBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let body = take_json(body)?;
    let endpoint = require_docker(&state, &id)?;
    let source = docker::object_ref(&container_id)?.to_string();
    if principal.is_agent() {
        reject_agent_duplicate_values(&body)?;
        let live = docker::live_access(&source).await?;
        let value = access_for(&state, &endpoint.id, &source, &live).await;
        require_access_operate(&value)?;
        let reachable = reachable_map(&state, &endpoint.id).await;
        // Confirm copies the source container's live values, so those are what
        // the refusal set has to be checked against here as well.
        let source_config = docker::container_config(&source).await?;
        let mutation = access::Mutation::from_edits(
            &source_config.env,
            &source_config.labels,
            &source_config.mounts,
        );
        refusal_for(&state, &mutation, &reachable)?;
        let body = DuplicateBody {
            env: None,
            labels: None,
            mounts: None,
            ..body
        };
        return propose(
            &state,
            &principal,
            access::ProposalRequest {
                action: "duplicate".into(),
                endpoint_id: endpoint.id,
                container_id: Some(live.id),
                container_name: Some(live.name),
                project: None,
                payload: serde_json::to_value(&body).unwrap_or_default(),
            },
        )
        .await;
    }
    same_origin_guard(&headers)?;
    let live = docker::live_access(&source).await.ok();
    let created = apply_duplicate(&state, &source, body).await?;
    if let Some(live) = live {
        if live.name.eq_ignore_ascii_case(&created.name) {
            access::forget_policy(&state.data_dir, &endpoint.id, &source, &live.name);
        }
    }
    Ok((StatusCode::CREATED, Json(created)).into_response())
}

fn reject_agent_duplicate_values(body: &DuplicateBody) -> Result<(), ApiError> {
    if body.env.is_some() || body.labels.is_some() || body.mounts.is_some() {
        return Err(ApiError::conflict(
            "A duplicate copies the source container's environment, labels, and mounts. Remove those fields from the request.",
        ));
    }
    Ok(())
}

async fn apply_duplicate(
    state: &AppState,
    source: &str,
    body: DuplicateBody,
) -> Result<docker::CreatedContainer, ApiError> {
    let _ = state;
    let name = docker::checked_container_name(&body.name)?;
    let edits = docker::ContainerEdits {
        image: body.image.clone(),
        command: body.command.clone(),
        entrypoint: body.entrypoint.clone(),
        env: body.env.clone(),
        labels: body.labels.clone(),
        ports: body.ports.clone(),
        mounts: body.mounts.clone(),
        restart: body.restart_policy.clone(),
    };
    if body.repull {
        let image = docker::image_for_edits(source, &edits).await?;
        docker::pull_image(&image).await?;
    }
    // Keeping the original name is Portainer's "Duplicate/Edit" replace path.
    docker::duplicate_or_replace(source, &name, &edits)
        .await
        .map_err(safe_container_edit_error)
}

async fn recreate_container(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, container_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let endpoint = require_docker(&state, &id)?;
    let source = docker::object_ref(&container_id)?.to_string();
    if principal.is_agent() {
        let live = docker::live_access(&source).await?;
        let value = access_for(&state, &endpoint.id, &source, &live).await;
        require_access_operate(&value)?;
        return propose(
            &state,
            &principal,
            access::ProposalRequest {
                action: "recreate".into(),
                endpoint_id: endpoint.id,
                container_id: Some(live.id),
                container_name: Some(live.name),
                project: None,
                payload: serde_json::json!({ "action": "recreate" }),
            },
        )
        .await;
    }
    same_origin_guard(&headers)?;
    let live = docker::live_access(&source).await.ok();
    let created = docker::recreate_container(&source, None).await?;
    if let Some(live) = live {
        access::forget_policy(&state.data_dir, &endpoint.id, &source, &live.name);
    }
    Ok(Json(created).into_response())
}

async fn list_volumes(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    Query(query): Query<ListQuery>,
) -> Result<Json<ListPage<docker::VolumeOut>>, ApiError> {
    require_docker(&state, &id)?;
    let mut items = docker::list_volumes(query.q.as_deref().unwrap_or("")).await?;
    redact_volumes_for_agent(&principal, &mut items);
    Ok(Json(page_of(items, &query)?))
}

async fn create_volume(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<VolumeBody>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let body = take_json(body)?;
    require_docker(&state, &id)?;
    docker::create_volume(&body.name, body.driver.as_deref().unwrap_or("local")).await?;
    Ok(StatusCode::CREATED)
}

async fn delete_volume(
    State(state): State<AppState>,
    Path((id, name)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    require_docker(&state, &id)?;
    let name = docker::object_ref(&name)?;
    docker::remove_volume(name).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_networks(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<ListQuery>,
) -> Result<Json<ListPage<docker::NetworkOut>>, ApiError> {
    require_docker(&state, &id)?;
    let items = docker::list_networks(query.q.as_deref().unwrap_or("")).await?;
    Ok(Json(page_of(items, &query)?))
}

async fn create_network(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<NetworkBody>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let body = take_json(body)?;
    require_docker(&state, &id)?;
    docker::create_network(&body.name, body.driver.as_deref().unwrap_or("bridge")).await?;
    Ok(StatusCode::CREATED)
}

async fn delete_network(
    State(state): State<AppState>,
    Path((id, name)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    require_docker(&state, &id)?;
    let name = docker::object_ref(&name)?;
    docker::remove_network(name).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn act(
    state: &AppState,
    endpoint_id: &str,
    container_id: &str,
    action: &str,
) -> Result<StatusCode, ApiError> {
    require_docker(state, endpoint_id)?;
    let container_id = docker::object_ref(container_id)?;
    match action {
        "start" => docker::start_container(container_id).await?,
        "stop" => docker::stop_container(container_id).await?,
        "restart" => docker::restart_container(container_id).await?,
        _ => return Err(ApiError::validation("Unknown container action.")),
    }
    Ok(StatusCode::NO_CONTENT)
}

fn page_of<T>(items: Vec<T>, query: &ListQuery) -> Result<ListPage<T>, ApiError> {
    page::slice_page(items, query.limit.as_deref(), query.cursor.as_deref())
        .map_err(ApiError::validation)
}

fn lock(state: &AppState) -> std::sync::MutexGuard<'_, Store> {
    state.store.lock().unwrap_or_else(|err| err.into_inner())
}

fn load_endpoint(state: &AppState, id: &str) -> Result<Endpoint, ApiError> {
    lock(state)
        .get(id)
        .ok_or_else(|| ApiError::not_found("Endpoint was not found."))
}

fn require_docker(state: &AppState, id: &str) -> Result<Endpoint, ApiError> {
    let endpoint = load_endpoint(state, id)?;
    require_docker_kind(&endpoint)?;
    Ok(endpoint)
}

fn require_docker_kind(endpoint: &Endpoint) -> Result<(), ApiError> {
    if endpoint.kind == "docker" {
        Ok(())
    } else {
        Err(ApiError::validation(
            "This endpoint is a Kubernetes context.",
        ))
    }
}

fn endpoint_out(endpoint: Endpoint, docker_up: bool) -> EndpointOut {
    // shortcut: kubernetes status stays down until TELE-74 talks to a cluster
    let status = if endpoint.kind == "docker" && docker_up {
        "up"
    } else {
        "down"
    };
    EndpointOut {
        id: endpoint.id,
        name: endpoint.name,
        kind: endpoint.kind,
        status: status.to_string(),
    }
}

#[cfg(test)]
mod console_tests {
    use super::*;

    fn headers(host: &'static str, origin: &'static str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static(host));
        headers.insert(header::ORIGIN, HeaderValue::from_static(origin));
        headers
    }

    #[test]
    fn websocket_requires_matching_http_origin_and_host() {
        assert!(websocket_same_origin(&headers(
            "pisces.example:3000",
            "https://pisces.example:3000"
        )));
        assert!(websocket_same_origin(&headers(
            "localhost:3000",
            "http://localhost:3000/"
        )));
        assert!(!websocket_same_origin(&headers(
            "pisces.example:3000",
            "https://attacker.example"
        )));
        assert!(!websocket_same_origin(&headers(
            "pisces.example:3000",
            "https://pisces.example:3000/other"
        )));
        let mut missing_origin = HeaderMap::new();
        missing_origin.insert(
            header::HOST,
            HeaderValue::from_static("pisces.example:3000"),
        );
        assert!(!websocket_same_origin(&missing_origin));
    }

    #[test]
    fn container_edit_errors_never_echo_engine_details() {
        let error = safe_container_edit_error(ApiError::daemon("engine echoed SECRET_VALUE"));
        assert!(!error.message.contains("SECRET_VALUE"));

        for message in [
            "Port mapping must use host:container and an optional /tcp, /udp or /sctp.",
            "Each mount needs an absolute container destination.",
        ] {
            assert_eq!(
                safe_container_edit_error(ApiError::validation(message)).message,
                message
            );
        }

        let unsafe_validation =
            safe_container_edit_error(ApiError::unsafe_validation("engine echoed SECRET_VALUE"));
        assert!(!unsafe_validation.message.contains("SECRET_VALUE"));

        let recovery = safe_container_edit_error(ApiError::daemon(
            "Recreate recovery incomplete: inspect container state before retrying.",
        ));
        assert_eq!(
            recovery.message,
            "Recreate recovery incomplete: inspect container state before retrying."
        );
    }

    #[test]
    fn credential_ttl_and_capability_are_validated() {
        let defaults = issue_params_from_body(b"").unwrap();
        assert_eq!(defaults.ttl_secs, access::TTL_365D);
        assert_eq!(defaults.idle_secs, access::DEFAULT_IDLE_SECS);
        assert_eq!(defaults.capability, access::AccessTier::Operate);
        let spaced = issue_params_from_body(b" \n").unwrap();
        assert_eq!(spaced.ttl_secs, access::TTL_365D);
        let chosen = issue_params_from_body(
            br#"{"ttlSecs":31536000,"idleSecs":0,"capability":"read"}"#,
        )
        .unwrap();
        assert_eq!(chosen.ttl_secs, access::TTL_365D);
        assert_eq!(chosen.idle_secs, 0);
        assert_eq!(chosen.capability, access::AccessTier::Read);
        let locked = issue_params_from_body(br#"{"capability":"locked"}"#).unwrap();
        assert_eq!(locked.capability, access::AccessTier::Locked);
        let operate = issue_params_from_body(br#"{"capability":"operate"}"#).unwrap();
        assert_eq!(operate.capability, access::AccessTier::Operate);
        let immediate = issue_params_from_body(br#"{"capability":"immediate"}"#).unwrap();
        assert_eq!(immediate.capability, access::AccessTier::Immediate);

        for body in [
            r#"{"ttlSecs":2592001}"#,
            r#"{"ttlSecs":1}"#,
            r#"{"ttlSecs":28800}"#,
            r#"{"ttlSecs":"365d"}"#,
            r#"{"ttlSecs":-1}"#,
            r#"{"ttl":31536000}"#,
            r#"{"idleSecs":2592001}"#,
            r#"{"capability":"admin"}"#,
        ] {
            let error = issue_params_from_body(body.as_bytes())
                .expect_err("unknown durations and capabilities are rejected");
            assert_eq!(error.status, StatusCode::BAD_REQUEST);
            assert!(!error.message.contains(access::AGENT_PREFIX));
        }
    }

    #[test]
    fn reports_a_shell_that_is_not_installed() {
        assert!(missing_console_shell(
            b"kiri: cannot start container: exec /bin/bash: stat /bin/bash: no such file or directory",
            "/bin/bash"
        ));
        assert!(!missing_console_shell(
            b"/bin/bash: command not found",
            "/bin/bash"
        ));
    }

    #[tokio::test]
    async fn stack_apply_locks_are_scoped_to_endpoint_and_project() {
        let locks = StackApplyLocks::default();
        let _first = locks.lock("endpoint-1", "alpha").await;
        let _other =
            tokio::time::timeout(Duration::from_millis(100), locks.lock("endpoint-1", "beta"))
                .await
                .expect("another stack should not wait for alpha");
        assert!(
            tokio::time::timeout(Duration::from_millis(20), locks.lock("endpoint-1", "alpha"))
                .await
                .is_err()
        );
    }

    pub(super) fn stack_test_state() -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("pisces-http-stack-{}", store::new_id()));
        let mut store = Store::open(dir.clone()).unwrap();
        store
            .insert(Endpoint {
                id: "endpoint-1".to_string(),
                name: "Test Docker".to_string(),
                kind: "docker".to_string(),
                context: None,
            })
            .unwrap();
        (
            AppState {
                auth: AuthConfig {
                    username: "test".to_string(),
                    password_hash: "unused".to_string(),
                    jwt_secret: "unused".to_string(),
                },
                store: Arc::new(Mutex::new(store)),
                stack_apply: Arc::new(StackApplyLocks::default()),
                docker_writes: Arc::new(tokio::sync::RwLock::new(())),
                data_dir: dir.clone(),
            },
            dir,
        )
    }

    fn same_origin_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("localhost:3000"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://localhost:3000"),
        );
        headers
    }

    #[tokio::test]
    async fn update_confirmation_retries_until_a_restarting_service_recovers() {
        let mut probes = 0;
        let result = wait_for_update_to_stay_up(
            || {
                probes += 1;
                let probe = probes;
                async move {
                    if probe == 2 || probe > 3 {
                        Ok(None)
                    } else {
                        Ok(Some("Compose finished, but web exited with status 1.".to_string()))
                    }
                }
            },
            Duration::ZERO,
            Duration::from_millis(200),
            Duration::from_millis(1),
        )
        .await;
        assert!(result.is_ok());
        assert_eq!(probes, 6);
    }

    #[tokio::test]
    async fn update_confirmation_still_fails_a_service_that_stays_down() {
        let mut probes = 0;
        let result = wait_for_update_to_stay_up(
            || {
                probes += 1;
                async move {
                    Ok(Some(
                        "Compose finished, but web exited with status 1.".to_string(),
                    ))
                }
            },
            Duration::ZERO,
            Duration::from_millis(50),
            Duration::from_millis(1),
        )
        .await;
        assert_eq!(
            result.unwrap_err(),
            "Compose finished, but web exited with status 1."
        );
        assert!(probes > 1);
    }

    #[tokio::test]
    async fn create_stack_route_rejects_invalid_project_before_docker_access() {
        let (state, dir) = stack_test_state();
        let result = create_stack(
            State(state.clone()),
            Extension(Principal::Browser {
                username: "operator".to_string(),
            }),
            Path("endpoint-1".to_string()),
            same_origin_headers(),
            Ok(Json(StackBody {
                project: "../unsafe".to_string(),
                compose: "services:\n  web:\n    image: nginx\n".to_string(),
                env: None,
                repull: false,
            })),
        )
        .await;
        let error = result.unwrap_err();
        assert_eq!(error.code, "validation");
        assert!(!lock(&state).stack_exists("endpoint-1", "unsafe"));
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn update_stack_route_rejects_renaming_before_docker_access() {
        let (state, dir) = stack_test_state();
        let result = update_stack(
            State(state),
            Extension(Principal::Browser {
                username: "operator".to_string(),
            }),
            Path(("endpoint-1".to_string(), "sample".to_string())),
            same_origin_headers(),
            Ok(Json(StackBody {
                project: "different".to_string(),
                compose: "services:\n  web:\n    image: nginx\n".to_string(),
                env: None,
                repull: false,
            })),
        )
        .await;
        let error = result.unwrap_err();
        assert_eq!(error.code, "validation");
        assert_eq!(error.message, "The stack name cannot be changed.");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unchanged_stack_definition_only_matches_a_semantic_noop() {
        let stored_compose = "services:\n    web:\n        image: nginx:1.27\n";
        let candidate_compose = "services:\n  web:\n    image: nginx:1.27\n";
        let mut body = StackBody {
            project: "sample".to_string(),
            compose: candidate_compose.to_string(),
            env: Some(vec![docker::EnvOut {
                key: "MODE".to_string(),
                value: "prod".to_string(),
            }]),
            repull: true,
        };
        assert!(unchanged_stack_definition(
            stored_compose,
            Some("MODE=prod"),
            &body
        ));

        body.compose = "services:\n  web:\n    image: nginx:1.28\n".to_string();
        assert!(!unchanged_stack_definition(
            stored_compose,
            Some("MODE=prod"),
            &body
        ));

        body.compose = candidate_compose.to_string();
        body.env = Some(vec![docker::EnvOut {
            key: "MODE".to_string(),
            value: "dev".to_string(),
        }]);
        assert!(!unchanged_stack_definition(
            stored_compose,
            Some("MODE=prod"),
            &body
        ));

        body.env = None;
        assert!(unchanged_stack_definition(
            stored_compose,
            Some("MODE=prod"),
            &body
        ));
    }

    #[tokio::test]
    async fn update_stack_route_rejects_unchanged_definition_before_docker_access() {
        let (state, dir) = stack_test_state();
        let stored_compose = "services:\n    web:\n        image: not valid\n";
        {
            let guard = lock(&state);
            guard
                .create_stack_dir("endpoint-1", "sample")
                .expect("stack dir");
            guard
                .stage_stack_file("endpoint-1", "sample", stored_compose)
                .expect("stage compose");
            guard
                .stage_stack_env("endpoint-1", "sample", "MODE=prod")
                .expect("stage env");
            guard
                .commit_stack_file("endpoint-1", "sample", true)
                .expect("commit stack");
        }
        let result = update_stack(
            State(state),
            Extension(Principal::Browser {
                username: "operator".to_string(),
            }),
            Path(("endpoint-1".to_string(), "sample".to_string())),
            same_origin_headers(),
            Ok(Json(StackBody {
                project: "sample".to_string(),
                compose: "services:\n  web:\n    image: not valid\n".to_string(),
                env: Some(vec![docker::EnvOut {
                    key: "MODE".to_string(),
                    value: "prod".to_string(),
                }]),
                repull: true,
            })),
        )
        .await;
        let error = result.unwrap_err();
        assert_eq!(error.code, "validation");
        assert_eq!(error.message, "The stack definition is unchanged.");
        assert!(
            !dir.join("stacks")
                .join("endpoint-1")
                .join("sample")
                .join("compose.yaml.new")
                .exists()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    fn agent() -> Principal {
        Principal::Agent {
            credential_id: "agt_test".to_string(),
        }
    }

    fn browser() -> Principal {
        Principal::Browser {
            username: "operator".to_string(),
        }
    }

    #[cfg(unix)]
    pub(super) fn isolated_engine() -> Option<tokio::net::UnixListener> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

        // Isolate DOCKER_HOST and the Compose executable from concurrent tests.
        let Ok(socket) = std::env::var("PISCES_TEST_ENGINE_SOCKET") else {
            let dir = std::path::PathBuf::from(format!("/tmp/pisces-{}", store::new_id()));
            std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            let socket = dir.join("engine.sock");
            // The fake Compose CLI checks up, ps and down use the saved environment.
            let cli = dir.join("docker");
            std::fs::write(
                &cli,
                r#"#!/bin/sh
echo "$@" >> "$PATH/compose-calls"
[ ! -e "$PATH/fail" ] || { echo "SECRET=private-value" >&2; exit 1; }
[ "$1" = compose ] && [ "$8" = --env-file ] && [ "$(/bin/cat "$9")" = "PASSWORD=secret-env" ]
"#,
            )
            .unwrap();
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg(std::thread::current().name().unwrap())
                .env("PATH", &dir)
                .env("PISCES_TEST_ENGINE_SOCKET", &socket)
                .env("DOCKER_HOST", format!("unix://{}", socket.display()))
                .output()
                .unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            assert!(result.status.success(), "{result:?}");
            return None;
        };
        assert_eq!(
            std::env::var_os("PATH").unwrap(),
            std::path::Path::new(&socket).parent().unwrap()
        );
        assert_eq!(
            std::env::var("DOCKER_HOST").unwrap(),
            format!("unix://{socket}")
        );
        Some(tokio::net::UnixListener::bind(&socket).unwrap())
    }

    #[cfg(unix)]
    async fn stack_test_engine() -> Option<Arc<std::sync::atomic::AtomicUsize>> {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = isolated_engine()?;
        let deletes = Arc::new(AtomicUsize::new(0));
        let counter = deletes.clone();
        let engine = Router::new().fallback(move |req: Request| async move {
            let path = req.uri().path();
            match req.method().as_str() {
                "GET" if path.ends_with("/containers/json") => Json(serde_json::json!([
                    {"Id":"safe", "Labels":{"com.docker.compose.project":"external"}},
                    {"Id":"risk", "Labels":{"com.docker.compose.project":"privileged"}}
                ]))
                .into_response(),
                "GET" if path.ends_with("/containers/safe/json") => {
                    Json(serde_json::json!({"Id":"safe","HostConfig":{}})).into_response()
                }
                "GET" if path.ends_with("/containers/risk/json") => Json(serde_json::json!({
                    "Id":"risk","HostConfig":{"Privileged":true}
                }))
                .into_response(),
                "DELETE" if path.ends_with("/containers/safe") => {
                    counter.fetch_add(1, Ordering::SeqCst);
                    StatusCode::NO_CONTENT.into_response()
                }
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        });
        tokio::spawn(async move { axum::serve(listener, engine).await.unwrap() });
        Some(deletes)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agent_stack_access_and_delete_proposals() {
        use std::sync::atomic::Ordering;
        let Some(deletes) = stack_test_engine().await else {
            return;
        };
        let (state, dir) = stack_test_state();
        let _routes = router(state.clone());
        let issued =
            access::issue_credential(&dir, "operator", access::now(), Default::default()).unwrap();
        let caller = Principal::Agent {
            credential_id: issued.view.id,
        };
        let endpoint = "endpoint-1";
        let target = |project: &str| Path((endpoint.to_string(), project.to_string()));
        let set_policy = |project: &str, state| {
            access::remember_stack_policy(
                &dir,
                access::StackPolicyEntry {
                    endpoint_id: endpoint.into(),
                    project: project.into(),
                    member_ids: None,
                    state,
                    updated_at: access::now(),
                    updated_by: "operator".into(),
                },
            )
            .unwrap();
        };
        let request_delete = |project: &str| {
            delete_stack(
                State(state.clone()),
                Extension(caller.clone()),
                target(project),
            )
        };
        let confirm = |id: &str| {
            confirm_proposal(
                State(state.clone()),
                Extension(browser()),
                Path(id.into()),
                same_origin_headers(),
            )
        };
        let managed_exists = || lock(&state).stack_exists(endpoint, "managed");
        let policy = |project: &str| {
            access::stack_policy_state(&access::load_stack_policy(&dir), endpoint, project, &[])
        };
        let compose = "services:\n  web:\n    image: nginx\n    environment: {PASSWORD: secret-value}\n    labels: [owner=secret-owner]\n    volumes: [./secret-data:/data]\nsecrets:\n  key: {file: secret-file}\n";
        {
            let store = lock(&state);
            store.create_stack_dir(endpoint, "hidden").unwrap();
            store
                .stage_stack_file(endpoint, "managed", compose)
                .unwrap();
            store
                .stage_stack_env(endpoint, "managed", "PASSWORD=secret-env")
                .unwrap();
            store.commit_stack_file(endpoint, "managed", true).unwrap();
        }
        set_policy("external", access::State::Operate);
        set_policy("privileged", access::State::Operate);
        set_policy("managed", access::State::Read);

        assert!(list_stack_ai_access(
            State(state.clone()),
            Extension(caller.clone()),
            Path(endpoint.into())
        )
        .await
        .is_err());
        let Json(overview) = list_stack_ai_access(
            State(state.clone()),
            Extension(browser()),
            Path(endpoint.into()),
        )
        .await
        .unwrap();
        let rows: Vec<_> = overview
            .items
            .iter()
            .map(|row| (row.project.as_str(), row.state, row.forced_locked))
            .collect();
        assert_eq!(
            rows,
            [
                ("external", "operate", false),
                ("hidden", "locked", false),
                ("managed", "read", false),
                ("privileged", "locked", true),
            ]
        );
        let Json(list) = list_stacks(
            State(state.clone()),
            Extension(caller.clone()),
            Path(endpoint.into()),
            Query(ListQuery {
                q: None,
                state: None,
                limit: None,
                cursor: None,
                tail: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            list.items
                .iter()
                .map(|stack| stack.project.as_str())
                .collect::<Vec<_>>(),
            ["external", "managed"]
        );
        for project in ["hidden", "privileged", "managed"] {
            assert_eq!(
                request_delete(project).await.unwrap_err().status,
                StatusCode::FORBIDDEN
            );
        }
        assert!(access::load_proposals(&dir).unwrap().is_empty());

        let inspect = |principal, project: &str| {
            get_stack(State(state.clone()), Extension(principal), target(project))
        };
        assert!(inspect(caller.clone(), "hidden").await.is_err());
        assert!(inspect(caller.clone(), "privileged").await.is_err());
        let Json(redacted) = inspect(caller.clone(), "managed").await.unwrap();
        assert!(redacted.compose.as_ref().unwrap().contains("nginx"));
        assert!(!serde_json::to_string(&redacted)
            .unwrap()
            .contains("secret-"));
        let Json(original) = inspect(browser(), "managed").await.unwrap();
        assert_eq!(original.compose.as_deref(), Some(compose));
        assert_eq!(original.env.unwrap()[0].value, "secret-env");

        set_policy("managed", access::State::Operate);
        let mut ids = Vec::new();
        for _ in 0..4 {
            let response = request_delete("managed").await.unwrap();
            assert_eq!(response.status(), StatusCode::ACCEPTED);
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let proposal: access::Proposal = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(proposal.action, "stack-delete");
            assert_eq!(proposal.project.as_deref(), Some("managed"));
            assert_eq!(proposal.status, access::ProposalStatus::Pending);
            assert_eq!(proposal.expires_at - proposal.created_at, 3600);
            ids.push(proposal.id);
        }
        assert!(managed_exists());
        reject_proposal(
            State(state.clone()),
            Extension(browser()),
            Path(ids[0].clone()),
            same_origin_headers(),
        )
        .await
        .unwrap();
        assert_eq!(
            confirm(&ids[0]).await.unwrap_err().status,
            StatusCode::CONFLICT
        );
        assert!(managed_exists());
        set_policy("managed", access::State::Read);
        assert_eq!(
            confirm(&ids[1]).await.unwrap_err().status,
            StatusCode::FORBIDDEN
        );
        assert!(managed_exists());
        set_policy("managed", access::State::Operate);
        assert_eq!(confirm(&ids[2]).await.unwrap().0["status"], "applied");
        assert!(!managed_exists());
        assert_eq!(policy("managed"), access::State::Locked);
        assert_eq!(
            confirm(&ids[2]).await.unwrap_err().status,
            StatusCode::CONFLICT
        );

        let _ = request_delete("external").await.unwrap();
        let external = access::load_proposals(&dir).unwrap().pop().unwrap();
        assert_eq!(deletes.load(Ordering::SeqCst), 0);
        assert_eq!(confirm(&external.id).await.unwrap().0["status"], "applied");
        assert_eq!(deletes.load(Ordering::SeqCst), 1);
        assert_eq!(policy("external"), access::State::Locked);

        lock(&state).create_stack_dir(endpoint, "managed").unwrap();
        set_policy("managed", access::State::Operate);
        access::expire_proposals(&dir, access::now() + access::PROPOSAL_SECS);
        assert!(confirm(&ids[3]).await.is_err());
        assert!(managed_exists());
        assert_eq!(policy("managed"), access::State::Operate);
        let response = delete_stack(State(state.clone()), Extension(browser()), target("hidden"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(!lock(&state).stack_exists(endpoint, "hidden"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agent_stack_update_preserves_stack_env_on_confirm() {
        let Some(_) = stack_test_engine().await else {
            return;
        };
        let (state, dir) = stack_test_state();
        let endpoint = "endpoint-1";
        let project = "managed";
        {
            let store = lock(&state);
            store
                .stage_stack_file(endpoint, project, "services: {web: {image: nginx}}")
                .unwrap();
            store
                .stage_stack_env(endpoint, project, "PASSWORD=secret-env")
                .unwrap();
            store.commit_stack_file(endpoint, project, true).unwrap();
        }
        access::remember_stack_policy(
            &dir,
            access::StackPolicyEntry {
                endpoint_id: endpoint.into(),
                project: project.into(),
                member_ids: None,
                state: access::State::Operate,
                updated_at: access::now(),
                updated_by: "operator".into(),
            },
        )
        .unwrap();
        let issued =
            access::issue_credential(&dir, "operator", access::now(), Default::default()).unwrap();
        let response = update_stack(
            State(state.clone()),
            Extension(Principal::Agent {
                credential_id: issued.view.id,
            }),
            Path((endpoint.into(), project.into())),
            HeaderMap::new(),
            Ok(Json(StackBody {
                project: project.into(),
                compose: "services: {web: {image: nginx:alpine}}".into(),
                env: None,
                repull: false,
            })),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let proposal = access::load_proposals(&dir).unwrap().pop().unwrap();
        assert!(proposal.payload.get("env").is_none());
        let Json(result) = confirm_proposal(
            State(state.clone()),
            Extension(browser()),
            Path(proposal.id),
            same_origin_headers(),
        )
        .await
        .unwrap();
        assert_eq!(result["status"], "applied");
        assert_eq!(
            lock(&state).stack_env_file(endpoint, project).as_deref(),
            Some("PASSWORD=secret-env")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn policy_entry(
        id: &str,
        name: &str,
        state: access::State,
        updated_at: u64,
    ) -> access::PolicyEntry {
        access::PolicyEntry {
            container_id: id.to_string(),
            endpoint_id: "endpoint-1".to_string(),
            container_name: name.to_string(),
            state,
            updated_at,
            updated_by: "operator".to_string(),
        }
    }

    fn detail_with_secrets() -> docker::ContainerDetail {
        docker::ContainerDetail {
            id: "c1".into(),
            name: "web".into(),
            image: "nginx".into(),
            image_id: "sha256:1".into(),
            state: "running".into(),
            status_text: "Up".into(),
            created: String::new(),
            started: None,
            command: String::new(),
            entrypoint: String::new(),
            restart_policy: String::new(),
            restart_maximum_retry_count: None,
            ports: Vec::new(),
            mounts: vec![docker::MountOut {
                source: "/srv/secret".into(),
                destination: "/data".into(),
                mode: "rw".into(),
            }],
            networks: Vec::new(),
            env: vec![docker::EnvOut {
                key: "PISCES_PASSWORD".into(),
                value: "hunter2".into(),
            }],
            labels: vec![docker::LabelOut {
                key: "owner".into(),
                value: "secret-label".into(),
            }],
            ai_access: None,
        }
    }

    #[test]
    fn agent_detail_and_config_are_redacted_even_at_operate() {
        let mut detail = detail_with_secrets();
        redact_detail_for_agent(&agent(), &mut detail);
        assert!(detail.env.is_empty());
        assert!(detail.labels.is_empty());
        assert_eq!(detail.mounts[0].source, "");
        assert_eq!(detail.mounts[0].destination, "/data");

        let mut config = docker::ContainerConfigOut {
            name: "web".into(),
            image: "nginx".into(),
            command: Vec::new(),
            entrypoint: Vec::new(),
            env: vec![docker::EnvOut {
                key: "PISCES_PASSWORD".into(),
                value: "hunter2".into(),
            }],
            labels: vec![docker::LabelOut {
                key: "owner".into(),
                value: "secret-label".into(),
            }],
            ports: Vec::new(),
            restart_policy: "no".into(),
            networks: Vec::new(),
            mounts: vec![docker::MountEdit {
                source: "/srv/secret".into(),
                destination: "/data".into(),
                mount_type: "bind".into(),
                read_only: false,
            }],
        };
        redact_config_for_agent(&agent(), &mut config);
        assert!(config.env.is_empty());
        assert!(config.labels.is_empty());
        assert!(config.mounts.is_empty());

        // The operator keeps the full view.
        let mut detail = detail_with_secrets();
        redact_detail_for_agent(&browser(), &mut detail);
        assert_eq!(detail.env[0].value, "hunter2");
        assert_eq!(detail.labels[0].value, "secret-label");
        assert_eq!(detail.mounts[0].source, "/srv/secret");
    }

    #[test]
    fn agent_duplicate_must_not_carry_values_it_would_not_use() {
        let bare = DuplicateBody {
            name: "web-copy".into(),
            image: None,
            command: None,
            entrypoint: None,
            env: None,
            labels: None,
            ports: None,
            mounts: None,
            restart_policy: None,
            repull: false,
        };
        assert!(reject_agent_duplicate_values(&bare).is_ok());
        for body in [
            DuplicateBody {
                env: Some(vec![docker::EnvOut {
                    key: "MODE".into(),
                    value: "prod".into(),
                }]),
                ..bare.clone()
            },
            DuplicateBody {
                labels: Some(vec![docker::LabelOut {
                    key: "owner".into(),
                    value: "me".into(),
                }]),
                ..bare.clone()
            },
            DuplicateBody {
                mounts: Some(vec![docker::MountEdit {
                    source: "/srv/data".into(),
                    destination: "/data".into(),
                    mount_type: "bind".into(),
                    read_only: false,
                }]),
                ..bare.clone()
            },
        ] {
            let error = reject_agent_duplicate_values(&body).unwrap_err();
            assert_eq!(error.status, StatusCode::CONFLICT);
        }
    }

    #[test]
    fn agent_volume_listings_hide_host_mountpoints() {
        let volume = || docker::VolumeOut {
            name: "data".into(),
            driver: "local".into(),
            mountpoint: "/var/lib/docker/volumes/data/_data".into(),
            created: String::new(),
        };
        let mut items = vec![volume()];
        redact_volumes_for_agent(&agent(), &mut items);
        assert_eq!(items[0].mountpoint, "");
        let mut items = vec![volume()];
        redact_volumes_for_agent(&browser(), &mut items);
        assert_eq!(items[0].mountpoint, "/var/lib/docker/volumes/data/_data");
    }

    /// QA repro A through the handler gate: the policy file an older build left
    /// behind holds a stale Operate under a short id and a newer Locked under the
    /// full id. The agent's read and its action both refuse.
    #[tokio::test]
    async fn a_stale_grant_for_a_duplicate_id_form_does_not_open_a_locked_container() {
        let (state, dir) = stack_test_state();
        let full = "9f8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b4a39281706f5e4d3c2b1a0";
        let entries = vec![
            policy_entry(&full[..12], "web", access::State::Operate, 10),
            policy_entry(full, "web", access::State::Locked, 20),
        ];
        std::fs::write(
            dir.join("ai_policy.json"),
            serde_json::to_string(&entries).unwrap(),
        )
        .unwrap();
        let live = access::LiveAccess {
            name: "web".into(),
            id: full.into(),
            ..Default::default()
        };
        let value = access_for(&state, "endpoint-1", &full[..12], &live).await;
        assert_eq!(value.state, access::State::Locked);
        assert_eq!(
            require_access_read(&value).unwrap_err().status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            require_access_operate(&value).unwrap_err().status,
            StatusCode::FORBIDDEN
        );
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// QA repro B through the handler gate: the container was removed and
    /// recreated outside Pisces, so its name is back with a new id. The grant
    /// the operator set on the old id must not follow the name.
    #[tokio::test]
    async fn a_recreated_container_with_a_reused_name_starts_locked() {
        let (state, dir) = stack_test_state();
        access::remember_policy(
            &dir,
            policy_entry("aaa111", "web", access::State::Operate, 10),
        )
        .unwrap();
        let live = access::LiveAccess {
            name: "web".into(),
            id: "bbb222".into(),
            ..Default::default()
        };
        let value = access_for(&state, "endpoint-1", "bbb222", &live).await;
        assert_eq!(value.state, access::State::Locked);
        assert_eq!(
            require_access_read(&value).unwrap_err().status,
            StatusCode::FORBIDDEN
        );
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A forced lock still wins over a stored grant.
    #[tokio::test]
    async fn a_forced_lock_still_beats_a_stored_operate_grant() {
        let (state, dir) = stack_test_state();
        access::remember_policy(&dir, policy_entry("c1", "web", access::State::Operate, 10))
            .unwrap();
        let live = access::LiveAccess {
            name: "web".into(),
            id: "c1".into(),
            mount_sources: vec!["/var/run/docker.sock".into()],
            ..Default::default()
        };
        let value = access_for(&state, "endpoint-1", "c1", &live).await;
        assert_eq!(value.state, access::State::Locked);
        assert!(value.forced);
        assert_eq!(
            require_access_operate(&value).unwrap_err().status,
            StatusCode::FORBIDDEN
        );
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }
}
