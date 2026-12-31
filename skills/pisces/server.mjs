#!/usr/bin/env node
// Stdio MCP server for the Pisces agent API. No npm packages.
import http from "node:http";
import https from "node:https";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { noteClient, openAudit, writeToolAudit } from "../mcp-audit.mjs";

const DEFAULT_BASE = "http://127.0.0.1:8787";
const AGENT_PREFIX = "pisces_agent_";
const MAX_TEXT = 48 * 1024;
const PROJECT_NAME = /^[a-z0-9][a-z0-9_-]{0,62}$/;
const UNVERIFIED = "Completion unverified. Check the resource before retrying.";
const SUPPORTED_PROTOCOLS = ["2024-11-05", "2025-03-26", "2025-06-18"];

const endpointProp = {
  type: "string",
  description: "Pisces endpoint id from pisces_endpoints_list.",
};

const containerProp = {
  type: "string",
  description: "Container name or id.",
};

const projectProp = {
  type: "string",
  description: "Compose project name. The name new is reserved.",
  pattern: PROJECT_NAME.source,
};

const composeProp = {
  type: "string",
  description: "Complete Compose YAML. Omit secrets and do not copy redacted values into an update.",
};

const repullProp = {
  type: "boolean",
  description: "Request a fresh image pull when the operator confirms. Defaults to false.",
};

function stackSchema(properties = {}, required = []) {
  return {
    type: "object",
    properties: { endpointId: endpointProp, project: projectProp, ...properties },
    required: ["endpointId", "project", ...required],
    additionalProperties: false,
  };
}

export const TOOLS = [
  {
    name: "pisces_health",
    description: "Confirm the Pisces API is reachable.",
    inputSchema: { type: "object", properties: {} },
  },
  {
    name: "pisces_endpoints_list",
    description: "List Docker endpoints registered in Pisces.",
    inputSchema: { type: "object", properties: {} },
  },
  {
    name: "pisces_endpoint_overview",
    description: "Summary counts for one endpoint.",
    inputSchema: {
      type: "object",
      properties: { endpointId: endpointProp },
      required: ["endpointId"],
    },
  },
  {
    name: "pisces_container_list",
    description:
      "List containers visible to the agent credential. Each row includes aiAccess.state for the container policy and aiAccess.lifecycle for ordinary start, stop or restart with this credential.",
    inputSchema: {
      type: "object",
      properties: {
        endpointId: endpointProp,
        q: { type: "string", description: "Optional name filter." },
        state: {
          type: "string",
          enum: ["", "running", "stopped"],
          description: "Filter by state.",
        },
        limit: {
          type: "integer",
          description: "Page size, 1 to 50. Defaults to 50.",
        },
      },
      required: ["endpointId"],
    },
  },
  {
    name: "pisces_container_get",
    description: "Inspect one container under the agent redaction rules. Includes aiAccess.lifecycle for this credential.",
    inputSchema: {
      type: "object",
      properties: { endpointId: endpointProp, containerId: containerProp },
      required: ["endpointId", "containerId"],
    },
  },
  {
    name: "pisces_container_logs",
    description: "Tail container logs when policy allows.",
    inputSchema: {
      type: "object",
      properties: {
        endpointId: endpointProp,
        containerId: containerProp,
        tail: {
          type: "integer",
          description: "Last N lines, 1 to 2000. Defaults to 200.",
        },
      },
      required: ["endpointId", "containerId"],
    },
  },
  {
    name: "pisces_container_start",
    description: "Start an existing container. Applies only with Immediate credential and policy; otherwise requires operator approval.",
    inputSchema: {
      type: "object",
      properties: { endpointId: endpointProp, containerId: containerProp },
      required: ["endpointId", "containerId"],
    },
  },
  {
    name: "pisces_container_stop",
    description: "Stop an existing container. Applies only with Immediate credential and policy; otherwise requires operator approval.",
    inputSchema: {
      type: "object",
      properties: { endpointId: endpointProp, containerId: containerProp },
      required: ["endpointId", "containerId"],
    },
  },
  {
    name: "pisces_container_restart",
    description: "Restart an existing container. Applies only with Immediate credential and policy; otherwise requires operator approval.",
    inputSchema: {
      type: "object",
      properties: { endpointId: endpointProp, containerId: containerProp },
      required: ["endpointId", "containerId"],
    },
  },
  {
    name: "pisces_stack_list",
    description: "List Compose stacks that the agent can read on a Docker endpoint. Each row includes stack aiAccess; container actions still use each container policy.",
    inputSchema: {
      type: "object",
      properties: {
        endpointId: endpointProp,
        q: { type: "string", description: "Optional project name filter." },
        limit: { type: "integer", minimum: 1, maximum: 50, description: "Page size. Defaults to 50." },
        cursor: { type: "string", description: "nextCursor from the previous page." },
      },
      required: ["endpointId"],
    },
  },
  {
    name: "pisces_stack_get",
    description: "Inspect one Compose stack with secrets and mount sources redacted. Includes stack aiAccess.lifecycle; member container actions stay on container tools.",
    inputSchema: stackSchema(),
  },
  {
    name: "pisces_stack_create",
    description: "Propose creating a new Compose stack for operator confirmation.",
    inputSchema: stackSchema({ compose: composeProp }, ["compose"]),
  },
  {
    name: "pisces_stack_update",
    description: "Propose replacing a stack's Compose definition for operator confirmation.",
    inputSchema: stackSchema({ compose: composeProp, repull: repullProp }, ["compose"]),
  },
  {
    name: "pisces_stack_start",
    description: "Start existing stack services. Applies only with Immediate credential and policy; otherwise requires operator approval.",
    inputSchema: stackSchema(),
  },
  {
    name: "pisces_stack_stop",
    description: "Stop existing stack services. Applies only with Immediate credential and policy; otherwise requires operator approval.",
    inputSchema: stackSchema(),
  },
  {
    name: "pisces_stack_restart",
    description: "Restart existing stack services. Applies only with Immediate credential and policy. A repull always requires operator approval.",
    inputSchema: stackSchema({ repull: repullProp }),
  },
  {
    name: "pisces_stack_delete",
    description: "Propose deleting a stack and its containers for operator confirmation.",
    inputSchema: stackSchema(),
  },
];

