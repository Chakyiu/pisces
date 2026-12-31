//! Real HTTP router and bearer middleware with a private Docker socket, CLI
//! and store. No host daemon, operator account or environment is used.
use super::*;
use access::State::{Immediate, Locked, Operate, Read};
use serde_json::{json, Value};
use std::fs;
use tower::ServiceExt;

const ENDPOINT: &str = "endpoint-1";
const UNKNOWN: &str = "Completion unverified. Check the resource before retrying.";

#[derive(Default)]
struct Engine {
    writes: Vec<String>,
    privileged: bool,
    broken: bool,
    replaced: bool,
    fail_at: Option<usize>,
    running: bool,
    members_changed: bool,
}

impl Engine {
    fn respond(&mut self, req: Request) -> Response {
        let path = req.uri().path().split("/containers/").last().unwrap();
        if req.method() == "GET" {
            if path == "json" {
                let state = if self.running { "running" } else { "exited" };
                let member = if self.members_changed { "c" } else { "b" };
                return Json(json!([
                    {"Id":"a", "State":state, "Labels":{"com.docker.compose.project":"web","com.docker.compose.service":"app"}},
                    {"Id":member, "State":state, "Labels":{"com.docker.compose.project":"web","com.docker.compose.service":"db"}},
                ])).into_response();
            }
            let id = path.strip_suffix("/json").unwrap();
            if self.broken {
                return Json(json!({"HostConfig":{}})).into_response();
            }
            let member = if self.members_changed { "c" } else { "b" };
            return Json(json!({
                "Id":if self.replaced { "different" } else { id },
                "Name":format!("/{id}"),
                "HostConfig":{"Privileged": self.privileged && id == member},
                "Config":{"Image":"nginx","Env":["PASSWORD=private-value"]}
            }))
            .into_response();
        }
        self.writes.push(path.into());
        if self.fail_at == Some(self.writes.len()) {
            return (
                StatusCode::CONFLICT,
                Json(json!({"message":"PASSWORD=private-value"})),
            )
                .into_response();
        }
        StatusCode::NO_CONTENT.into_response()
    }
}

struct Fixture {
    state: AppState,
    engine: Arc<Mutex<Engine>>,
    app: Router,
    cli: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Option<Self> {
        let listener = console_tests::isolated_engine()?;
        let (mut state, _) = console_tests::stack_test_state();
        state.auth.jwt_secret = "isolated-test-session-signing-value".into();
        let engine = Arc::new(Mutex::new(Engine::default()));
        let mock = engine.clone();
        let api = Router::new()
            .fallback(move |req: Request| async move { mock.lock().unwrap().respond(req) });
        tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
        let app = router(state.clone());
        Some(Self {
            state,
            engine,
            app,
            cli: std::env::var_os("PATH").unwrap().into(),
        })
    }

    fn issue(&self, capability: access::State) -> access::IssuedCredential {
        access::issue_credential(
            &self.state.data_dir,
            "operator",
            access::now(),
            access::IssueParams {
                capability,
                ..Default::default()
            },
        )
        .unwrap()
    }

    async fn send(&self, secret: &str, method: &str, path: &str, body: &str) -> (u16, Value) {
        let uri = if path.starts_with("/api/") {
            path.to_string()
        } else {
            format!("/api/endpoints/{ENDPOINT}/{path}")
        };
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json");
        let request = if secret.is_empty() {
            request.header(
                header::COOKIE,
                format!(
                    "{}={}",
                    auth::COOKIE,
                    auth::issue_token(&self.state.auth).unwrap()
                ),
            )
        } else {
            request.header(header::AUTHORIZATION, format!("Bearer {secret}"))
        };
        let res = self
            .app
            .clone()
            .oneshot(request.body(Body::from(body.to_owned())).unwrap())
            .await
            .unwrap();
        let status = res.status().as_u16();
        let bytes = axum::body::to_bytes(res.into_body(), 65536).await.unwrap();
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, json)
    }

    async fn grant(&self, stack: bool, policy: access::State) {
        self.grant_target(stack, if stack { "web" } else { "a" }, policy)
            .await;
    }

    async fn grant_target(&self, stack: bool, id: &str, policy: access::State) {
        let path = if stack {
            format!("/api/ai-access/stacks/endpoint-1/{id}")
        } else {
            format!("/api/ai-access/endpoint-1/{id}")
        };
        let (status, _) = self
            .send("", "PUT", &path, &json!({"state":policy}).to_string())
            .await;
        assert_eq!(status, 204);
    }

    fn proposals(&self) -> Vec<access::Proposal> {
        access::load_proposals(&self.state.data_dir).unwrap()
    }

    fn latest(&self) -> AuditEvent {
        audit::load_events(&self.state.data_dir)
            .unwrap()
            .pop()
            .unwrap()
    }

    async fn wait_for_dispatch(&self) {
        // While the test holds a shared guard, Tokio's fair RwLock refuses
        // another reader only once the exclusive writer has actually queued.
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.state.docker_writes.try_read().is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("agent did not reach the serialization barrier");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.state.data_dir).unwrap();
    }
}

