"use client";

import { useEffect, useState } from "react";
import Link from "next/link";
import { ApiError, api } from "../../../lib/api";
import { labels, levels } from "../../../lib/ai-access";
import { atTime, left } from "../../../lib/format";
import type { AgentCredential, AiAccessItem, AiAccessState, Endpoint, IssuedCredential, StackAiAccessItem } from "../../../lib/types";
import { Dialog, ErrorState, Icon, Loading } from "../../../components/bits";
import { AiAccessTabs } from "../../../components/ai-access-tabs";
import { AiAccessBadge } from "../../../components/container-ai-access";
import { PageFrame, useConsole } from "../../../components/shell";

type Capability = AgentCredential["accessTier"];

const capabilityHelp: Record<Capability, string> = {
  locked: "The token can list endpoints and container rows only. No details, logs, or changes.",
  read: "The token can read container logs and inspect redacted container and stack details where their policies allow it. It cannot create proposals.",
  operate: "Request changes. An operator must approve each proposal.",
  immediate: "Can start, stop or restart resources set to Immediate without approval. This includes future Immediate grants on endpoints this credential can access.",
};

function statusLabel(state: AgentCredential["state"]): string {
  switch (state) {
    case "active":
      return "ACTIVE";
    case "expired":
      return "EXPIRED";
    case "idle":
      return "IDLE";
    case "revoked":
      return "REVOKED";
    case "none":
      return "NONE";
  }
}

function idleSeconds(text: string): number | null {
  if (!/^\d+$/.test(text)) return null;
  const days = Number(text);
  if (days > 30) return null;
  return days * 86400;
}

function ttlLabel(secs: number): string {
  if (secs === 365 * 86400) return "365 days";
  if (secs > 0 && secs % 86400 === 0) return `${secs / 86400} days`;
  if (secs > 0 && secs % 3600 === 0) return `${secs / 3600} hours`;
  return secs > 0 ? `${secs} seconds` : "—";
}

export default function AiAccessPage() {
  return (
    <PageFrame title="AI access" crumbs={[{ label: "AI access" }]}>
      <CredentialScreen />
    </PageFrame>
  );
}

