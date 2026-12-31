<p align="center">
  <img src="frontend/app/icon.svg" width="96" height="96" alt="Pisces icon">
</p>

# Pisces

A Portainer-like web app for managing Docker from a browser: a **Next.js** frontend and a
**Rust** backend that provides authenticated API control over the Docker daemon.

The Docker console is what ships today: sign in, add this machine's engine, and
start, stop, inspect, and remove containers, plus images, volumes, networks, and
Compose stacks (deploy from a file, edit the stored compose, and adopt stacks the
engine already knows about). Kubernetes is not delivered yet — the Kubernetes nav
routes render a "not in this build" placeholder, and the only Kubernetes thing that
works is saving a context.

## Screen

A current screencap of the running Docker console.

![Pisces dashboard](docs/images/screenshots/current-dashboard.png)
*Dashboard — Docker engine summary and recent containers.*

The mark in the README is the app icon: `frontend/app/icon.svg` is the source, and the same
art is wired as the favicon, the Apple touch icon, and the 192/512 icons in the web app
manifest.

## Deploy

One Linux image runs the UI and the API. Publish port 3000, mount the engine socket, and give the container a username and password:

```
docker run -d --name pisces --restart unless-stopped -p 3000:3000 -v /var/run/docker.sock:/var/run/docker.sock -v pisces-data:/data -e PISCES_USERNAME=admin -e PISCES_PASSWORD=choose-a-password ghcr.io/chakyiu/pisces:latest
```

Open `http://localhost:3000` and sign in with those values. The API inside the image listens only on `127.0.0.1:8787`; the UI proxies `/api`. The process runs as root so it can use the socket. Endpoint names are stored in the `pisces-data` volume, and the first start writes a session signing key there so restarts keep sessions.

The backend accepts either form of the password. `PISCES_PASSWORD_HASH` (an argon2 PHC string) wins when set; otherwise the backend hashes `PISCES_PASSWORD` once at startup and keeps only the hash in memory. The plaintext still stays on the container, so it shows up in `docker inspect` — pass `-e PISCES_PASSWORD_HASH=...` instead if that matters.

`docker build -t pisces .` from this repo builds the same image. Use `pisces` in the command above instead of `ghcr.io/chakyiu/pisces:latest`.

Images live on **GitHub Container Registry** at `ghcr.io/chakyiu/pisces` (not `ghrc.io` — that host is unrelated). Pushes to `main` publish `:latest` and `:sha-<short>`. A `vX.Y.Z` git tag also publishes that version and `X.Y`.

## AI access

The AI access screens issue an agent credential and set a policy for each container and each
Compose stack. The browser session remains unrestricted by these policies.

Pisces can hold multiple agent credentials at once. Every new credential expires 365 days after
it is issued and carries one capability — Locked, Read, Operate, or Immediate. Two credentials can
therefore have different capabilities at the same time; the presenting credential's capability and
the container or stack policy both have to allow an action. The more restrictive of those two
settings wins. Idle expiry is separate and stops the credential after a stretch with no successful
use (7 days by default; 0 disables it). Pisces shows the secret only when issued and stores a
verifier, not the secret. Store the credential in the agent's own configuration, not in a container
environment variable, Docker label, or shared log. Revoking one credential immediately stops its
agent API calls without changing other credentials, container or stack policies, or the browser
session. A credential file written before per-token capabilities keeps its expiry already stored on
it and is migrated once: the old lifetime-derived mode is copied onto the token, then that system
rule is no longer consulted. Existing credentials and policies are not upgraded to Immediate. To
grant Immediate, issue a new Immediate credential and set the resource policy separately.

The overview lists containers and stacks that are open for Read, Operate, or Immediate. Each row
links to that resource and can lock it back to Locked. Stack and container policies are
independent: a stack policy does not change the policies of its containers, and container tools
stay available for containers that belong to a stack. Stack Immediate covers stack actions only.
Agent list and inspect responses include `aiAccess.lifecycle` for ordinary start, stop and restart
with the presenting credential, plus `aiAccess.limit` when the credential or the resource is the
more restrictive grant. Choosing Immediate on a resource previews a named interruption warning;
only the separate confirmation button saves that policy.