#[tokio::test]
async fn bearer_matrix_and_operator_confirmation() {
    let Some(f) = Fixture::new() else { return };
    for (capability, statuses) in [
        (Locked, [403, 403, 403, 403]),
        (Read, [403, 403, 403, 403]),
        (Operate, [403, 403, 202, 202]),
        (Immediate, [403, 403, 202, 200]),
    ] {
        let agent = f.issue(capability);
        for (policy, expected) in [Locked, Read, Operate, Immediate].into_iter().zip(statuses) {
            f.grant(false, policy).await;
            let (status, detail) = f
                .send(&agent.secret, "GET", "containers/a/config", "")
                .await;
            assert_eq!(
                status,
                if policy == Locked || capability == Locked {
                    403
                } else {
                    200
                }
            );
            assert!(!detail.to_string().contains("private-value"));
            for (stack, target) in [(false, "containers/a"), (true, "stacks/web")] {
                if stack {
                    f.grant(true, policy).await;
                }
                let (status, reply) = f
                    .send(&agent.secret, "POST", &format!("{target}/restart"), "")
                    .await;
                assert_eq!(status, expected, "{capability:?} {policy:?}: {reply}");
                let log = f.latest();
                assert_eq!(log.actor, agent.view.id);
                assert_eq!(log.endpoint_id.as_deref(), Some(ENDPOINT));
                assert_eq!(log.target, if stack { "web" } else { "a" });
                assert_eq!(
                    log.target_type.as_deref(),
                    Some(if stack { "stack" } else { "container" })
                );
                assert_eq!(
                    log.execution_mode,
                    Some(match status {
                        202 => {
                            assert_eq!(log.outcome, Outcome::Queued);
                            assert_eq!(reply["status"], "pending");
                            assert!(reply["id"].as_str().unwrap().starts_with("prp_"));
                            ExecutionMode::Proposal
                        }
                        200 => ExecutionMode::Immediate,
                        _ => ExecutionMode::Denied,
                    })
                );
            }
        }
    }
    assert_eq!(f.engine.lock().unwrap().writes.len(), 3);
    let pending = f.proposals();
    assert_eq!(pending.len(), 6);
    assert!(pending.iter().all(
        |p| p.status == access::ProposalStatus::Pending && p.expires_at - p.created_at == 3600
    ));
    let confirm = format!("/api/proposals/{}/confirm", pending[0].id);
    assert_eq!(f.send("", "POST", &confirm, "").await.0, 200);
    let log = f.latest();
    assert_eq!(log.actor, "test");
    assert_eq!(log.execution_mode, Some(ExecutionMode::Operator));
    assert_eq!(log.target, "a");
    f.grant(false, Locked).await;
    assert_eq!(f.send("", "POST", "containers/a/restart", "").await.0, 204);
}

