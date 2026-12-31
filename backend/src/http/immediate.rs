//! The only agent writes that can bypass the proposal queue. Once selected,
//! this path can fail closed or dispatch once; it never falls back to proposing.
use super::*;

pub(super) fn unverified_target() -> ApiError {
    ApiError::forbidden("The live target or its AI access could not be verified.")
}

pub(super) fn completion_unverified() -> ApiError {
    ApiError {
        code: "completion_unverified",
        ..ApiError::deploy("Completion unverified. Check the resource before retrying.")
    }
}

pub(super) fn eligible(
    state: &AppState,
    credential_id: &str,
    policy: access::State,
    action: &str,
    repull: bool,
) -> Result<bool, ApiError> {
    let tier =
        access::ensure_can_propose(&state.data_dir, credential_id).map_err(ApiError::forbidden)?;
    Ok(access::lifecycle_decision(tier, policy) == "immediate"
        && matches!(action, "start" | "stop" | "restart")
        && !repull)
}

fn result(
    endpoint_id: &str,
    action: &str,
    target: &str,
    identity: &str,
    dispatch: Result<(), ApiError>,
) -> Response {
    let (outcome, mut response) = match dispatch {
        Ok(()) => {
            let key = if action.starts_with("stack-") {
                "project"
            } else {
                "containerId"
            };
            let body = serde_json::json!({
                "status": "applied", "action": action, "endpointId": endpoint_id,
                (key): target, "message": "Applied without operator approval."
            });
            (Outcome::Success, Json(body).into_response())
        }
        // An explicit Docker rejection before any member changed is definitive.
        // Never expose the daemon's message, CLI output or a retry hint.
        Err(error) if error.status.is_client_error() => {
            let failure = ApiError {
                code: "immediate_failed",
                ..ApiError::deploy("Immediate action failed.")
            };
            (Outcome::Failure, failure.into_response())
        }
        Err(_) => (Outcome::Unknown, completion_unverified().into_response()),
    };
    response.extensions_mut().insert(AgentWrite {
        mode: ExecutionMode::Immediate,
        outcome,
        target: audit::identifier(identity),
    });
    response
}

pub(super) async fn container(
    state: &AppState,
    credential_id: &str,
    endpoint: &Endpoint,
    requested: &str,
    expected_id: &str,
    action: &str,
) -> Result<Response, ApiError> {
    let _write = state.docker_writes.write().await;
    require_docker(state, &endpoint.id)?;
    let live = docker::live_access(requested)
        .await
        .map_err(|_| unverified_target())?;
    if live.id != expected_id {
        return Err(unverified_target());
    }
    let value = access_for(state, &endpoint.id, expected_id, &live).await;
    // Resolving shared references can take time. Re-read the grant and
    // credential after the last await, then act on the immutable engine ID.
    if value.state != access::State::Immediate
        || !access::authorize_immediate(&state.data_dir, credential_id, || {
            access::policy_state(
                &access::load_policy(&state.data_dir),
                &endpoint.id,
                expected_id,
            )
        })
    {
        return Err(unverified_target());
    }
    let dispatch = act(state, &endpoint.id, expected_id, action)
        .await
        .map(|_| ());
    // Echo the requested reference so a client can correlate a name or short ID.
    // Audit and dispatch always use the canonical ID.
    Ok(result(
        &endpoint.id,
        action,
        requested,
        expected_id,
        dispatch,
    ))
}

async fn verify_stack(
    state: &AppState,
    credential_id: &str,
    endpoint: &Endpoint,
    project: &str,
    expected: &[String],
) -> Result<Vec<docker::StackContainerOut>, ApiError> {
    let members = stack_members(project)
        .await
        .map_err(|_| unverified_target())?;
    if members.is_empty() || member_ids(&members) != expected {
        return Err(unverified_target());
    }
    let policy = access::load_stack_policy(&state.data_dir);
    let value = stack_access_for(state, &policy, &endpoint.id, project, &members)
        .await
        .map_err(|_| unverified_target())?;
    // Membership can also change outside Pisces during the inspections.
    let current = stack_members(project)
        .await
        .map_err(|_| unverified_target())?;
    if member_ids(&current) != expected
        || value.state != access::State::Immediate
        || !access::authorize_immediate(&state.data_dir, credential_id, || {
            access::stack_policy_state(
                &access::load_stack_policy(&state.data_dir),
                &endpoint.id,
                project,
                expected,
            )
        })
    {
        return Err(unverified_target());
    }
    Ok(current)
}

pub(super) async fn stack(
    state: &AppState,
    credential_id: &str,
    endpoint: &Endpoint,
    project: &str,
    action: &str,
    expected: &[String],
) -> Result<Response, ApiError> {
    let _write = state.docker_writes.write().await;
    let _apply = state.stack_apply.lock(&endpoint.id, project).await;
    require_docker(state, &endpoint.id)?;
    let verify = || verify_stack(state, credential_id, endpoint, project, expected);
    let members = verify().await?;
    let finish = |outcome| {
        result(
            &endpoint.id,
            &format!("stack-{action}"),
            project,
            project,
            outcome,
        )
    };
    if lock(state).stack_file(&endpoint.id, project).is_some() {
        // Only compose start/stop/restart. In particular, never up or pull.
        return Ok(finish(
            run_compose_lifecycle(state, endpoint, project, action, false).await,
        ));
    }
    let mut changed = false;
    for member in members {
        let running = matches!(member.state.as_str(), "running" | "restarting");
        if (action == "start" && running) || (action == "stop" && !running) {
            continue;
        }
        if changed && verify().await.is_err() {
            return Ok(finish(Err(completion_unverified())));
        }
        if let Err(error) = act(state, &endpoint.id, &member.id, action).await {
            return Ok(finish(Err(if changed {
                completion_unverified()
            } else {
                error
            })));
        }
        changed = true;
    }
    if !changed {
        return Err(ApiError::conflict("No existing services need this action."));
    }
    Ok(finish(Ok(())))
}