export function resolveBaseUrl(env = process.env) {
  const raw = env.PISCES_API_URL?.trim() || DEFAULT_BASE;
  let url;
  try {
    url = new URL(raw);
  } catch {
    throw new Error("PISCES_API_URL must be an absolute http or https URL");
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") {
    throw new Error("PISCES_API_URL must be http or https");
  }
  return url;
}

export function resolveCredential(env = process.env) {
  const token = env.PISCES_AGENT_CREDENTIAL?.trim();
  if (!token) {
    throw new Error("Set PISCES_AGENT_CREDENTIAL to the pisces_agent_… secret from AI Access");
  }
  if (!token.startsWith(AGENT_PREFIX)) {
    throw new Error("PISCES_AGENT_CREDENTIAL must start with pisces_agent_");
  }
  if (/[\r\n]/.test(token)) {
    throw new Error("PISCES_AGENT_CREDENTIAL must be a single line");
  }
  return token;
}

export function assertSegment(value, label) {
  if (typeof value !== "string" || !value.trim()) {
    throw new Error(`${label} is required`);
  }
  const text = value.trim();
  if (!/^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(text) && !/^[a-f0-9]{12,64}$/i.test(text)) {
    throw new Error(`${label} is not valid`);
  }
  if (text.includes("..") || text.includes("/") || text.includes("\\")) {
    throw new Error(`${label} is not valid`);
  }
  return text;
}

function tailCount(value) {
  if (value == null) return "200";
  const number = Number(value);
  if (!Number.isInteger(number) || number < 1 || number > 2000) {
    throw new Error("tail must be an integer from 1 to 2000");
  }
  return String(number);
}

function limitCount(value) {
  if (value == null) return "50";
  const number = Number(value);
  if (!Number.isInteger(number) || number < 1 || number > 50) {
    throw new Error("limit must be an integer from 1 to 50");
  }
  return String(number);
}

export function parseApiError(status, body) {
  // Never forward a daemon error, Compose output, proxy HTML or raw API text.
  const prefix = `Pisces API ${status}`;
  try {
    const { error } = JSON.parse(body.toString("utf8"));
    if (error?.code === "completion_unverified") return `${prefix}: ${UNVERIFIED}`;
    if (error?.code === "immediate_failed") return `${prefix}: Immediate action failed.`;
  } catch {
    // Ignore non-JSON error bodies.
  }
  if (status === 401) return `${prefix}: The agent credential is not active or valid.`;
  if (status === 403) return `${prefix}: The agent has no access to this action or the resource is locked.`;
  if (status === 408 || status >= 500) return `${prefix}: ${UNVERIFIED}`;
  return `${prefix}: Request rejected.`;
}

