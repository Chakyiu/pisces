---
name: pisces-ai
description: >
  Control Docker through Pisces under the agent credential, resource policies,
  and proposal queue. Use when an agent should respect Pisces AI access
  policies instead of talking to the engine directly. Start
  skills/pisces/server.mjs as an MCP stdio server. Do not use the docker MCP
  or the pisces session cookie for this path.
---

# Pisces AI MCP

Stdio MCP server for the **Pisces agent API**. It sends `Authorization: Bearer pisces_agent_…`, is limited by that token's Locked, Read, Operate, or Immediate capability and by per-container and per-stack AI policies. Operate stays proposal-gated: those lifecycle changes become **proposals** the operator confirms in the browser. Immediate applies only start, stop, and ordinary restart of existing resources, and only when both the credential and the resource policy are Immediate.

This is the control path for “AI access” in Pisces. The sibling `skills/docker` server talks to the Docker Engine API directly and bypasses Pisces login, policies, and the proposal queue. The six container tools remain available, including for containers that belong to a stack: `pisces_container_list`, `pisces_container_get`, `pisces_container_logs`, `pisces_container_start`, `pisces_container_stop`, and `pisces_container_restart`. The eight stack tools are `pisces_stack_list`, `pisces_stack_get`, `pisces_stack_create`, `pisces_stack_update`, `pisces_stack_start`, `pisces_stack_stop`, `pisces_stack_restart`, and `pisces_stack_delete`.

## Start

From the repo root, with Node.js 20+:

```bash
export PISCES_AGENT_CREDENTIAL='pisces_agent_…'   # from AI Access → issue credential
export PISCES_API_URL='http://127.0.0.1:8787'     # optional; default shown
node skills/pisces/server.mjs
```

The process reads JSON-RPC from stdin and writes responses as one JSON object per line. Errors log to stderr.

Check the wiring without a running daemon:

```bash
node --test skills/pisces/server.test.mjs skills/mcp-audit.test.mjs
```

## Audit log

Every `tools/call` appends one JSON object to a JSONL file. `initialize`, `ping`, and `tools/list` are not action runs and are not logged. The line has `id`, `server` (`pisces`), `tool`, `startedAt`, `finishedAt`, `durationMs`, `outcome` (`ok` or `error`), `error`, `args`, and `client` (`name` and `version` from the latest `initialize`). Tool results are not stored.

Argument values are redacted when the key looks like a secret (`token`, `password`, `secret`, `credential`, `authorization`, `apiKey`, and similar), when a string contains `pisces_agent_…`, or when it contains the `PISCES_AGENT_CREDENTIAL` value. An `env` entry whose name matches that pattern is stored as `KEY=[REDACTED]`. Stack tool calls record only safe identifiers and flags (`endpointId`, `project`, and `repull` when present). Compose bodies, `stack.env` values, and raw API error text are omitted from those lines.

| Variable | Meaning |
| --- | --- |
| `PISCES_MCP_AUDIT_RETENTION_DAYS` | Days to keep. Default `30`. Integer `0`–`3650`. |
| `PISCES_MCP_AUDIT_LOG` | JSONL path. Default `~/.pisces/mcp-audit/pisces.jsonl` (the home directory of the process). |
| `PISCES_MCP_AUDIT_CONFIG` | JSON file. Default `~/.pisces/mcp-audit.json`. |

The file is a JSON object. `retentionDays` and `logPath` are optional. Environment variables win. A missing file uses the defaults. Each tool call drops lines whose `finishedAt` is older than the retention window, then appends the new line. `0` drops every line older than that write. One process should own a given log file.

See a purge without waiting 30 days: call a tool, edit that line's `finishedAt` to 31 days ago, call any tool again. The old line is gone. Setting `PISCES_MCP_AUDIT_RETENTION_DAYS=0` and calling a tool leaves only the latest line.

## Wire

Add the server to the agent MCP config. Keep the credential in the config env block or the host environment — never in the repo.

```json
{
  "mcpServers": {
    "pisces-ai": {
      "command": "node",
      "args": ["skills/pisces/server.mjs"],
      "env": {
        "PISCES_API_URL": "http://127.0.0.1:8787",
        "PISCES_AGENT_CREDENTIAL": "pisces_agent_…"
      }
    }
  }
}
```

When the client cwd is not the pisces repo, use absolute paths in `args`.

## Tools

