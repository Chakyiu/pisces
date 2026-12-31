import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import fs from "node:fs";
import { createServer } from "node:http";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { openAudit } from "../mcp-audit.mjs";
import {
  assertSegment,
  dispatch,
  handleRpc,
  makeClient,
  parseApiError,
  resolveBaseUrl,
  resolveCredential,
} from "./server.mjs";

const serverPath = path.join(path.dirname(fileURLToPath(import.meta.url)), "server.mjs");

test("resolveBaseUrl and resolveCredential", () => {
  assert.equal(resolveBaseUrl({}).href, "http://127.0.0.1:8787/");
  assert.throws(() => resolveBaseUrl({ PISCES_API_URL: "ftp://x" }), /http/);
  assert.throws(() => resolveCredential({}), /PISCES_AGENT_CREDENTIAL/);
  assert.throws(() => resolveCredential({ PISCES_AGENT_CREDENTIAL: "bad" }), /pisces_agent_/);
  const token = "pisces_agent_deadbeef";
  assert.equal(resolveCredential({ PISCES_AGENT_CREDENTIAL: token }), token);
});

test("assertSegment rejects path segments", () => {
  assert.throws(() => assertSegment("../x", "endpointId"), /not valid/);
  assert.equal(assertSegment("local", "endpointId"), "local");
});

test("parseApiError reads the Pisces envelope", () => {
  const message = parseApiError(
    403,
    Buffer.from(JSON.stringify({ error: { message: "The agent has no access." } })),
  );
  assert.match(message, /403/);
  assert.match(message, /no access/);
});

test("bad ids never reach the API", async () => {
  let called = false;
  await assert.rejects(
    () =>
      dispatch(
        async () => {
          called = true;
        },
        "pisces_container_start",
        { endpointId: "local", containerId: "../x" },
      ),
    /not valid/,
  );
  assert.equal(called, false);
});

test("dispatch maps lifecycle calls to proposals", async () => {
  const calls = [];
  const request = async (spec) => {
    calls.push(spec);
    if (spec.method === "POST" && spec.path.endsWith("/start")) {
      return { status: 202, body: { id: "prp_1", status: "pending", action: "start", expiresAt: 999 } };
    }
    return {};
  };
  const result = await dispatch(request, "pisces_container_start", {
    endpointId: "local",
    containerId: "abc",
  });
  assert.equal(result.proposalId, "prp_1");
  assert.match(calls[0].path, /\/start$/);
});

test("stack arguments are validated before sending an API request", async () => {
  const request = async () => assert.fail("invalid stack arguments reached the API");
  const target = { endpointId: "local", project: "web" };
  for (const project of ["", "../x", "bad/name", "new", "Upper", "a.b", "a".repeat(64)]) {
    await assert.rejects(dispatch(request, "pisces_stack_delete", { ...target, project }), /project/);
  }
  await assert.rejects(dispatch(request, "pisces_stack_list", { endpointId: "../x" }), /endpointId/);
  await assert.rejects(dispatch(request, "pisces_stack_list", { ...target, limit: 51 }), /limit/);
  await assert.rejects(dispatch(request, "pisces_stack_create", target), /compose/);
  await assert.rejects(dispatch(request, "pisces_stack_update", { ...target, compose: " " }), /compose/);
  await assert.rejects(
    dispatch(request, "pisces_stack_update", { ...target, compose: "services: {}", env: [] }),
    /stack.env/,
  );
  await assert.rejects(dispatch(request, "pisces_stack_restart", { ...target, repull: "false" }), /repull/);
  await assert.rejects(dispatch(request, "pisces_stack_apply", target), /Unknown tool/);
});