Each container has one of four policies:

| Policy | Agent access |
| --- | --- |
| **Locked** (default) | One list row with the container name, state, image, and ports. No logs, details, or actions. |
| **Read** | Logs and non-secret details. Environment values, label values, mount paths, and the console are hidden; the agent cannot change anything. |
| **Operate** | Read access plus requests for start, stop, restart, settings, duplicate, and recreate. These actions are proposals; an operator still confirms them, and the agent does not call Docker to apply them. |
| **Immediate** | Read access plus start, stop, and ordinary restart of the existing container without a proposal, but only when the credential is also Immediate. Settings, duplicate, recreate, and image pull still queue a proposal. |

Each stack has one of four policies:

| Policy | Agent access |
| --- | --- |
| **Locked** (default) | The stack is hidden. The agent cannot list or inspect it. |
| **Read** | Inspect redacted stack details. Environment values, label values, mount sources, compose secrets, and `stack.env` values stay hidden; container destinations such as `/data` can remain visible. The agent cannot change anything. |
| **Operate** | Read access plus requests to start, stop, restart, update, or delete the stack. These actions are proposals; an operator still confirms them, and the agent does not call Docker to apply them. |
| **Immediate** | Read access plus start, stop, and ordinary restart of the existing stack without a proposal, but only when the credential is also Immediate. Stack update, image pull, restart with repull, and delete still queue a proposal. Immediate stack actions use Compose start, stop, or restart; they do not pull images or run Compose up. |

A Locked token can list endpoints and container rows only, and cannot read stacks. A Read token
can list and inspect stacks whose policy allows Read, Operate, or Immediate, and cannot create
proposals or Immediate actions. An Operate token can queue stack proposals when the stack policy
is Operate or Immediate, and cannot apply Immediate actions. An Immediate action requires both an
Immediate credential and an Immediate resource policy. Creating a stack needs an Operate or
Immediate token. A stack that does not exist yet has no stack policy; after the operator confirms,
the new stack defaults to Locked. New containers also start Locked. A recreated container is a new
identity and starts Locked. An Immediate stack grant is bound to the current member container IDs;
if that set changes, the stack is treated as Locked until the operator grants Immediate again.

An operator reviews proposals in the browser and confirms or rejects them. Proposals expire after
one hour and can be decided only once. For stack create and update, Pisces re-checks services and
mounts when the operator confirms. Confirming a stack-delete proposal re-checks Operate or
Immediate and any forced lock, then removes the stack the same way the browser delete does and
forgets the stack policy. Rejecting the proposal or letting it expire leaves the stack in place.
Immediate actions appear in the Audit log, not as proposal rows. Agent responses omit environment
values, label values, mount sources, volume mountpoints, compose secrets, and `stack.env` values
in every policy state. A Compose-only stack update keeps the existing `stack.env`. MCP does not
accept `stack.env` values.

Pisces forces a container to Locked when it has high-risk host access, including a Docker socket
or named pipe, the host root, or the Pisces data directory. Other forced-lock conditions include
privileged mode, host PID/network/IPC namespaces, attached host devices, or disabled security
profiles. A stack with any such service is forced to Locked as well. Read, Operate, and Immediate
cannot be selected while a forced lock applies. Forced lock still wins over a stored Immediate
grant.

### MCP for agents

Two stdio MCP servers ship in this repo. Pick the path that matches how the agent should work:

| Server | Path | Use when |
| --- | --- | --- |
| **Pisces AI** | `skills/pisces/server.mjs` | The agent should use the **agent credential**, respect container and stack policies, queue **proposals** for operator approval, and apply Immediate start, stop, or ordinary restart only when both Immediate grants are present. |
| **Docker engine** | `skills/docker/server.mjs` | The agent should talk to the **local Docker HTTP API** directly (no Pisces login, no proposal queue). |

