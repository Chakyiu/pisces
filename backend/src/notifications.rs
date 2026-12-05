//! Server-side notification history and card state.
//!
//! Notices store operational metadata only. Request bodies are never copied here,
//! so credentials, environment values, and Compose contents cannot enter this file.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::audit::Outcome;
use crate::docker;
use crate::store::{new_id, replace_file, Store};

const FILE: &str = "notifications.json";
const READ_MSG: &str = "The notification history could not be read.";
const WRITE_MSG: &str = "The notification history could not be saved.";
pub const RETENTION_SECS: u64 = 30 * 24 * 60 * 60;
const DEDUPE_WINDOW_SECS: u64 = 15 * 60;
const POLL_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Success,
    Info,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeType {
    ActionResult,
    DockerState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClearReason {
    Manual,
    Expired,
    Opened,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    pub id: String,
    pub created_at: u64,
    pub expires_at: u64,
    pub severity: Severity,
    #[serde(rename = "type")]
    pub kind: NoticeType,
    pub title: String,
    pub body: String,
    pub endpoint_id: String,
    pub endpoint_name: String,
    pub resource_type: String,
    pub resource_id: String,
    pub resource_name: String,
    pub href: String,
    pub cleared_at: Option<u64>,
    pub cleared_reason: Option<ClearReason>,
    pub occurrence_count: u64,
    pub last_occurred_at: u64,
    #[serde(default)]
    pub dedupe_key: String,
}

#[derive(Clone, Debug)]
pub struct NewNotification {
    pub severity: Severity,
    pub kind: NoticeType,
    pub title: String,
    pub body: String,
    pub endpoint_id: String,
    pub endpoint_name: String,
    pub resource_type: String,
    pub resource_id: String,
    pub resource_name: String,
    pub href: String,
    pub dedupe_key: String,
}

#[derive(Serialize, Deserialize)]
struct NotificationFile {
    version: u8,
    #[serde(default)]
    events: Vec<Notification>,
}

static LOCK: Mutex<()> = Mutex::new(());

fn guard() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn path(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

pub fn load(dir: &Path) -> Result<Vec<Notification>, String> {
    let Ok(text) = fs::read_to_string(path(dir)) else {
        return Ok(Vec::new());
    };
    let file: NotificationFile = serde_json::from_str(&text).map_err(|_| READ_MSG.to_string())?;
    Ok(file.events)
}

fn save(dir: &Path, events: &[Notification]) -> Result<(), String> {
    let file = NotificationFile {
        version: 1,
        events: events.to_vec(),
    };
    let text = serde_json::to_string_pretty(&file).map_err(|_| WRITE_MSG.to_string())?;
    let target = path(dir);
    let tmp = target.with_file_name(format!(".notifications.{}.tmp", new_id()));
    fs::write(&tmp, text).map_err(|_| WRITE_MSG.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    replace_file(&tmp, &target).map_err(|_| WRITE_MSG.to_string())
}

pub fn prune_expired(dir: &Path, now: u64) -> Result<usize, String> {
    let _guard = guard();
    let events = load(dir)?;
    let before = events.len();
    let kept: Vec<Notification> = events
        .into_iter()
        .filter(|item| item.expires_at > now)
        .collect();
    let dropped = before.saturating_sub(kept.len());
    if dropped > 0 {
        save(dir, &kept)?;
    }
    Ok(dropped)
}

pub fn list(dir: &Path, now: u64) -> Result<Vec<Notification>, String> {
    prune_expired(dir, now)?;
    let mut items = load(dir)?;
    items.retain(|item| item.expires_at > now);
    items.sort_by_key(|item| std::cmp::Reverse(item.last_occurred_at));
    Ok(items)
}

pub fn record(dir: &Path, notice: NewNotification, now: u64) -> Result<Notification, String> {
    let _guard = guard();
    let mut events = load(dir)?;
    events.retain(|item| item.expires_at > now);

    if notice.kind == NoticeType::DockerState && !notice.dedupe_key.is_empty() {
        if let Some(existing) = events.iter_mut().find(|item| {
            item.dedupe_key == notice.dedupe_key
                && now.saturating_sub(item.last_occurred_at) <= DEDUPE_WINDOW_SECS
        }) {
            existing.occurrence_count = existing.occurrence_count.saturating_add(1);
            existing.last_occurred_at = now;
            existing.title = notice.title;
            existing.body = notice.body;
            existing.endpoint_id = notice.endpoint_id;
            existing.endpoint_name = notice.endpoint_name;
            existing.resource_type = notice.resource_type;
            existing.resource_id = notice.resource_id;
            existing.resource_name = notice.resource_name;
            existing.href = notice.href;
            let item = existing.clone();
            save(dir, &events)?;
            return Ok(item);
        }
    }

    let item = Notification {
        id: format!("ntf_{}", new_id()),
        created_at: now,
        expires_at: now.saturating_add(RETENTION_SECS),
        severity: notice.severity,
        kind: notice.kind,
        title: notice.title,
        body: notice.body,
        endpoint_id: notice.endpoint_id,
        endpoint_name: notice.endpoint_name,
        resource_type: notice.resource_type,
        resource_id: notice.resource_id,
        resource_name: notice.resource_name,
        href: notice.href,
        cleared_at: None,
        cleared_reason: None,
        occurrence_count: 1,
        last_occurred_at: now,
        dedupe_key: notice.dedupe_key,
    };
    events.push(item.clone());
    save(dir, &events)?;
    Ok(item)
}

pub fn clear(
    dir: &Path,
    id: &str,
    reason: ClearReason,
    now: u64,
) -> Result<Option<Notification>, String> {
    let _guard = guard();
    let mut events = load(dir)?;
    let Some(existing) = events.iter_mut().find(|item| item.id == id && item.expires_at > now) else {
        return Ok(None);
    };
    existing.cleared_at = Some(now);
    existing.cleared_reason = Some(reason);
    let item = existing.clone();
    save(dir, &events)?;
    Ok(Some(item))
}

/// Build an action-result notice from the same route metadata the audit log
/// persists. Values are path objects and outcome only; request bodies stay out.
pub fn action_notice(
    action: &str,
    target: &str,
    outcome: Outcome,
    path: &str,
    endpoints: &[(String, String)],
) -> Option<NewNotification> {
    let success = outcome == Outcome::Success;
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let endpoint_id = if parts.get(1) == Some(&"endpoints") {
        decode(parts.get(2).copied().unwrap_or_default())
    } else {
        String::new()
    };
    let endpoint_name = if endpoint_id.is_empty() {
        "Pisces".to_string()
    } else {
        endpoints
            .iter()
            .find(|(id, _)| id == &endpoint_id)
            .map(|(_, name)| name.clone())
            .unwrap_or_else(|| endpoint_id.clone())
    };

    let (resource_type, resource_id, resource_name, href) = match action {
        "endpoint.create" | "endpoint.delete" => (
            "endpoint".to_string(),
            endpoint_id.clone(),
            if target == "endpoints" { "Endpoint" } else { target }.to_string(),
            "/home".to_string(),
        ),
        "container.create" => (
            "container".to_string(),
            String::new(),
            "New container".to_string(),
            format!("/e/{}/containers", segment(&endpoint_id)),
        ),
        "container.delete" | "container.start" | "container.stop" | "container.restart"
        | "container.settings" | "container.duplicate" | "container.recreate" => {
            let raw = decode(parts.get(4).copied().unwrap_or(target));
            (
                "container".to_string(),
                raw.clone(),
                raw.clone(),
                format!("/e/{}/containers/{}", segment(&endpoint_id), segment(&raw)),
            )
        }
        "stack.create" => (
            "stack".to_string(),
            String::new(),
            "New stack".to_string(),
            format!("/e/{}/stacks", segment(&endpoint_id)),
        ),
        "stack.update" | "stack.delete" | "stack.start" | "stack.stop" | "stack.restart" => {
            let raw = decode(parts.get(4).copied().unwrap_or(target));
            (
                "stack".to_string(),
                raw.clone(),
                raw.clone(),
                format!("/e/{}/stacks/{}", segment(&endpoint_id), segment(&raw)),
            )
        }
        "image.delete" => {
            let raw = decode(parts.get(4).copied().unwrap_or(target));
            (
                "image".to_string(),
                raw.clone(),
                raw,
                format!("/e/{}/images", segment(&endpoint_id)),
            )
        }
        "volume.create" => (
            "volume".to_string(),
            String::new(),
            "New volume".to_string(),
            format!("/e/{}/volumes", segment(&endpoint_id)),
        ),
        "volume.delete" => {
            let raw = decode(parts.get(4).copied().unwrap_or(target));
            (
                "volume".to_string(),
                raw.clone(),
                raw,
                format!("/e/{}/volumes", segment(&endpoint_id)),
            )
        }
        "network.create" => (
            "network".to_string(),
            String::new(),
            "New network".to_string(),
            format!("/e/{}/networks", segment(&endpoint_id)),
        ),
        "network.delete" => {
            let raw = decode(parts.get(4).copied().unwrap_or(target));
            (
                "network".to_string(),
                raw.clone(),
                raw,
                format!("/e/{}/networks", segment(&endpoint_id)),
            )
        }
        "proposal.confirm" | "proposal.reject" => (
            "proposal".to_string(),
            target.to_string(),
            target.to_string(),
            "/ai-access/proposals".to_string(),
        ),
        _ => return None,
    };

    let title = action_title(action, success)?;
    let body = action_body(action, success, &resource_name, &endpoint_name);
    Some(NewNotification {
        severity: if success { Severity::Success } else { Severity::Error },
        kind: NoticeType::ActionResult,
        title,
        body,
        endpoint_id,
        endpoint_name,
        resource_type,
        resource_id,
        resource_name,
        href,
        dedupe_key: String::new(),
    })
}

fn action_title(action: &str, success: bool) -> Option<String> {
    let title = match (action, success) {
        ("endpoint.create", true) => "Endpoint added",
        ("endpoint.create", false) => "Endpoint add failed",
        ("endpoint.delete", true) => "Endpoint removed",
        ("endpoint.delete", false) => "Endpoint remove failed",
        ("container.create", true) => "Container created",
        ("container.create", false) => "Container create failed",
        ("container.delete", true) => "Container removed",
        ("container.delete", false) => "Container remove failed",
        ("container.start", true) => "Container started",
        ("container.start", false) => "Container start failed",
        ("container.stop", true) => "Container stopped",
        ("container.stop", false) => "Container stop failed",
        ("container.restart", true) => "Container restarted",
        ("container.restart", false) => "Container restart failed",
        ("container.settings", true) => "Container settings saved",
        ("container.settings", false) => "Container settings failed",
        ("container.duplicate", true) => "Container duplicated",
        ("container.duplicate", false) => "Container duplicate failed",
        ("container.recreate", true) => "Container recreated",
        ("container.recreate", false) => "Container recreate failed",
        ("stack.create", true) | ("stack.update", true) => "Stack applied",
        ("stack.create", false) | ("stack.update", false) => "Stack apply failed",
        ("stack.delete", true) => "Stack deleted",
        ("stack.delete", false) => "Stack delete failed",
        ("stack.start", true) => "Stack started",
        ("stack.start", false) => "Stack start failed",
        ("stack.stop", true) => "Stack stopped",
        ("stack.stop", false) => "Stack stop failed",
        ("stack.restart", true) => "Stack restarted",
        ("stack.restart", false) => "Stack restart failed",
        ("image.delete", true) => "Image removed",
        ("image.delete", false) => "Image remove failed",
        ("volume.create", true) => "Volume created",
        ("volume.create", false) => "Volume create failed",
        ("volume.delete", true) => "Volume removed",
        ("volume.delete", false) => "Volume remove failed",
        ("network.create", true) => "Network created",
        ("network.create", false) => "Network create failed",
        ("network.delete", true) => "Network removed",
        ("network.delete", false) => "Network remove failed",
        ("proposal.confirm", true) => "Proposal approved",
        ("proposal.confirm", false) => "Proposal approval failed",
        ("proposal.reject", true) => "Proposal rejected",
        ("proposal.reject", false) => "Proposal rejection failed",
        _ => return None,
    };
    Some(title.to_string())
}

fn action_body(action: &str, success: bool, resource: &str, endpoint: &str) -> String {
    match (action, success) {
        ("container.start", true) => format!("{resource} is running on {endpoint}."),
        ("container.start", false) => format!("{resource} could not be started on {endpoint}."),
        ("container.stop", true) => format!("{resource} is stopped on {endpoint}."),
        ("container.stop", false) => format!("{resource} could not be stopped on {endpoint}."),
        ("container.restart", true) => format!("{resource} was restarted on {endpoint}."),
        ("container.restart", false) => format!("{resource} could not be restarted on {endpoint}."),
        ("container.delete", true) => format!("{resource} was removed from {endpoint}."),
        ("container.delete", false) => format!("{resource} could not be removed from {endpoint}."),
        ("container.settings", true) => format!("Settings for {resource} were saved on {endpoint}."),
        ("container.settings", false) => format!("Settings for {resource} could not be saved on {endpoint}."),
        ("container.duplicate", true) => format!("{resource} was duplicated on {endpoint}."),
        ("container.duplicate", false) => format!("{resource} could not be duplicated on {endpoint}."),
        ("container.recreate", true) => format!("{resource} was recreated on {endpoint}."),
        ("container.recreate", false) => format!("{resource} could not be recreated on {endpoint}."),
        ("container.create", true) => format!("A container was created on {endpoint}."),
        ("container.create", false) => format!("A container could not be created on {endpoint}."),
        ("stack.create", true) | ("stack.update", true) => format!("{resource} was applied on {endpoint}."),
        ("stack.create", false) | ("stack.update", false) => format!("{resource} could not be applied on {endpoint}."),
        ("stack.delete", true) => format!("{resource} was deleted from {endpoint}."),
        ("stack.delete", false) => format!("{resource} could not be deleted from {endpoint}."),
        ("stack.start", true) => format!("{resource} was started on {endpoint}."),
        ("stack.start", false) => format!("{resource} could not be started on {endpoint}."),
        ("stack.stop", true) => format!("{resource} was stopped on {endpoint}."),
        ("stack.stop", false) => format!("{resource} could not be stopped on {endpoint}."),
        ("stack.restart", true) => format!("{resource} was restarted on {endpoint}."),
        ("stack.restart", false) => format!("{resource} could not be restarted on {endpoint}."),
        ("endpoint.create", true) => "The endpoint was added.".to_string(),
        ("endpoint.create", false) => "The endpoint could not be added.".to_string(),
        ("endpoint.delete", true) => format!("{resource} was removed from Pisces."),
        ("endpoint.delete", false) => format!("{resource} could not be removed from Pisces."),
        ("image.delete", true) => format!("{resource} was removed from {endpoint}."),
        ("image.delete", false) => format!("{resource} could not be removed from {endpoint}."),
        ("volume.create", true) => format!("A volume was created on {endpoint}."),
        ("volume.create", false) => format!("A volume could not be created on {endpoint}."),
        ("volume.delete", true) => format!("{resource} was removed from {endpoint}."),
        ("volume.delete", false) => format!("{resource} could not be removed from {endpoint}."),
        ("network.create", true) => format!("A network was created on {endpoint}."),
        ("network.create", false) => format!("A network could not be created on {endpoint}."),
        ("network.delete", true) => format!("{resource} was removed from {endpoint}."),
        ("network.delete", false) => format!("{resource} could not be removed from {endpoint}."),
        ("proposal.confirm", true) => format!("Proposal {resource} was approved."),
        ("proposal.confirm", false) => format!("Proposal {resource} could not be approved."),
        ("proposal.reject", true) => format!("Proposal {resource} was rejected."),
        ("proposal.reject", false) => format!("Proposal {resource} could not be rejected."),
        (_, true) => format!("{resource} changed on {endpoint}."),
        (_, false) => format!("{resource} could not be changed on {endpoint}."),
    }
}

fn docker_notice(
    endpoint_id: &str,
    endpoint_name: &str,
    resource_type: &str,
    resource_id: &str,
    resource_name: &str,
    state: &str,
) -> Option<NewNotification> {
    let (severity, title, body) = match (resource_type, state) {
        ("endpoint", "up") => (
            Severity::Success,
            "Endpoint is up".to_string(),
            format!("{resource_name} is reachable."),
        ),
        ("endpoint", "down") => (
            Severity::Error,
            "Endpoint is down".to_string(),
            format!("{resource_name} is not reachable."),
        ),
        ("container", "running") => (
            Severity::Info,
            "Container running".to_string(),
            format!("{resource_name} is running."),
        ),
        ("container", "stopped") => (
            Severity::Warning,
            "Container stopped unexpectedly".to_string(),
            format!("{resource_name} stopped outside Pisces."),
        ),
        ("container", "dead") => (
            Severity::Error,
            "Container dead".to_string(),
            format!("{resource_name} is dead."),
        ),
        ("container", "removed") => (
            Severity::Warning,
            "Container removed".to_string(),
            format!("{resource_name} was removed."),
        ),
        _ => return None,
    };
    let href = if resource_type == "container" {
        format!("/e/{}/containers/{}", segment(endpoint_id), segment(resource_id))
    } else {
        format!("/e/{}", segment(endpoint_id))
    };
    Some(NewNotification {
        severity,
        kind: NoticeType::DockerState,
        title,
        body,
        endpoint_id: endpoint_id.to_string(),
        endpoint_name: endpoint_name.to_string(),
        resource_type: resource_type.to_string(),
        resource_id: resource_id.to_string(),
        resource_name: resource_name.to_string(),
        href,
        dedupe_key: format!("{endpoint_id}:{resource_type}:{resource_id}:{state}"),
    })
}

fn normalized_state(state: &str) -> &str {
    match state {
        "exited" | "stopped" => "stopped",
        other => other,
    }
}

fn recent_resource_action(data_dir: &Path, notice: &NewNotification, now: u64) -> bool {
    if notice.resource_type != "container" {
        return false;
    }
    let Ok(events) = load(data_dir) else {
        return false;
    };
    events.iter().any(|item| {
        item.kind == NoticeType::ActionResult
            && item.severity == Severity::Success
            && now.saturating_sub(item.last_occurred_at) <= 10
            && matches!(item.resource_type.as_str(), "container" | "stack")
    })
}

/// Poll the local engine and persist state changes the console already surfaces.
/// The first successful sample is the baseline, so restarting Pisces does not
/// flood the card stack with the existing world.
pub fn spawn_docker_watcher(data_dir: PathBuf, store: Arc<Mutex<Store>>) {
    tokio::spawn(async move {
        let mut engine_up: Option<bool> = None;
        let mut containers: HashMap<String, (String, String)> = HashMap::new();
        let mut containers_ready = false;
        loop {
            let now = crate::access::now();
            if let Err(message) = prune_expired(&data_dir, now) {
                eprintln!("notifications: {message}");
            }
            let endpoints: Vec<(String, String)> = store
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .list()
                .into_iter()
                .filter(|endpoint| endpoint.kind == "docker")
                .map(|endpoint| (endpoint.id, endpoint.name))
                .collect();
            if endpoints.is_empty() {
                tokio::time::sleep(POLL_INTERVAL).await;
                continue;
            }

            let up = docker::engine_up().await;
            if let Some(was_up) = engine_up {
                if was_up != up {
                    for (endpoint_id, endpoint_name) in &endpoints {
                        if let Some(notice) = docker_notice(
                            endpoint_id,
                            endpoint_name,
                            "endpoint",
                            endpoint_id,
                            endpoint_name,
                            if up { "up" } else { "down" },
                        ) {
                            if let Err(message) = record(&data_dir, notice, now) {
                                eprintln!("notifications: {message}");
                            }
                        }
                    }
                }
            }
            engine_up = Some(up);

            if up {
                if let Ok(listed) = docker::list_containers("", "").await {
                    let mut current: HashMap<String, (String, String)> = HashMap::new();
                    for container in listed {
                        current.insert(
                            container.id,
                            (normalized_state(&container.state).to_string(), container.name),
                        );
                    }
                    if containers_ready {
                        let Some((endpoint_id, endpoint_name)) = endpoints.first() else {
                            tokio::time::sleep(POLL_INTERVAL).await;
                            continue;
                        };
                        for (id, (state, name)) in &current {
                            let changed = containers.get(id).map_or(true, |(old, _)| old != state);
                            if changed {
                                if let Some(notice) = docker_notice(
                                    endpoint_id,
                                    endpoint_name,
                                    "container",
                                    id,
                                    name,
                                    state,
                                ) {
                                    if !recent_resource_action(&data_dir, &notice, now) {
                                        if let Err(message) = record(&data_dir, notice, now) {
                                            eprintln!("notifications: {message}");
                                        }
                                    }
                                }
                            }
                        }
                        for (id, (_, name)) in &containers {
                            if !current.contains_key(id) {
                                if let Some(notice) = docker_notice(
                                    endpoint_id,
                                    endpoint_name,
                                    "container",
                                    id,
                                    name,
                                    "removed",
                                ) {
                                    if !recent_resource_action(&data_dir, &notice, now) {
                                        if let Err(message) = record(&data_dir, notice, now) {
                                            eprintln!("notifications: {message}");
                                        }
                                    }
                                }
                            }
                        }
                    }
                    containers = current;
                    containers_ready = true;
                }
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    });
}

pub fn segment(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        std::env::temp_dir().join(format!("pisces-notices-{}", new_id()))
    }

    fn notice(key: &str) -> NewNotification {
        NewNotification {
            severity: Severity::Warning,
            kind: NoticeType::DockerState,
            title: "Container stopped unexpectedly".into(),
            body: "worker stopped.".into(),
            endpoint_id: "e1".into(),
            endpoint_name: "local".into(),
            resource_type: "container".into(),
            resource_id: "c1".into(),
            resource_name: "worker".into(),
            href: "/e/e1/containers/c1".into(),
            dedupe_key: key.into(),
        }
    }

    #[test]
    fn dedupes_state_repeats_inside_fifteen_minutes() {
        let dir = dir();
        fs::create_dir_all(&dir).unwrap();
        record(&dir, notice("key"), 1_000).unwrap();
        let second = record(&dir, notice("key"), 1_100).unwrap();
        assert_eq!(second.occurrence_count, 2);
        assert_eq!(list(&dir, 1_100).unwrap().len(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn clears_cards_without_hiding_history_and_prunes_expired_rows() {
        let dir = dir();
        fs::create_dir_all(&dir).unwrap();
        let item = record(&dir, notice("key"), 1_000).unwrap();
        let cleared = clear(&dir, &item.id, ClearReason::Manual, 1_100).unwrap().unwrap();
        assert_eq!(cleared.cleared_reason, Some(ClearReason::Manual));
        assert_eq!(list(&dir, 1_100).unwrap().len(), 1);
        assert_eq!(list(&dir, 1_000 + RETENTION_SECS + 1).unwrap().len(), 0);
        assert_eq!(load(&dir).unwrap().len(), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn builds_action_notice_from_route_metadata_only() {
        let notice = action_notice(
            "container.start",
            "worker",
            Outcome::Success,
            "/api/endpoints/local/containers/worker/start",
            &[("local".into(), "production-edge".into())],
        )
        .unwrap();
        assert_eq!(notice.title, "Container started");
        assert_eq!(notice.resource_type, "container");
        assert_eq!(notice.href, "/e/local/containers/worker");
        assert_eq!(notice.body, "worker is running on production-edge.");
    }
}