test("both tool families require unambiguous status, action and identity; never retry", async () => {
  for (const [name, target, action] of [
    ["pisces_container_restart", { endpointId: "local", containerId: "web" }, "restart"],
    ["pisces_stack_restart", { endpointId: "local", project: "web" }, "stack-restart"],
  ]) {
    const applied = { ...target, action, status: "applied" };
    const queued = { id: "prp_1", status: "pending", action };
    assert.deepEqual(await dispatch(async () => ({ status: 200, body: applied }), name, target),
      { ...applied, message: "Applied without operator approval." });
    for (const reply of [
      null, {}, { status: 204 }, { status: 202, body: applied }, { status: 200, body: queued },
      { status: 202, body: { ...queued, id: " " } }, { status: 202, body: { ...queued, status: "confirmed" } },
      { status: 200, body: { ...applied, endpointId: "other" } },
      { status: 200, body: { ...applied, proposalId: "prp_1" } },
      { status: 200, body: { ...applied, action: "stop" } },
      new Error("timeout PASSWORD=private-value"),
    ]) {
      let count = 0;
      const response = await handleRpc({ id: 1, method: "tools/call", params: { name, arguments: target } }, async () => {
        count++;
        if (reply instanceof Error) throw reply;
        return reply;
      });
      assert.equal(count, 1);
      assert.equal(response.result.isError, true);
      assert.equal(response.result.content[0].text, "Completion unverified. Check the resource before retrying.");
    }
  }
  const target = { endpointId: "local", project: "web" };
  for (const action of ["create", "update", "delete", "restart"]) {
    const response = { status: 200, body: { ...target, action: `stack-${action}`, status: "applied" } };
    await assert.rejects(dispatch(async () => response, `pisces_stack_${action}`,
      { ...target, compose: "services: {}", repull: true }), /Completion unverified/);
  }
  assert.equal(parseApiError(502, Buffer.from('{"error":{"code":"immediate_failed","message":"SECRET=value"}}')),
    "Pisces API 502: Immediate action failed.");
});