function CredentialScreen() {
  const { username } = useConsole();
  const [credentials, setCredentials] = useState<AgentCredential[]>([]);
  const [status, setStatus] = useState<"loading" | "ready" | "error">("loading");
  const [message, setMessage] = useState("");
  const [attempts, setAttempts] = useState(0);
  const [at, setAt] = useState<Date | undefined>();
  const [issued, setIssued] = useState<IssuedCredential | null>(null);
  const [revoking, setRevoking] = useState<AgentCredential | null>(null);
  const [chooserOpen, setChooserOpen] = useState(false);
  const [capability, setCapability] = useState<Capability>("read");
  const [idleDays, setIdleDays] = useState("7");
  const [busy, setBusy] = useState("");
  const [alert, setAlert] = useState("");
  const [pending, setPending] = useState(0);

  async function load(retry: boolean) {
    if (retry) setAttempts((n) => n + 1);
    setStatus("loading");
    try {
      const body = await api<{ items: AgentCredential[] }>("/api/agent/credentials");
      setCredentials(body.items);
      setStatus("ready");
    } catch (err) {
      setMessage(err instanceof ApiError ? err.message : "The API did not answer within 10 seconds. Nothing on this page was changed.");
      setAt(new Date());
      setStatus("error");
    }
  }

  useEffect(() => { void load(false); }, []);

  useEffect(() => {
    let live = true;
    async function proposals() {
      try {
        const body = await api<{ items: { status: string }[] }>("/api/proposals");
        if (live) setPending(body.items.filter((item) => item.status === "pending").length);
      } catch {
        // The queue count is decoration; the tab still opens.
      }
    }
    void proposals();
    return () => { live = false; };
  }, [credentials]);

  function openChooser() {
    setCapability("read");
    setIdleDays("7");
    setAlert("");
    setRevoking(null);
    setChooserOpen(true);
  }

  async function issue() {
    const idle = idleSeconds(idleDays);
    if (idle === null) {
      setAlert("Idle expiry must be a whole number of days from 0 through 30.");
      return;
    }
    setBusy("issue");
    setAlert("");
    try {
      const body = await api<IssuedCredential>("/api/agent/credentials", {
        method: "POST",
        body: { idleSecs: idle, capability },
      });
      setIssued(body);
      setChooserOpen(false);
      await load(false);
    } catch (err) {
      setAlert(err instanceof ApiError ? err.message : "The API did not answer within 10 seconds. Nothing changed.");
    } finally {
      setBusy("");
    }
  }

  async function revoke() {
    if (!revoking) return;
    setBusy("revoke");
    setAlert("");
    try {
      await api(`/api/agent/credentials/${encodeURIComponent(revoking.id)}`, { method: "DELETE" });
      setRevoking(null);
      await load(false);
    } catch (err) {
      const text = err instanceof ApiError ? err.message : "The API did not answer within 10 seconds.";
      setRevoking(null);
      setAlert(`Revoke failed. ${text}`);
    } finally {
      setBusy("");
    }
  }

  const canPropose = credentials.some((item) => item.state === "active" && (item.accessTier === "operate" || item.accessTier === "immediate"));

  return (
    <div className="stack">
      <AiAccessTabs pending={pending} />
      {alert ? <div className="alert bad" role="alert">{alert}</div> : null}
      {status === "loading" && credentials.length === 0 ? <Loading noun="agent credentials" /> : null}
      {status === "error" ? (
        <ErrorState
          title="The Pisces API did not answer within 10 seconds. Nothing on this page was changed."
          message={message}
          attempts={attempts}
          at={at}
          onRetry={() => void load(true)}
        />
      ) : null}
      {status === "ready" ? (
        <section className="widget">
          <div className="widget-head">
            <div className="widget-title"><Icon name="user" /> Agent credentials</div>
            <div className="grow" />
            <button className="btn primary" type="button" disabled={Boolean(busy)} onClick={openChooser}>
              {busy === "issue" ? "Issuing…" : "Issue credential"}
            </button>
          </div>
          <p className="ai-help" style={{ padding: "0 16px" }}>
            Every token expires 365 days after issue. To grant Immediate, issue a new credential.
            Existing tokens keep their capabilities until revoked or expired. Pisces keeps verifiers, never secrets.
          </p>
          {credentials.length === 0 ? (
            <p className="ai-help" style={{ padding: "0 16px 16px" }}>
              No agent can call this install until you issue a credential.
            </p>
          ) : (
            <div className="table-wrap">
              <table>
                <thead>
                  <tr>
                    <th>Credential</th>
                    <th>Capability</th>
                    <th>Status</th>
                    <th>Expires</th>
                    <th>Idle deadline</th>
                    <th>Last used</th>
                    <th>Actions</th>
                  </tr>
                </thead>
                <tbody>
                  {credentials.map((item) => (
                    <tr key={item.id}>
                      <td className="cell-secondary mono" title={item.id}>{item.id}</td>
                      <td className="cell-status">{labels[item.accessTier]}</td>
                      <td className="cell-status">{statusLabel(item.state)}</td>
                      <td className="cell-secondary" title={`TTL ${ttlLabel(item.ttlSecs)}`}>
                        {item.state === "active" ? `${atTime(item.expiresAt)} (${left(item.expiresAt)})` : atTime(item.expiresAt)}
                      </td>
                      <td className="cell-secondary">{item.idleDeadline ? `${atTime(item.idleDeadline)} (${left(item.idleDeadline)})` : "Disabled"}</td>
                      <td className="cell-secondary">{item.lastUsedAt ? atTime(item.lastUsedAt) : "Never"}</td>
                      <td className="cell-action">
                        <button
                          className="btn danger"
                          type="button"
                          disabled={Boolean(busy) || item.state === "revoked"}
                          onClick={() => setRevoking(item)}
                        >
                          Revoke
                        </button>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
          <p className="ai-help" style={{ padding: "0 16px 16px" }}>
            The token and the policy for each container or stack must both allow access. Stack and container
            policies are independent: a stack Immediate grant covers stack actions only. Direct start, stop
            and ordinary restart need both grants Immediate; an Operate credential still queues a proposal.
            Immediate actions appear in the <Link href="/audit-log">Audit log</Link>.
          </p>
        </section>
      ) : null}
      {status === "ready" ? (
        <>
          <AuthorizedResources kind="container" />
          <AuthorizedResources kind="stack" />
        </>
      ) : null}
      {status === "ready" && (canPropose || pending > 0) ? (
        <p className="ai-help">
          <Link className="ai-link" href="/ai-access/proposals">
            {pending === 0 ? "Open the proposal queue." : `Review ${pending} pending proposal${pending === 1 ? "" : "s"}.`}
          </Link>
        </p>
      ) : null}
      {chooserOpen ? (
        <Dialog title="Issue an agent credential" onClose={() => setChooserOpen(false)}>
          <>
            <p>
              The token expires 365 days after it is issued. Choose the capability this token carries;
              existing tokens keep their own capability and stay valid.
            </p>
            <label className="label">
              Capability
              <select
                className="select"
                data-focus="first"
                value={capability}
                onChange={(event) => setCapability(event.target.value as Capability)}
              >
                {levels.map((choice) => (
                  <option key={choice} value={choice}>{labels[choice]}</option>
                ))}
              </select>
            </label>
            <p className="help" role="status">{capabilityHelp[capability]}</p>
            <label className="label">
              Idle expiry (days)
              <input
                className="field"
                inputMode="numeric"
                value={idleDays}
                onChange={(event) => setIdleDays(event.target.value)}
              />
            </label>
            <p className="help">
              0 disables idle expiry. The credential still ends at its absolute 365-day expiry. The default
              is 7 days without a successful use.
            </p>
            <div className="dialog-actions">
              <button className="btn" type="button" onClick={() => setChooserOpen(false)}>Cancel</button>
              <button className="btn primary" type="button" disabled={Boolean(busy)} onClick={() => void issue()}>
                {busy === "issue" ? "Issuing…" : capability === "immediate" ? "Issue Immediate credential" : "Issue credential"}
              </button>
            </div>
          </>
        </Dialog>
      ) : null}
      {issued ? <IssuedDialog issued={issued} onDone={() => setIssued(null)} /> : null}
      {revoking ? (
        <Dialog title="Revoke this agent credential?" onClose={() => setRevoking(null)}>
          <>
            <p>
              Calls with {revoking.id} stop at once. Other credentials keep their own capability and validity.
              Your browser session keeps working, and container and stack policies stay the same.
            </p>
            <div className="dialog-actions">
              <button className="btn" data-focus="first" type="button" onClick={() => setRevoking(null)}>Cancel</button>
              <button className="btn danger" type="button" disabled={Boolean(busy)} onClick={() => void revoke()}>
                {busy === "revoke" ? "Revoking…" : "Revoke"}
              </button>
            </div>
          </>
        </Dialog>
      ) : null}
      {status === "ready" ? (
        <p className="note">
          Confirm and reject run as {username || "the operator"} in this browser.
        </p>
      ) : null}
    </div>
  );
}

type PolicyRow = { endpoint: Endpoint; id: string; name: string; state: AiAccessState };

function AuthorizedResources({ kind }: { kind: "container" | "stack" }) {
  const { endpoints, ready } = useConsole();
  const [rows, setRows] = useState<PolicyRow[] | null>(null);
  const [unavailable, setUnavailable] = useState<string[]>([]);
  const [locking, setLocking] = useState("");
  const [error, setError] = useState("");
  const stack = kind === "stack";
  const base = stack ? "/api/ai-access/stacks" : "/api/ai-access";
  const title = stack ? "Authorized stacks" : "Authorized containers";

  useEffect(() => {
    if (!ready) return;
    let live = true;
    async function collect() {
      const policies: PolicyRow[] = [];
      const failed: string[] = [];
      for (const endpoint of endpoints) {
        if (endpoint.kind !== "docker") continue;
        try {
          const { items } = await api<{ items: (AiAccessItem | StackAiAccessItem)[] }>(`${base}/${endpoint.id}`);
          for (const item of items) {
            const id = "project" in item ? item.project : item.containerId;
            const name = "project" in item ? item.project : item.containerName;
            policies.push({ endpoint, id, name, state: item.forcedLocked ? "locked" : item.state });
          }
        } catch {
          failed.push(endpoint.name);
        }
      }
      if (live) {
        setRows(policies);
        setUnavailable(failed);
      }
    }
    void collect();
    return () => { live = false; };
  }, [base, endpoints, ready]);

  function policyPath(row: PolicyRow) {
    return `${base}/${row.endpoint.id}/${encodeURIComponent(row.id)}`;
  }

  async function lock(row: PolicyRow) {
    const path = policyPath(row);
    setLocking(path);
    setError("");
    try {
      await api(path, { method: "PUT", body: { state: "locked" } });
      setRows((current) => current?.map((item) =>
        item.endpoint.id === row.endpoint.id && item.id === row.id ? { ...item, state: "locked" } : item
      ) ?? null);
    } catch (err) {
      setError(err instanceof ApiError ? err.message : `Lock failed. Access to ${row.name} did not change.`);
    } finally {
      setLocking("");
    }
  }

  const open = rows?.filter((row) => row.state !== "locked") ?? [];

  return (
    <section className="widget" aria-label={title}>
      <div className="widget-head">
        <div className="widget-title">{title}</div>
        <div className="grow" />
        {rows && unavailable.length === 0 ? (
          <span className="note" role="status">
            {levels.map((level) => `${rows.filter((row) => row.state === level).length} ${labels[level]}`).join(" · ")}
          </span>
        ) : null}
      </div>
      {error ? <div className="alert bad" role="alert">{error}</div> : null}
      {unavailable.length > 0 ? (
        <div className="alert" role="alert">Could not load {kind} policies for {unavailable.join(", ")}.</div>
      ) : null}
      {!rows ? <Loading noun={`${kind} policies`} /> : null}
      {rows && open.length === 0 && unavailable.length === 0 ? (
        <p className="ai-help" style={{ padding: "0 16px 16px" }}>
          All {kind}s are Locked by default. None currently allow agent access.
        </p>
      ) : null}
      {open.length > 0 ? (
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th>{stack ? "Stack" : "Container"}</th>
                <th>Environment</th>
                <th>Resource policy</th>
                <th>Actions</th>
              </tr>
            </thead>
            <tbody>
              {open.map((row) => {
                const path = policyPath(row);
                const href = `/e/${row.endpoint.id}/${kind}s/${encodeURIComponent(row.id)}${stack ? "?tab=stack" : ""}`;
                const label = `Lock ${kind} ${row.name} on ${row.endpoint.name}`;
                return (
                  <tr key={path}>
                    <td className="name-cell cell-name" title={row.name}>
                      <Link className="name-link" href={href} translate="no">{row.name}</Link>
                    </td>
                    <td className="cell-secondary">{row.endpoint.name}</td>
                    <td className="cell-status"><AiAccessBadge access={{ state: row.state, forcedLocked: false, reason: "" }} /></td>
                    <td className="cell-action">
                      <div className="ai-policy-actions">
                        {row.state === "operate" || row.state === "immediate" ? (
                          <Link className="btn" href="/ai-access/proposals">Proposals</Link>
                        ) : null}
                        <button
                          className="btn"
                          type="button"
                          disabled={Boolean(locking)}
                          title={label}
                          aria-label={label}
                          onClick={() => void lock(row)}
                        >
                          {locking === path ? "Locking…" : "Lock"}
                        </button>
                      </div>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      ) : null}
    </section>
  );
}

function copyWithSelection(text: string): boolean {
  const area = document.createElement("textarea");
  area.value = text;
  area.readOnly = true;
  area.style.position = "fixed";
  area.style.top = "0";
  area.style.left = "0";
  area.style.width = "1px";
  area.style.height = "1px";
  area.style.opacity = "0";
  document.body.appendChild(area);
  area.focus();
  area.select();
  try {
    return document.execCommand("copy");
  } catch {
    return false;
  } finally {
    area.remove();
  }
}

function IssuedDialog({ issued, onDone }: { issued: IssuedCredential; onDone: () => void }) {
  const [saved, setSaved] = useState(false);
  const [copied, setCopied] = useState(false);

  async function copy() {
    if (!navigator.clipboard) {
      setCopied(copyWithSelection(issued.secret));
      return;
    }
    try {
      await navigator.clipboard.writeText(issued.secret);
      setCopied(true);
    } catch {
      setCopied(copyWithSelection(issued.secret));
    }
  }

  return (
    <div className="scrim">
      <div className="dialog" role="dialog" aria-modal="true" aria-labelledby="issued-title">
        <h2 id="issued-title">Credential issued</h2>
        <p>Copy the secret now. This is the only time Pisces shows it — only a verifier is stored.</p>
        <div className="secret-row">
          <code>{issued.secret}</code>
          <button className="btn" data-focus="first" type="button" onClick={() => void copy()}>
            {copied ? "Copied" : "Copy"}
          </button>
        </div>
        <p className="ai-help">
          Expires {atTime(issued.expiresAt)} ({left(issued.expiresAt)}). TTL {ttlLabel(issued.ttlSecs)}.
          Capability {labels[issued.accessTier]}. Idle deadline{" "}
          {issued.idleDeadline ? `${atTime(issued.idleDeadline)} (${left(issued.idleDeadline)})` : "disabled"}.
          Store it in the agent&apos;s own configuration. Do not put it in a container environment
          variable, a Docker label, or a shared log.
        </p>
        <label className="check" style={{ width: "auto", height: "auto", justifyItems: "start", gridAutoFlow: "column", gap: 8, margin: "12px 0" }}>
          <input type="checkbox" checked={saved} onChange={(event) => setSaved(event.target.checked)} />
          <span>I saved the secret.</span>
        </label>
        <div className="dialog-actions">
          <button className="btn primary" type="button" disabled={!saved} onClick={onDone}>Done</button>
        </div>
      </div>
    </div>
  );
}