class ApiFailure extends Error {}

export function piscesRequest(baseUrl, token, spec) {
  const target = new URL(spec.path, baseUrl);
  if (spec.query) {
    for (const [key, value] of Object.entries(spec.query)) {
      if (value != null && value !== "") target.searchParams.set(key, String(value));
    }
  }
  const headers = {
    Authorization: `Bearer ${token}`,
    Accept: "application/json",
  };
  let payload;
  if (spec.json != null) {
    payload = JSON.stringify(spec.json);
    headers["Content-Type"] = "application/json";
  }
  const transport = target.protocol === "https:" ? https : http;
  return new Promise((resolve, reject) => {
    const req = transport.request(
      target,
      { method: spec.method, headers, timeout: spec.timeoutMs ?? 60_000 },
      (res) => {
        const chunks = [];
        res.on("error", reject);
        res.on("data", (chunk) => chunks.push(chunk));
        res.on("end", () => {
          const body = Buffer.concat(chunks);
          const status = res.statusCode ?? 500;
          if (status >= 400) {
            reject(new ApiFailure(parseApiError(status, body)));
            return;
          }
          if (spec.raw) {
            resolve(body);
            return;
          }
          try {
            const data = body.length ? JSON.parse(body.toString("utf8")) : null;
            resolve(spec.method === "GET" ? data : { status, body: data });
          } catch {
            reject(new Error(`Pisces API ${status} returned non-JSON`));
          }
        });
      },
    );
    req.on("timeout", () => {
      req.destroy(new Error("Pisces API request timed out"));
    });
    req.on("error", reject);
    if (payload) req.write(payload);
    req.end();
  });
}

export function makeClient(baseUrl, token) {
  return (spec) => piscesRequest(baseUrl, token, spec);
}

async function mutation(request, spec, action, target) {
  let reply;
  try {
    reply = await request(spec);
  } catch (err) {
    if (err instanceof ApiFailure) throw err;
    throw new Error(UNVERIFIED);
  }
  const { status, body } = reply ?? {};
  if (status === 202 && body?.status === "pending" && typeof body.id === "string"
      && /^prp_[a-z0-9_-]+$/i.test(body.id) && !body.id.includes(AGENT_PREFIX)
      && (body.action === undefined || body.action === action)) {
    return {
      proposalId: body.id,
      status: "pending",
      action,
      expiresAt: Number.isSafeInteger(body.expiresAt) ? body.expiresAt : null,
      message: "Queued for operator confirmation in Pisces. The change does not run until they approve.",
    };
  }
  if (status === 200 && body?.status === "applied" && body.action === action
      && /^(stack-)?(start|stop|restart)$/.test(action) && !spec.json?.repull
      && Object.entries(target).every(([key, value]) => body[key] === value)
      && !["id", "proposalId", "expiresAt", "confirmationLink"].some((key) => key in body)) {
    return { status: "applied", action, ...target, message: "Applied without operator approval." };
  }
  throw new Error(UNVERIFIED);
}

async function dispatchStack(request, name, args) {
  const endpointId = assertSegment(args.endpointId, "endpointId");
  const stacks = `/api/endpoints/${encodeURIComponent(endpointId)}/stacks`;
  if (name === "pisces_stack_list") {
    const query = { limit: limitCount(args.limit), q: args.q ?? "", cursor: args.cursor ?? "" };
    return await request({ method: "GET", path: stacks, query });
  }
  const project = assertSegment(args.project, "project");
  if (project === "new" || !PROJECT_NAME.test(project)) {
    throw new Error("project is not valid");
  }
  const path = `${stacks}/${encodeURIComponent(project)}`;
  if (name === "pisces_stack_get") return await request({ method: "GET", path });

  const action = name.slice("pisces_stack_".length);
  if (args.repull !== undefined && typeof args.repull !== "boolean") {
    throw new Error("repull must be a boolean");
  }
  let spec;
  if (action === "create" || action === "update") {
    if (typeof args.compose !== "string" || !args.compose.trim()) {
      throw new Error("compose is required");
    }
    if (Buffer.byteLength(args.compose) > 1_048_576) {
      throw new Error("compose must be at most 1 MB");
    }
    if (args.env !== undefined) throw new Error("Stack proposals cannot set stack.env values");
    const json = { project, compose: args.compose };
    if (action === "update" && args.repull !== undefined) json.repull = args.repull;
    spec = action === "create" ? { method: "POST", path: stacks, json } : { method: "PUT", path, json };
  } else if (action === "delete") {
    spec = { method: "DELETE", path };
  } else {
    spec = { method: "POST", path: `${path}/${action}` };
    if (action === "restart" && args.repull !== undefined) spec.json = { repull: args.repull };
  }
  return mutation(request, spec, `stack-${action}`, { endpointId, project });
}