test("tools/call writes an audit record and list does not", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pisces-mcp-audit-"));
  const logPath = path.join(dir, "pisces.jsonl");
  const audit = openAudit(
    {
      PISCES_MCP_AUDIT_LOG: logPath,
      PISCES_MCP_AUDIT_CONFIG: path.join(dir, "missing.json"),
    },
    "pisces",
    ["pisces_agent_testsecret"],
  );
  try {
    await handleRpc(
      {
        jsonrpc: "2.0",
        id: 1,
        method: "initialize",
        params: { protocolVersion: "2024-11-05", clientInfo: { name: "tester", version: "1" } },
      },
      async () => ({}),
      audit,
    );
    const ok = await handleRpc(
      {
        jsonrpc: "2.0",
        id: 2,
        method: "tools/call",
        params: { name: "pisces_health", arguments: { endpointId: "local" } },
      },
      async () => ({ ok: true }),
      audit,
    );
    assert.notEqual(ok.result.isError, true);
    const bad = await handleRpc(
      {
        jsonrpc: "2.0",
        id: 3,
        method: "tools/call",
        params: { name: "pisces_health", arguments: { token: "pisces_agent_testsecret" } },
      },
      async () => {
        throw new Error("boom pisces_agent_testsecret");
      },
      audit,
    );
    assert.equal(bad.result.isError, true);
    assert.doesNotMatch(bad.result.content[0].text, /testsecret/);
    await handleRpc({ jsonrpc: "2.0", id: 4, method: "tools/list" }, async () => ({}), audit);
    const rows = fs
      .readFileSync(logPath, "utf8")
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line));
    assert.equal(rows.length, 2);
    assert.equal(rows[0].outcome, "ok");
    assert.equal(rows[0].tool, "pisces_health");
    assert.equal(rows[0].args.endpointId, "local");
    assert.deepEqual(rows[0].client, { name: "tester", version: "1" });
    assert.equal(rows[1].outcome, "error");
    assert.equal(rows[1].args.token, "[REDACTED]");
    assert.equal(rows[1].error, "boom [REDACTED]");
    assert.equal(fs.readFileSync(logPath, "utf8").includes("testsecret"), false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("stdio server talks to Pisces", async () => {
  const seen = [];
  const stacks = "/api/endpoints/local/stacks";
  const stack = `${stacks}/web_1`;
  const mutations = new Map([
    [`POST ${stacks}`, "stack-create"],
    [`PUT ${stack}`, "stack-update"],
    [`POST ${stack}/start`, "stack-start"],
    [`POST ${stack}/stop`, "stack-stop"],
    [`POST ${stack}/restart`, "stack-restart"],
    [`DELETE ${stack}`, "stack-delete"],
  ]);
  function json(res, status, payload) {
    res.statusCode = status;
    res.setHeader("Content-Type", "application/json");
    res.end(JSON.stringify(payload));
  }
  const api = createServer(async (req, res) => {
    let body = "";
    for await (const chunk of req) body += chunk;
    seen.push({ url: req.url, auth: req.headers.authorization ?? "", body: body ? JSON.parse(body) : null });
    const url = req.url ?? "";
    if (url === "/api/health") {
      json(res, 200, { ok: true });
      return;
    }
    if (url === "/api/endpoints") {
      json(res, 200, [{ id: "local", name: "local", kind: "docker" }]);
      return;
    }
    if (url.startsWith("/api/endpoints/local/containers/abc/start") && req.method === "POST") {
      json(res, 202, { id: "prp_9", status: "pending", action: "start", expiresAt: 1234 });
      return;
    }
    if (url === "/api/endpoints/local/containers/abc/restart" || url === `${stacks}/fast/stop`) {
      const target = url.endsWith("/restart") ? { action: "restart", containerId: "abc" } : { action: "stack-stop", project: "fast" };
      json(res, 200, { ...target, endpointId: "local", status: "applied", payload: "private-value" });
      return;
    }
    if (url.startsWith("/api/endpoints/local/containers?") && req.method === "GET") {
      json(res, 200, {
        items: [{
          id: "abc",
          name: "web",
          aiAccess: { state: "immediate", credential: "operate", lifecycle: "proposal", limit: "credential" },
        }],
        total: 1,
        nextCursor: null,
      });
      return;
    }
    if (url.startsWith(`${stacks}?`) && req.method === "GET") {
      json(res, 200, {
        items: [{
          project: "web_1",
          aiAccess: { state: "immediate", credential: "immediate", lifecycle: "immediate", limit: "none" },
        }],
        total: 1,
        nextCursor: null,
      });
      return;
    }
    if (url === stack && req.method === "GET") {
      json(res, 200, {
        project: "web_1",
        env: [{ key: "PASSWORD", value: "" }],
        aiAccess: { state: "immediate", credential: "immediate", lifecycle: "immediate", limit: "none" },
      });
      return;
    }
    if (url === `${stacks}/locked`) {
      json(res, 403, { error: { message: "This stack is locked for the agent. private-value" } });
      return;
    }
    const action = mutations.get(`${req.method} ${url}`);
    if (action) {
      json(res, 202, { id: "prp_10", status: "pending", action, expiresAt: 1234, payload: { compose: "hidden" } });
      return;
    }
    json(res, 500, { error: { message: `unexpected ${req.method} ${url}` } });
  });
  await new Promise((resolve) => api.listen(0, "127.0.0.1", resolve));
  const base = `http://127.0.0.1:${api.address().port}`;

  const auditDir = fs.mkdtempSync(path.join(os.tmpdir(), "pisces-mcp-stdio-"));
  const client = mcpClient(base, auditDir);
  try {
    const init = await client.request("initialize", {
      protocolVersion: "2024-11-05",
      capabilities: {},
      clientInfo: { name: "test", version: "0" },
    });
    assert.equal(init.result.serverInfo.name, "pisces-ai");
    client.notify("notifications/initialized");
    const listed = await client.request("tools/list");
    const tools = listed.result.tools.map((tool) => tool.name);
    for (const action of ["list", "get", "logs", "start", "stop", "restart"]) {
      assert.ok(tools.includes(`pisces_container_${action}`));
    }
    for (const action of ["list", "get", "create", "update", "start", "stop", "restart", "delete"]) {
      assert.ok(tools.includes(`pisces_stack_${action}`));
    }

    const health = JSON.parse(await tool(client, "pisces_health", {}));
    assert.equal(health.ok, true);

    const endpoints = JSON.parse(await tool(client, "pisces_endpoints_list", {}));
    assert.equal(endpoints[0].id, "local");

    const proposal = JSON.parse(
      await tool(client, "pisces_container_start", { endpointId: "local", containerId: "abc" }),
    );
    assert.equal(proposal.proposalId, "prp_9");
    for (const [name, args, action] of [
      ["pisces_container_restart", { containerId: "abc" }, "restart"],
      ["pisces_stack_stop", { project: "fast" }, "stack-stop"],
    ]) {
      const target = { endpointId: "local", ...args };
      assert.deepEqual(JSON.parse(await tool(client, name, target)),
        { ...target, action, status: "applied", message: "Applied without operator approval." });
    }
    const target = { endpointId: "local", project: "web_1" };
    const containers = JSON.parse(await tool(client, "pisces_container_list", { endpointId: "local" }));
    assert.equal(containers.items[0].aiAccess.lifecycle, "proposal");
    assert.equal(containers.items[0].aiAccess.limit, "credential");
    const list = JSON.parse(await tool(client, "pisces_stack_list", {
      endpointId: "local", q: "web", limit: 5, cursor: "10",
    }));
    assert.equal(list.items[0].project, "web_1");
    assert.equal(list.items[0].aiAccess.lifecycle, "immediate");
    const query = new URL(seen.at(-1).url, base).searchParams;
    assert.deepEqual(Object.fromEntries(query), { q: "web", limit: "5", cursor: "10" });
    const detail = JSON.parse(await tool(client, "pisces_stack_get", target));
    assert.deepEqual(detail.env, [{ key: "PASSWORD", value: "" }]);
    assert.equal(detail.aiAccess.lifecycle, "immediate");
    const compose = "services:\n  web:\n    image: nginx\n    environment: {MODE: private-value}\n";
    for (const [action, params, body] of [
      ["create", { compose }, { project: "web_1", compose }],
      ["update", { compose, repull: true }, { project: "web_1", compose, repull: true }],
      ["start", {}, null],
      ["stop", {}, null],
      ["restart", { repull: false }, { repull: false }],
      ["delete", {}, null],
    ]) {
      const result = JSON.parse(await tool(client, `pisces_stack_${action}`, { ...target, ...params }));
      assert.deepEqual(seen.at(-1).body, body);
      assert.equal(result.proposalId, "prp_10");
      assert.equal(result.status, "pending");
      assert.equal(result.action, `stack-${action}`);
      assert.equal(result.expiresAt, 1234);
      assert.match(result.message, /operator confirmation/);
      assert.equal(result.payload, undefined);
    }
    const denied = await client.request("tools/call", {
      name: "pisces_stack_update", arguments: { ...target, project: "locked", compose },
    });
    assert.equal(denied.result.isError, true);
    assert.match(denied.result.content[0].text, /403.*locked/);
    assert.doesNotMatch(denied.result.content[0].text, /private-value/);
    assert.ok(seen.every(({ auth }) => auth === "Bearer pisces_agent_test"));
    const log = fs.readFileSync(path.join(auditDir, "audit.jsonl"), "utf8");
    assert.doesNotMatch(log, /private-value|"compose"|"env"/);
    const records = log.trim().split("\n").map((line) => JSON.parse(line));
    assert.deepEqual(records.find((row) => row.tool === "pisces_stack_update").args, {
      ...target, repull: true,
    });
    assert.equal(records.at(-1).outcome, "error");
    assert.equal(records.at(-1).error, "Pisces API 403");
  } finally {
    await client.stop();
    api.close();
    fs.rmSync(auditDir, { recursive: true, force: true });
  }
});

function mcpClient(baseUrl, auditDir) {
  const child = spawn(process.execPath, [serverPath], {
    env: {
      ...process.env,
      PISCES_API_URL: baseUrl,
      PISCES_AGENT_CREDENTIAL: "pisces_agent_test",
      PISCES_MCP_AUDIT_LOG: path.join(auditDir, "audit.jsonl"),
      PISCES_MCP_AUDIT_CONFIG: path.join(auditDir, "missing.json"),
      PISCES_MCP_AUDIT_RETENTION_DAYS: "30",
    },
    stdio: ["pipe", "pipe", "pipe"],
  });
  let out = "";
  let err = "";
  const waiters = new Map();
  child.stdout.setEncoding("utf8");
  child.stderr.setEncoding("utf8");
  child.stdout.on("data", (chunk) => {
    out += chunk;
    let nl;
    while ((nl = out.indexOf("\n")) >= 0) {
      const line = out.slice(0, nl).trim();
      out = out.slice(nl + 1);
      if (!line) continue;
      const msg = JSON.parse(line);
      const waiter = waiters.get(msg.id);
      if (!waiter) continue;
      waiters.delete(msg.id);
      waiter(msg);
    }
  });
  child.stderr.on("data", (chunk) => {
    err += chunk;
  });
  let next = 1;
  return {
    request(method, params) {
      const id = next++;
      const response = new Promise((resolve, reject) => {
        const timer = setTimeout(() => {
          waiters.delete(id);
          reject(new Error(`timed out on ${method}\nstderr: ${err}`));
        }, 5000);
        waiters.set(id, (msg) => {
          clearTimeout(timer);
          if (msg.error) reject(new Error(msg.error.message));
          else resolve(msg);
        });
      });
      child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
      return response;
    },
    notify(method) {
      child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", method })}\n`);
    },
    async stop() {
      child.kill();
      await Promise.race([
        once(child, "exit").catch(() => {}),
        new Promise((resolve) => setTimeout(resolve, 2000)),
      ]);
    },
  };
}

async function tool(client, name, args) {
  const response = await client.request("tools/call", { name, arguments: args });
  assert.notEqual(response.result.isError, true, response.result?.content?.[0]?.text);
  return response.result.content[0].text;
}