| Tool | Effect |
| --- | --- |
| `pisces_health` | `GET /api/health` |
| `pisces_endpoints_list` | Registered engines |
| `pisces_endpoint_overview` | Counts for one endpoint |
| `pisces_container_list` | Containers visible to the agent. Each row includes `aiAccess.state` and, for this credential, `aiAccess.lifecycle`, `aiAccess.credential` and `aiAccess.limit`. |
| `pisces_container_get` | Inspect with redaction, including `aiAccess` for this credential |
| `pisces_container_logs` | Tail logs when allowed |
| `pisces_container_start` | Start an existing container. Immediate with both Immediate grants (200, `applied`); otherwise queue a proposal (202). |
| `pisces_container_stop` | Stop an existing container. Immediate with both Immediate grants (200, `applied`); otherwise queue a proposal (202). |
| `pisces_container_restart` | Restart an existing container. Immediate with both Immediate grants (200, `applied`); otherwise queue a proposal (202). |
| `pisces_stack_list` | Stacks the agent can read on one endpoint, including stack `aiAccess` for this credential |
| `pisces_stack_get` | Inspect one stack with secrets redacted, including stack `aiAccess` |
| `pisces_stack_create` | Queue a Compose create proposal (202) |
| `pisces_stack_update` | Queue a Compose update proposal (202). Image pull with `repull` still waits for the operator. |
| `pisces_stack_start` | Start existing stack services. Immediate with both Immediate grants (200, `applied`); otherwise queue a proposal (202). |
| `pisces_stack_stop` | Stop existing stack services. Immediate with both Immediate grants (200, `applied`); otherwise queue a proposal (202). |
| `pisces_stack_restart` | Restart existing stack services. Ordinary restart is Immediate with both Immediate grants (200, `applied`); otherwise queue a proposal (202). `repull` true always queues a proposal. |
| `pisces_stack_delete` | Queue a stack-delete proposal (202) |

Container tools stay available, including for containers that belong to a stack. A stack policy does not hide or replace those tools. Stack Immediate covers stack start, stop and ordinary restart only. A container restart still needs that container's own Immediate policy. `aiAccess.lifecycle` is `immediate`, `proposal` or `denied` for ordinary start, stop and restart. `aiAccess.limit` is `credential`, `resource`, `forcedLock` or `none`.

### Policies

The token capability and the resource policy both have to allow the action. Browser sessions stay unrestricted.

| Stack policy | Agent access |
| --- | --- |
| **Locked** (default) | The stack is hidden from list and inspect. |
| **Read** | Inspect redacted details. Environment values, label values, mount sources, compose secrets, and `stack.env` values stay hidden. Container destinations such as `/data` can remain visible. |
| **Operate** | Read access plus proposals to start, stop, restart, update, or delete the stack. An operator still confirms those actions. |
| **Immediate** | Read access plus start, stop, and ordinary restart of the existing stack without a proposal, but only with an Immediate credential. Update, image pull, restart with `repull`, and delete still queue a proposal. |

Container policies use the same four levels. Immediate on a container applies only start, stop, and ordinary restart of that existing container, and only with an Immediate credential. Settings, duplicate, recreate, and image pull still queue a proposal.

A Locked token can list endpoints and container rows only, and cannot read stacks. A Read token can list and inspect stacks whose policy allows Read, Operate, or Immediate, and cannot create proposals or Immediate actions. An Operate token can queue proposals when the resource policy is Operate or Immediate, and cannot apply Immediate actions. Immediate requires both an Immediate credential and an Immediate resource policy. Forced lock still wins: a stack with a high-risk service stays Locked. Creating a stack needs an Operate or Immediate token. A stack that does not exist yet has no stack policy; after confirm it defaults to Locked. New resources start Locked. Existing credentials and policies are not upgraded. An Immediate stack grant is bound to the current member container IDs; a member ID change requires a fresh Immediate grant.

### Stack arguments

Every stack tool takes `endpointId`. Every stack tool except `pisces_stack_list` also takes `project`. Project names match `^[a-z0-9][a-z0-9_-]{0,62}$`; `new` is reserved.

| Tool | Extra arguments |
| --- | --- |
| `pisces_stack_list` | Optional `q`, `limit` (1–50, default 50), and `cursor` from the previous `nextCursor`. |
| `pisces_stack_get` | None. |
| `pisces_stack_create` | Required `compose` YAML. |
| `pisces_stack_update` | Required `compose` YAML. Optional boolean `repull`. |
| `pisces_stack_start` | None. |
| `pisces_stack_stop` | None. |
| `pisces_stack_delete` | None. |
| `pisces_stack_restart` | Optional boolean `repull`. |

There is no `stack.env` argument. Do not copy redacted inspect values into an update. A Compose-only update keeps the existing `stack.env`. Compose must be at most 1 MB. `repull` defaults to false. When the operator confirms `pisces_stack_update` with `repull` true, Pisces pulls images before applying the Compose change. When the operator confirms `pisces_stack_restart` with `repull` true, a stack with a stored Compose file pulls images, recreates containers, and removes orphans; a stack without a stored file restarts the existing containers and does not pull.

### Proposals and Immediate results

Operate actions, and Immediate-policy actions that are not start, stop, or ordinary restart, still queue a proposal. A queued mutation returns 202 with `proposalId`, `status`, `action`, `expiresAt`, and `message`. The operator reviews them under **AI access → Proposals**, then confirms or rejects. Proposals expire after one hour and can be decided only once. Confirming stack delete re-checks Operate or Immediate and any forced lock, then removes the stack the same way the browser delete does and forgets the stack policy. Rejecting the proposal or letting it expire leaves the stack in place.

An Immediate start, stop, or ordinary restart returns 200 only after Docker completes, with `status` `applied`. That status means Docker finished the operation, not that the service is healthy. Failure stays an error. Completion unverified means check the resource before retrying. Immediate actions appear in the Audit log, not as proposal rows. The MCP tool names are unchanged.
