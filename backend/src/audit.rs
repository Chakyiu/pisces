//! Append-only audit events for authenticated mutating API calls.
//!
//! The log stores route metadata only. Request bodies are never copied here, so
//! passwords, tokens, environment values, and compose files cannot enter this file.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::store::{new_id, replace_file};

const AUDIT_FILE: &str = "audit_events.json";
const AUDIT_MSG: &str = "The audit log could not be saved.";
const AUDIT_READ_MSG: &str = "The audit log could not be read.";

pub const ACTIONS: &[&str] = &[
    "ai-access.container.update",
    "ai-access.stack.update",
    "auth.login",
    "auth.logout",
    "container.create",
    "container.delete",
    "container.duplicate",
    "container.recreate",
    "container.restart",
    "container.settings",
    "container.start",
    "container.stop",
    "credential.issue",
    "credential.revoke",
    "endpoint.create",
    "endpoint.delete",
    "image.delete",
    "network.create",
    "network.delete",
    "proposal.confirm",
    "proposal.reject",
    "stack.create",
    "stack.delete",
    "stack.restart",
    "stack.start",
    "stack.stop",
    "stack.update",
    "volume.create",
    "volume.delete",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActorKind {
    Human,
    Ai,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Success,
    Failure,
    Queued,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionMode {
    Operator,
    Proposal,
    Immediate,
    Denied,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEvent {
    pub id: String,
    pub timestamp: u64,
    pub actor: String,
    pub actor_kind: ActorKind,
    pub action: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_type: Option<String>,
    // Never infer an execution mode for events from an older installation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_mode: Option<ExecutionMode>,
    pub outcome: Outcome,
}

#[derive(Serialize, Deserialize)]
struct AuditFile {
    version: u8,
    #[serde(default)]
    events: Vec<AuditEvent>,
}

static AUDIT_LOCK: Mutex<()> = Mutex::new(());

fn audit_guard() -> MutexGuard<'static, ()> {
    AUDIT_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

fn audit_path(dir: &Path) -> PathBuf {
    dir.join(AUDIT_FILE)
}

pub fn load_events(dir: &Path) -> Result<Vec<AuditEvent>, String> {
    let Ok(text) = fs::read_to_string(audit_path(dir)) else {
        return Ok(Vec::new());
    };
    let file: AuditFile = serde_json::from_str(&text).map_err(|_| AUDIT_READ_MSG.to_string())?;
    Ok(file.events)
}

fn save_events(dir: &Path, events: &[AuditEvent]) -> Result<(), String> {
    let file = AuditFile {
        version: 1,
        events: events.to_vec(),
    };
    let text = serde_json::to_string_pretty(&file).map_err(|_| AUDIT_MSG.to_string())?;
    let path = audit_path(dir);
    let tmp = path.with_file_name(format!(".audit-events.{}.tmp", new_id()));
    fs::write(&tmp, text).map_err(|_| AUDIT_MSG.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    replace_file(&tmp, &path).map_err(|_| AUDIT_MSG.to_string())
}

pub fn record(
    dir: &Path,
    timestamp: u64,
    actor: String,
    actor_kind: ActorKind,
    request: &RequestAction,
    mode: ExecutionMode,
    outcome: Outcome,
) -> Result<(), String> {
    let _guard = audit_guard();
    let mut events = load_events(dir)?;
    events.push(AuditEvent {
        id: format!("aud_{}", new_id()),
        timestamp,
        actor,
        actor_kind,
        action: request.action.to_string(),
        target: request.target.clone(),
        endpoint_id: request.endpoint_id.clone(),
        target_type: request.target_type.map(str::to_owned),
        execution_mode: Some(mode),
        outcome,
    });
    save_events(dir, &events)
}

pub struct RequestAction {
    pub action: &'static str,
    pub target: String,
    pub endpoint_id: Option<String>,
    pub target_type: Option<&'static str>,
}

// A failed request can contain an arbitrary path segment. Never treat a token,
// environment assignment or unvalidated request text as a resource identifier.
pub fn identifier(text: &str) -> String {
    if text.contains(crate::access::AGENT_PREFIX) || crate::docker::object_ref(text).is_err() {
        return "[redacted]".to_string();
    }
    text.to_string()
}

/// Map a mutating route to the stable action shown in the log. Values in the
/// target are path objects only; query strings and request bodies are excluded.
pub fn classify(method: &str, path: &str) -> Option<RequestAction> {
    if !matches!(method, "POST" | "PUT" | "DELETE" | "PATCH") {
        return None;
    }
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let rest = parts.get(1..)?;
    if parts.first() != Some(&"api") {
        return None;
    }
    let item = match (method, rest) {
        ("DELETE", ["session"]) => Some(("auth.logout", "session".to_string())),
        ("POST", ["endpoints"]) => Some(("endpoint.create", "endpoints".to_string())),
        ("DELETE", ["endpoints", id]) => Some(("endpoint.delete", decode(id))),
        ("POST", ["endpoints", id, "containers"]) => {
            Some(("container.create", format!("endpoint {}", decode(id))))
        }
        ("DELETE", ["endpoints", _, "containers", container]) => {
            Some(("container.delete", decode(container)))
        }
        ("POST", ["endpoints", _, "containers", container, "start"]) => {
            Some(("container.start", decode(container)))
        }
        ("POST", ["endpoints", _, "containers", container, "stop"]) => {
            Some(("container.stop", decode(container)))
        }
        ("POST", ["endpoints", _, "containers", container, "restart"]) => {
            Some(("container.restart", decode(container)))
        }
        ("PUT", ["endpoints", _, "containers", container, "settings"]) => {
            Some(("container.settings", decode(container)))
        }
        ("POST", ["endpoints", _, "containers", container, "duplicate"]) => {
            Some(("container.duplicate", decode(container)))
        }
        ("POST", ["endpoints", _, "containers", container, "recreate"]) => {
            Some(("container.recreate", decode(container)))
        }
        ("POST", ["endpoints", id, "stacks"]) => {
            Some(("stack.create", format!("endpoint {}", decode(id))))
        }
        ("PUT", ["endpoints", _, "stacks", project]) => Some(("stack.update", decode(project))),
        ("DELETE", ["endpoints", _, "stacks", project]) => Some(("stack.delete", decode(project))),
        ("POST", ["endpoints", _, "stacks", project, "start"]) => {
            Some(("stack.start", decode(project)))
        }
        ("POST", ["endpoints", _, "stacks", project, "stop"]) => {
            Some(("stack.stop", decode(project)))
        }
        ("POST", ["endpoints", _, "stacks", project, "restart"]) => {
            Some(("stack.restart", decode(project)))
        }
        ("DELETE", ["endpoints", _, "images", image]) => Some(("image.delete", decode(image))),
        ("POST", ["endpoints", id, "volumes"]) => {
            Some(("volume.create", format!("endpoint {}", decode(id))))
        }
        ("DELETE", ["endpoints", _, "volumes", name]) => Some(("volume.delete", decode(name))),
        ("POST", ["endpoints", id, "networks"]) => {
            Some(("network.create", format!("endpoint {}", decode(id))))
        }
        ("DELETE", ["endpoints", _, "networks", name]) => Some(("network.delete", decode(name))),
        ("POST", ["agent", "credential"]) | ("POST", ["agent", "credentials"]) => {
            Some(("credential.issue", "agent credentials".to_string()))
        }
        ("DELETE", ["agent", "credentials", id]) => Some(("credential.revoke", decode(id))),
        ("PUT", ["ai-access", _, container]) => {
            Some(("ai-access.container.update", decode(container)))
        }
        ("PUT", ["ai-access", "stacks", _, project]) => {
            Some(("ai-access.stack.update", decode(project)))
        }
        ("POST", ["proposals", id, "confirm"]) => Some(("proposal.confirm", decode(id))),
        ("POST", ["proposals", id, "reject"]) => Some(("proposal.reject", decode(id))),
        _ => None,
    }?;
    let endpoint_id = match rest {
        ["endpoints", id, ..] | ["ai-access", id, _] | ["ai-access", "stacks", id, _] => {
            Some(identifier(&decode(id)))
        }
        _ => None,
    };
    let target_type = item
        .0
        .strip_prefix("ai-access.")
        .unwrap_or(item.0)
        .split('.')
        .next()
        .filter(|kind| matches!(*kind, "container" | "stack"));
    Some(RequestAction {
        action: item.0,
        target: item.1,
        endpoint_id,
        target_type,
    })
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

    #[test]
    fn classifies_mutating_routes_without_reading_bodies() {
        let stop = classify(
            "POST",
            "/api/endpoints/local/containers/invoice%20worker/stop",
        )
        .unwrap();
        assert_eq!(stop.action, "container.stop");
        assert_eq!(stop.target, "invoice worker");
        assert_eq!(
            classify("PUT", "/api/endpoints/local/stacks/payments")
                .unwrap()
                .action,
            "stack.update"
        );
        assert_eq!(
            classify("POST", "/api/proposals/prp_1/confirm")
                .unwrap()
                .action,
            "proposal.confirm"
        );
        assert!(classify("GET", "/api/endpoints/local/containers/x/stop").is_none());
        assert!(classify("POST", "/api/unknown").is_none());
    }

    #[test]
    fn records_and_reads_events() {
        let dir = std::env::temp_dir().join(format!("pisces-audit-{}", new_id()));
        fs::create_dir_all(&dir).unwrap();
        record(
            &dir,
            10,
            "operator".into(),
            ActorKind::Human,
            &classify("POST", "/api/endpoints/local/containers/worker/stop").unwrap(),
            ExecutionMode::Operator,
            Outcome::Success,
        )
        .unwrap();
        let events = load_events(&dir).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].actor, "operator");
        assert_eq!(events[0].actor_kind, ActorKind::Human);
        assert_eq!(events[0].outcome, Outcome::Success);
    }
}