export async function dispatch(request, name, args = {}) {
  switch (name) {
    case "pisces_health":
      return await request({ method: "GET", path: "/api/health" });
    case "pisces_endpoints_list":
      return await request({ method: "GET", path: "/api/endpoints" });
    case "pisces_endpoint_overview": {
      const endpointId = assertSegment(args.endpointId, "endpointId");
      return await request({ method: "GET", path: `/api/endpoints/${encodeURIComponent(endpointId)}/overview` });
    }
    case "pisces_container_list": {
      const endpointId = assertSegment(args.endpointId, "endpointId");
      const query = { limit: limitCount(args.limit), state: args.state ?? "", q: args.q ?? "" };
      return await request({
        method: "GET",
        path: `/api/endpoints/${encodeURIComponent(endpointId)}/containers`,
        query,
      });
    }
    case "pisces_container_get": {
      const endpointId = assertSegment(args.endpointId, "endpointId");
      const containerId = assertSegment(args.containerId, "containerId");
      return await request({
        method: "GET",
        path: `/api/endpoints/${encodeURIComponent(endpointId)}/containers/${encodeURIComponent(containerId)}`,
      });
    }
    case "pisces_container_logs": {
      const endpointId = assertSegment(args.endpointId, "endpointId");
      const containerId = assertSegment(args.containerId, "containerId");
      const body = await request({
        method: "GET",
        path: `/api/endpoints/${encodeURIComponent(endpointId)}/containers/${encodeURIComponent(containerId)}/logs`,
        query: { tail: tailCount(args.tail) },
      });
      const lines = Array.isArray(body?.lines)
        ? body.lines.map((line) => {
            const time = line?.time ? `[${line.time}] ` : "";
            const stream = line?.stream ? `${line.stream} ` : "";
            return `${time}${stream}${line?.text ?? ""}`;
          })
        : [];
      return lines.join("\n");
    }
    case "pisces_container_start":
    case "pisces_container_stop":
    case "pisces_container_restart": {
      const endpointId = assertSegment(args.endpointId, "endpointId");
      const containerId = assertSegment(args.containerId, "containerId");
      const action = name.slice("pisces_container_".length);
      return mutation(request, {
        method: "POST",
        path: `/api/endpoints/${encodeURIComponent(endpointId)}/containers/${encodeURIComponent(containerId)}/${action}`,
      }, action, { endpointId, containerId });
    }
    case "pisces_stack_list":
    case "pisces_stack_get":
    case "pisces_stack_create":
    case "pisces_stack_update":
    case "pisces_stack_start":
    case "pisces_stack_stop":
    case "pisces_stack_restart":
    case "pisces_stack_delete":
      return await dispatchStack(request, name, args);
    default:
      throw new Error(`Unknown tool ${name}`);
  }
}

// Compose bodies and API errors can include credentials. Only audit validated
// identifiers and flags, even for invalid or rejected stack requests.
function resourceAuditArgs(args) {
  const out = {};
  if (typeof args.endpointId === "string" && /^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(args.endpointId)) {
    out.endpointId = args.endpointId;
  }
  if (typeof args.project === "string" && PROJECT_NAME.test(args.project)) out.project = args.project;
  if (typeof args.containerId === "string" && /^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(args.containerId)) {
    out.containerId = args.containerId;
  }
  if (typeof args.repull === "boolean") out.repull = args.repull;
  return out;
}