The Pisces AI server keeps the six container tools `pisces_container_list`, `pisces_container_get`,
`pisces_container_logs`, `pisces_container_start`, `pisces_container_stop`, and
`pisces_container_restart`, including for containers that belong to a stack. It also exposes eight
stack tools: `pisces_stack_list`, `pisces_stack_get`, `pisces_stack_create`, `pisces_stack_update`,
`pisces_stack_start`, `pisces_stack_stop`, `pisces_stack_restart`, and `pisces_stack_delete`.
This server does not ship container create, update, or delete tools. A queued mutation still
returns 202 with a proposal; Docker does not change until an operator confirms. An Immediate
start, stop, or ordinary restart returns 200 only after Docker completes, with status `applied`.
Failure stays an error. Completion unverified means check the resource before retrying. Wire it
with `PISCES_AGENT_CREDENTIAL` set to the `pisces_agent_…` secret from **AI access**. See
`skills/pisces/SKILL.md` for the full tool list and an example `.cursor/mcp.json` snippet. The
Docker engine server is unchanged and still talks to the daemon directly.

## Layout

```
backend/    Rust API server (axum), Docker client (bollard), Kubernetes client (kube)
frontend/   Next.js App Router app (TypeScript)
```

## Prerequisites

- Rust 1.85+ (`cargo check` was verified on 1.100.0)
- Node.js 20+ and npm
- Docker Desktop, running, for anything that talks to Docker
- A kubeconfig only if you actually want Kubernetes; no cluster is required to build

## Dev loop (two terminals)

Backend, from `backend/` — listens on `http://127.0.0.1:8787`. Set the variables
in the shell before `cargo run`. Do not commit them.

- `PISCES_USERNAME` — the single operator name
- `PISCES_PASSWORD` — plain password; hashed once at startup, then only the hash is kept
- `PISCES_PASSWORD_HASH` — argon2 PHC string from `cargo run -- hash-password` (password on stdin); wins over `PISCES_PASSWORD` when set
- `PISCES_JWT_SECRET` — 32 or more characters, used only to sign the session cookie

Set at least one of them: neither password variable is a startup error. A value that is
not a PHC string in `PISCES_PASSWORD_HASH` is rejected at startup. The startup line
reports which variable was used; the plaintext is never logged.

macOS and Linux (bash):

```bash
export PISCES_USERNAME=admin
export PISCES_PASSWORD=choose-a-dev-password
export PISCES_JWT_SECRET=at-least-32-characters-for-local-dev-only

cd backend
cargo run -- hash-password   # optional; writes PISCES_PASSWORD_HASH instead
cargo run

cd ../frontend
npm install
npm run dev
```

Windows (PowerShell) — same variables, then:

```powershell
cargo run -- hash-password
cargo run
```

```powershell
npm install
npm run dev
```

Frontend listens on `http://localhost:3000`. The browser talks to `/api/*` on that origin;
Next proxies to `PISCES_API_URL` (default `http://127.0.0.1:8787`) so the session cookie
stays on port 3000.

Open `http://localhost:3000`, sign in, and add a Docker endpoint named `local`. The engine
is always this machine. Endpoint names are stored in `PISCES_DATA_DIR` (default `data/`).

Checks (any OS):

```bash
cd backend && cargo check
cd ../frontend && npm run build
```

## Decisions

**Docker client — `bollard` 0.21.1.** Talks the daemon HTTP API directly; on Windows it
reaches Docker Desktop over the named pipe `//./pipe/docker_engine`
(`Docker::connect_with_named_pipe_defaults()`), on Linux/macOS over the local socket.
Client construction is lazy, so a stopped daemon breaks requests, not startup.

**Kubernetes — `kube` 5.1.0 + `k8s-openapi` 0.29.0 (feature `v1_34`).** Dependencies only:
no cluster is assumed. The API snapshot is pinned via the `k8s-openapi` feature so types do
not drift under us.

**Auth.** Local password hash with `argon2` 0.6.0, and an 8-hour bearer JWT with
`jsonwebtoken` 12.0.0 in the httpOnly cookie `pisces_session` (`SameSite=Lax`, not
`Secure`, because the dev console is plain HTTP on localhost). `POST /api/session` signs
in, `DELETE /api/session` signs out, and every other `/api` route except `GET /api/health`
rejects a missing or bad cookie with 401. No secret file is committed.

## Secrets

Nothing in this repo needs a credential to build. Do not commit tokens, passwords, or `.env`
files; `.gitignore` already excludes `.env` and `.env.*`.