#[tokio::test]
async fn lifecycle_is_existing_only_on_both_stack_paths() {
    let Some(f) = Fixture::new() else { return };
    let secret = f.issue(Immediate).secret;
    f.grant(false, Immediate).await;
    f.grant(true, Immediate).await;
    for (target, managed) in [
        ("containers/a", false),
        ("stacks/web", false),
        ("stacks/web", true),
    ] {
        if managed {
            let store = lock(&f.state);
            store
                .stage_stack_file(
                    ENDPOINT,
                    "web",
                    "services: {app: {image: nginx}, db: {image: postgres}}",
                )
                .unwrap();
            store
                .stage_stack_env(ENDPOINT, "web", "PASSWORD=secret-env")
                .unwrap();
            store.commit_stack_file(ENDPOINT, "web", true).unwrap();
        }
        for action in ["start", "stop", "restart"] {
            f.engine.lock().unwrap().running = action != "start";
            let (status, reply) = f
                .send(&secret, "POST", &format!("{target}/{action}"), "")
                .await;
            assert_eq!(status, 200, "{reply}");
            assert_eq!(reply["status"], "applied");
            assert_eq!(reply["endpointId"], ENDPOINT);
            assert_eq!(reply["message"], "Applied without operator approval.");
            assert_eq!(reply.as_object().unwrap().len(), 5);
            if target == "containers/a" {
                assert_eq!(reply["action"], action);
                assert_eq!(reply["containerId"], "a");
            } else {
                assert_eq!(reply["action"], format!("stack-{action}"));
                assert_eq!(reply["project"], "web");
            }
            assert_eq!(f.latest().outcome, Outcome::Success);
            assert!(f.proposals().is_empty());
        }
        // Ordinary per-container locks do not block the stack grant.
        f.grant(false, Locked).await;
    }
    assert_eq!(
        f.engine.lock().unwrap().writes,
        [
            "a/start",
            "a/stop",
            "a/restart",
            "a/start",
            "b/start",
            "a/stop",
            "b/stop",
            "a/restart",
            "b/restart"
        ]
    );
    let calls = fs::read_to_string(f.cli.join("compose-calls")).unwrap();
    assert_eq!(
        calls
            .lines()
            .map(|s| s.split_whitespace().last().unwrap())
            .collect::<Vec<_>>(),
        ["start", "stop", "restart"]
    );
    assert!(
        !calls.contains("--pull")
            && !calls.contains("--remove-orphans")
            && !calls.contains("--force-recreate")
    );
    fs::write(f.cli.join("fail"), "").unwrap();
    let (status, reply) = f.send(&secret, "POST", "stacks/web/restart", "").await;
    assert_eq!(status, 502);
    assert_eq!(reply["error"]["message"], UNKNOWN);
    assert_eq!(f.latest().outcome, Outcome::Unknown);
    assert_eq!(
        fs::read_to_string(f.cli.join("compose-calls"))
            .unwrap()
            .lines()
            .count(),
        4
    );
    assert!(f.proposals().is_empty());
}

#[tokio::test]
async fn other_writes_require_review_or_are_denied() {
    let Some(f) = Fixture::new() else { return };
    let secret = f.issue(Immediate).secret;
    f.grant(false, Immediate).await;
    f.grant(true, Immediate).await;
    for (method, path, body, action) in [
        (
            "PUT",
            "containers/a/settings",
            r#"{"name":"newname","restart_policy":"no"}"#,
            "settings",
        ),
        (
            "POST",
            "containers/a/duplicate",
            r#"{"name":"copy"}"#,
            "duplicate",
        ),
        ("POST", "containers/a/recreate", "", "recreate"),
        (
            "POST",
            "containers",
            r#"{"name":"run","image":"nginx"}"#,
            "run",
        ),
        (
            "POST",
            "stacks",
            r#"{"project":"other","compose":"services: {}"}"#,
            "stack-create",
        ),
        (
            "PUT",
            "stacks/web",
            r#"{"project":"web","compose":"services: {app: {image: nginx}}"}"#,
            "stack-update",
        ),
        ("DELETE", "stacks/web", "", "stack-delete"),
        (
            "POST",
            "stacks/web/restart",
            r#"{"repull":true}"#,
            "stack-restart",
        ),
    ] {
        let (status, reply) = f.send(&secret, method, path, body).await;
        assert_eq!(status, 202, "{path}: {reply}");
        assert_eq!(reply["action"], action);
        assert_eq!(reply["status"], "pending");
    }
    for (method, path) in [
        ("POST", "/api/agent/credentials"),
        ("PUT", "/api/ai-access/endpoint-1/a"),
        ("POST", "/api/proposals/prp_1/confirm"),
        ("DELETE", "containers/a"),
    ] {
        assert_eq!(f.send(&secret, method, path, "{}").await.0, 403);
    }
    for body in [r#"{"repull":"true"}"#, r#"{"pull":true}"#, "{"] {
        assert_eq!(
            f.send(&secret, "POST", "stacks/web/restart", body).await.0,
            400
        );
    }
    assert_eq!(f.proposals().len(), 8);
    assert!(f.engine.lock().unwrap().writes.is_empty());
    assert!(!f.cli.join("compose-calls").exists());
}