export async function handleRpc(message, request, audit = null) {
  if (!message || typeof message !== "object" || Array.isArray(message)) {
    return { jsonrpc: "2.0", id: null, error: { code: -32600, message: "Invalid request" } };
  }
  const { id, method, params } = message;
  if (typeof method !== "string") {
    if (id == null) return null;
    return { jsonrpc: "2.0", id, error: { code: -32600, message: "Invalid request" } };
  }
  if (method.startsWith("notifications/")) return null;
  if (method === "initialize") {
    noteClient(audit, params?.clientInfo);
    const requested = params?.protocolVersion;
    const protocolVersion = SUPPORTED_PROTOCOLS.includes(requested) ? requested : "2024-11-05";
    return {
      jsonrpc: "2.0",
      id,
      result: {
        protocolVersion,
        capabilities: { tools: { listChanged: false } },
        serverInfo: { name: "pisces-ai", version: "0.1.0" },
        instructions:
          "Pending means queued for operator approval, not executed. With both Immediate grants, lifecycle calls can return applied: Docker completed the operation, not a service health check. Check the resource before retrying an unverified action. List and get include aiAccess.lifecycle, aiAccess.credential and aiAccess.limit for this credential. Stack Immediate covers stack actions only.",
      },
    };
  }
  if (method === "ping") return { jsonrpc: "2.0", id, result: {} };
  if (method === "tools/list") return { jsonrpc: "2.0", id, result: { tools: TOOLS } };
  if (method === "tools/call") {
    const name = params?.name;
    const toolArgs =
      params?.arguments && typeof params.arguments === "object" && !Array.isArray(params.arguments)
        ? params.arguments
        : {};
    const startedAtMs = Date.now();
    if (typeof name !== "string" || !name) {
      const message = "tools/call needs a tool name";
      writeToolAudit(audit, { tool: "", args: toolArgs, startedAtMs, outcome: "error", error: message });
      return toolError(id, message);
    }
    const resourceTool = /^pisces_(stack|container)_/.test(name);
    const auditArgs = resourceTool ? resourceAuditArgs(toolArgs) : toolArgs;
    try {
      const value = await dispatch(request, name, toolArgs);
      const text = typeof value === "string" ? value : JSON.stringify(value, null, 2);
      writeToolAudit(audit, { tool: name, args: auditArgs, startedAtMs, outcome: "ok", error: null });
      return {
        jsonrpc: "2.0",
        id,
        result: { content: [{ type: "text", text: clip(text) }] },
      };
    } catch (err) {
      const message = (err instanceof Error ? err.message : String(err)).replace(/pisces_agent_[\w.-]+/g, "[REDACTED]");
      const error = resourceTool ? (message.match(/^Pisces API \d{3}/)?.[0] ?? "Resource request failed") : message;
      writeToolAudit(audit, { tool: name, args: auditArgs, startedAtMs, outcome: "error", error });
      return toolError(id, message);
    }
  }
  if (id == null) return null;
  return { jsonrpc: "2.0", id, error: { code: -32601, message: `Method not found: ${method}` } };
}

function toolError(id, text) {
  return {
    jsonrpc: "2.0",
    id,
    result: { content: [{ type: "text", text }], isError: true },
  };
}

function clip(text) {
  if (text.length <= MAX_TEXT) return text;
  return `${text.slice(0, MAX_TEXT)}\n… truncated ${text.length - MAX_TEXT} bytes`;
}

function writeMessage(message) {
  process.stdout.write(`${JSON.stringify(message)}\n`);
}

async function onLine(line, request, audit) {
  let message;
  try {
    message = JSON.parse(line);
  } catch {
    writeMessage({ jsonrpc: "2.0", id: null, error: { code: -32700, message: "Parse error" } });
    return;
  }
  const response = await handleRpc(message, request, audit);
  if (response) writeMessage(response);
}

function main() {
  const baseUrl = resolveBaseUrl();
  const token = resolveCredential();
  const request = makeClient(baseUrl, token);
  const audit = openAudit(process.env, "pisces", [token]);
  let buffer = "";
  let chain = Promise.resolve();
  process.stdin.setEncoding("utf8");
  process.stdin.on("data", (chunk) => {
    buffer += chunk;
    while (true) {
      const nl = buffer.indexOf("\n");
      if (nl < 0) break;
      const line = buffer.slice(0, nl).replace(/\r$/, "").trim();
      buffer = buffer.slice(nl + 1);
      if (!line) continue;
      chain = chain.then(() => onLine(line, request, audit)).catch((err) => {
        process.stderr.write(`pisces-mcp: ${err.message}\n`);
      });
    }
  });
  process.stdin.on("end", () => {
    chain.finally(() => process.exit(0));
  });
}

function isDirectRun() {
  const entry = process.argv[1];
  if (!entry) return false;
  const left = path.resolve(entry);
  const right = path.resolve(fileURLToPath(import.meta.url));
  return process.platform === "win32" ? left.toLowerCase() === right.toLowerCase() : left === right;
}

if (isDirectRun()) {
  try {
    main();
  } catch (err) {
    process.stderr.write(`pisces-mcp: ${err.message}\n`);
    process.exit(1);
  }
}