#[tokio::test]
async fn revalidate_after_serialization_and_never_retry_failures() {
    let Some(f) = Fixture::new() else { return };
    let agent = f.issue(Immediate);
    let secret = &agent.secret;
    let stack = "stacks/web/restart";
    let container = "containers/a/restart";
    f.grant(false, Immediate).await;
    f.grant(true, Immediate).await;
    for target in [container, stack] {
        let hold = f.state.docker_writes.read().await;
        let request = f.send(secret, "POST", target, "");
        let withdraw = async {
            f.wait_for_dispatch().await;
            if target == stack {
                f.engine.lock().unwrap().privileged = true;
            } else {
                f.grant(false, Operate).await;
            }
            drop(hold);
        };
        let ((status, _), _) = tokio::join!(request, withdraw);
        assert_eq!(status, 403);
        assert_eq!(f.latest().execution_mode, Some(ExecutionMode::Denied));
    }
    f.engine.lock().unwrap().privileged = false;
    f.grant(false, Immediate).await;
    for target in [container, stack] {
        f.engine.lock().unwrap().broken = true;
        assert_eq!(f.send(secret, "POST", target, "").await.0, 403);
        f.engine.lock().unwrap().broken = false;
        f.engine.lock().unwrap().replaced = true;
        assert_eq!(f.send(secret, "POST", target, "").await.0, 403);
        f.engine.lock().unwrap().replaced = false;
    }
    assert!(f.engine.lock().unwrap().writes.is_empty());
    for (target, count, message, outcome) in [
        (container, 1, "Immediate action failed.", Outcome::Failure),
        (stack, 3, UNKNOWN, Outcome::Unknown),
    ] {
        f.engine.lock().unwrap().fail_at = Some(count);
        let (status, reply) = f.send(secret, "POST", target, "").await;
        assert_eq!(status, 502);
        assert_eq!(reply["error"]["message"], message);
        assert_eq!(reply["error"]["retryable"], false);
        assert_eq!(f.latest().outcome, outcome);
        assert_eq!(f.latest().execution_mode, Some(ExecutionMode::Immediate));
        assert_eq!(f.engine.lock().unwrap().writes.len(), count);
    }
    let hold = f.state.docker_writes.read().await;
    let revoke = async {
        f.wait_for_dispatch().await;
        access::revoke_credential(&f.state.data_dir, &agent.view.id, access::now()).unwrap();
        drop(hold);
    };
    let ((status, _), _) = tokio::join!(f.send(secret, "POST", container, ""), revoke);
    assert_eq!(status, 403);
    assert_eq!(f.send(secret, "POST", container, "").await.0, 401);
    let expired = access::issue_credential(
        &f.state.data_dir,
        "operator",
        access::now() - access::AGENT_CRED_SECS,
        access::IssueParams {
            capability: Immediate,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(f.send(&expired.secret, "POST", stack, "").await.0, 401);
    assert!(f.proposals().is_empty());
    assert_eq!(f.engine.lock().unwrap().writes.len(), 3);
    let audit = fs::read_to_string(f.state.data_dir.join("audit_events.json")).unwrap();
    assert!(
        !audit.contains("private-value") && !audit.contains(secret) && !audit.contains("payload")
    );
}

#[tokio::test]
async fn observed_stack_immediate_does_not_cover_locked_members() {
    let Some(f) = Fixture::new() else { return };
    f.grant_target(false, "a", Immediate).await;
    f.grant_target(false, "b", Locked).await;
    f.grant(true, Immediate).await;

    let immediate = f.issue(Immediate);
    let operate = f.issue(Operate);
    let read = f.issue(Read);

    let (status, list) = f.send(&immediate.secret, "GET", "containers", "").await;
    assert_eq!(status, 200, "{list}");
    let items = list["items"].as_array().unwrap();
    let app = items.iter().find(|item| item["id"] == "a").unwrap();
    let db = items.iter().find(|item| item["id"] == "b").unwrap();
    assert_eq!(app["aiAccess"]["state"], "immediate");
    assert_eq!(app["aiAccess"]["credential"], "immediate");
    assert_eq!(app["aiAccess"]["lifecycle"], "immediate");
    assert_eq!(app["aiAccess"]["limit"], "none");
    assert_eq!(db["aiAccess"]["state"], "locked");
    assert_eq!(db["aiAccess"]["lifecycle"], "denied");
    assert_eq!(db["aiAccess"]["limit"], "resource");
    assert!(!app.to_string().contains(&immediate.secret));

    let (status, operate_list) = f.send(&operate.secret, "GET", "containers", "").await;
    assert_eq!(status, 200, "{operate_list}");
    let operate_app = operate_list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "a")
        .unwrap();
    assert_eq!(operate_app["aiAccess"]["state"], "immediate");
    assert_eq!(operate_app["aiAccess"]["credential"], "operate");
    assert_eq!(operate_app["aiAccess"]["lifecycle"], "proposal");
    assert_eq!(operate_app["aiAccess"]["limit"], "credential");

    let (status, read_list) = f.send(&read.secret, "GET", "containers", "").await;
    assert_eq!(status, 200, "{read_list}");
    let read_app = read_list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "a")
        .unwrap();
    assert_eq!(read_app["aiAccess"]["lifecycle"], "denied");
    assert_eq!(read_app["aiAccess"]["limit"], "credential");

    let (status, stacks) = f.send(&immediate.secret, "GET", "stacks", "").await;
    assert_eq!(status, 200, "{stacks}");
    assert_eq!(stacks["items"][0]["project"], "web");
    assert_eq!(stacks["items"][0]["aiAccess"]["state"], "immediate");
    assert_eq!(stacks["items"][0]["aiAccess"]["lifecycle"], "immediate");
    assert_eq!(stacks["items"][0]["aiAccess"]["credential"], "immediate");

    let (status, operate_stacks) = f.send(&operate.secret, "GET", "stacks", "").await;
    assert_eq!(status, 200, "{operate_stacks}");
    assert_eq!(operate_stacks["items"][0]["aiAccess"]["lifecycle"], "proposal");
    assert_eq!(operate_stacks["items"][0]["aiAccess"]["limit"], "credential");

    let (status, detail) = f.send(&immediate.secret, "GET", "containers/a", "").await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["aiAccess"]["lifecycle"], "immediate");
    assert!(!detail.to_string().contains("private-value"));
    let (status, stack) = f.send(&immediate.secret, "GET", "stacks/web", "").await;
    assert_eq!(status, 200, "{stack}");
    assert_eq!(stack["aiAccess"]["lifecycle"], "immediate");
    assert_eq!(stack["aiAccess"]["state"], "immediate");

    let (status, operator) = f.send("", "GET", "/api/ai-access/stacks/endpoint-1/web", "").await;
    assert_eq!(status, 200, "{operator}");
    assert_eq!(operator["state"], "immediate");
    assert_eq!(operator["scope"], "stack");
    assert!(operator.get("credential").is_none());

    let (status, reply) = f
        .send(&immediate.secret, "POST", "containers/a/restart", "")
        .await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["status"], "applied");
    assert_eq!(f.engine.lock().unwrap().writes, ["a/restart"]);
    assert!(f.proposals().is_empty());

    let (status, reply) = f
        .send(&operate.secret, "POST", "containers/a/restart", "")
        .await;
    assert_eq!(status, 202, "{reply}");
    assert_eq!(reply["status"], "pending");
    assert_eq!(f.engine.lock().unwrap().writes, ["a/restart"]);
    assert_eq!(f.proposals().len(), 1);

    let (status, reply) = f
        .send(&immediate.secret, "POST", "containers/b/restart", "")
        .await;
    assert_eq!(status, 403, "{reply}");
    assert_eq!(f.engine.lock().unwrap().writes, ["a/restart"]);

    let (status, reply) = f
        .send(&operate.secret, "POST", "stacks/web/restart", "")
        .await;
    assert_eq!(status, 202, "{reply}");
    assert_eq!(f.proposals().len(), 2);

    let (status, reply) = f
        .send(&immediate.secret, "POST", "stacks/web/restart", "")
        .await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["status"], "applied");
    assert_eq!(
        f.engine.lock().unwrap().writes,
        ["a/restart", "a/restart", "b/restart"]
    );
    assert_eq!(f.proposals().len(), 2);

    f.engine.lock().unwrap().members_changed = true;
    let (status, stacks) = f.send(&immediate.secret, "GET", "stacks", "").await;
    assert_eq!(status, 200, "{stacks}");
    assert!(stacks["items"].as_array().unwrap().is_empty());
    let (status, operator) = f.send("", "GET", "/api/ai-access/stacks/endpoint-1/web", "").await;
    assert_eq!(status, 200, "{operator}");
    assert_eq!(operator["state"], "locked");
    assert_eq!(operator["reason"], "the stack member identities changed");
    let (status, reply) = f
        .send(&immediate.secret, "POST", "stacks/web/restart", "")
        .await;
    assert_eq!(status, 403, "{reply}");
    assert_eq!(
        f.engine.lock().unwrap().writes,
        ["a/restart", "a/restart", "b/restart"]
    );
}
