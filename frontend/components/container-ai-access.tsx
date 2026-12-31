"use client";

import { useEffect, useId, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react";
import Link from "next/link";
import { ApiError, api } from "../lib/api";
import { arrowChoice, grantScopeHelp, immediateGrantHelp, labels, levels, selectPolicy, tones } from "../lib/ai-access";
import { clock } from "../lib/format";
import type { AiAccess, AiAccessLabel, AiAccessState } from "../lib/types";

type AccessCopy = {
  locked: string;
  read: string;
  immediate: string;
  forced: string;
};

function AiAccessControl({
  path,
  noun,
  endpointName,
  targetName,
  copy,
}: {
  path: string;
  noun: "container" | "stack";
  endpointName: string;
  targetName: string;
  copy: AccessCopy;
}) {
  const warningId = useId();
  const [preview, setPreview] = useState(false);
  const [value, setValue] = useState<AiAccess | null>(null);
  const [status, setStatus] = useState<"loading" | "ready" | "error">("loading");
  const [message, setMessage] = useState("");
  const [saving, setSaving] = useState<AiAccessState | null>(null);
  const [saved, setSaved] = useState<Date | null>(null);
  const [failure, setFailure] = useState("");
  const [pending, setPending] = useState<number | null>(null);
  const buttons = useRef<(HTMLButtonElement | null)[]>([]);

  async function load() {
    setStatus("loading");
    try {
      const body = await api<AiAccess>(path);
      setValue(body);
      setStatus("ready");
    } catch (err) {
      setMessage(err instanceof ApiError ? err.message : "The API did not answer within 10 seconds.");
      setStatus("error");
    }
  }

  useEffect(() => {
    void load();
    // The API path is the key; the target never changes under one detail page.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [path]);

  async function save(next: AiAccessState) {
    if (!value || saving || value.forcedLocked || next === value.state || (next === "immediate" && !preview)) return;
    setSaving(next);
    setFailure("");
    try {
      await api(path, {
        method: "PUT",
        body: { state: next },
      });
      setValue({ ...value, state: next });
      setSaved(new Date());
      if (preview) buttons.current[levels.indexOf(next)]?.focus();
    } catch (err) {
      const text = err instanceof ApiError ? err.message : "The API did not answer within 10 seconds.";
      setFailure(`${labels[next]} was not saved. ${text}`);
      buttons.current[levels.indexOf(value.state)]?.focus();
    } finally {
      setPreview(false);
      setSaving(null);
    }
  }

  useEffect(() => {
    if (value?.state !== "operate" && value?.state !== "immediate") {
      setPending(null);
      return;
    }
    let live = true;
    api<{ items: { status: string }[] }>("/api/proposals")
      .then((body) => {
        if (live) setPending(body.items.filter((item) => item.status === "pending").length);
      })
      .catch(() => undefined);
    return () => { live = false; };
  }, [value?.state]);

  function select(choice: AiAccessState) {
    if (!value || saving || value.forcedLocked) return;
    const change = selectPolicy(value.state, choice);
    setPreview(change.preview);
    setFailure("");
    if (change.save) void save(change.save);
  }

  function cancel() {
    if (!value || saving) return;
    setPreview(false);
    buttons.current[levels.indexOf(value.state)]?.focus();
  }

  function onKeyDown(event: ReactKeyboardEvent<HTMLDivElement>) {
    if (!value || saving || value.forcedLocked) return;
    const choice = arrowChoice(preview ? "immediate" : value.state, event.key);
    if (!choice) return;
    event.preventDefault();
    buttons.current[levels.indexOf(choice)]?.focus();
    select(choice);
  }

  if (status === "loading" && !value) {
    return (
      <section className="widget">
        <h2>AI access</h2>
        <div className="widget-pad">
          <div className="skel" />
          <div className="skel" />
          <p className="note">Loading AI access</p>
        </div>
      </section>
    );
  }

  if (status === "error" || !value) {
    return (
      <section className="widget">
        <h2>AI access</h2>
        <div className="widget-pad">
          <div className="alert bad" role="alert">
            <strong>The agent policy for this {noun} could not be read.</strong>
            <p>{message} The agent sees nothing for this {noun} until Pisces can read the policy.</p>
          </div>
          <button className="btn" type="button" onClick={() => void load()}>Try again</button>
        </div>
      </section>
    );
  }

  const current = preview ? "immediate" : value.state;
  const canPropose = value.state === "operate" || value.state === "immediate";

  return (
    <section className="widget" onKeyDown={(event) => {
      if (preview && event.key === "Escape") {
        event.preventDefault();
        cancel();
      }
    }}>
      <div className="widget-head">
        <h2 className="widget-title">AI access</h2>
        <AiAccessBadge access={value} />
      </div>
      <div className="widget-pad">
        {value.forcedLocked ? (
          <div className="alert" role="alert">
            <strong>Locked for the agent — {value.reason}.</strong>
            {value.mount ? <p>Matched mount: <code>{value.mount}</code>.</p> : null}
            <p>{copy.forced} You can still manage it here in the browser.</p>
          </div>
        ) : value.reason ? (
          <p className="ai-help">Locked for the agent because {value.reason}.</p>
        ) : null}
        <div className="bulk ai-seg" role="radiogroup" aria-label={`AI access for ${targetName}`} onKeyDown={onKeyDown}>
          {levels.map((option, index) => {
            const checked = current === option;
            return (
              <button
                key={option}
                ref={(node) => { buttons.current[index] = node; }}
                className="btn"
                type="button"
                role="radio"
                aria-checked={checked}
                aria-disabled={value.forcedLocked || Boolean(saving)}
                aria-describedby={checked && preview ? warningId : undefined}
                tabIndex={checked ? 0 : -1}
                title={value.forcedLocked ? `Not available: ${value.reason}` : undefined}
                disabled={value.forcedLocked}
                onClick={() => select(option)}
              >
                <i className={`sq ${tones[option]}`} />
                {labels[option]}
              </button>
            );
          })}
        </div>
        <p className="ai-help">{current === "operate" ? "Request changes. An operator must approve each proposal." : copy[current]}</p>
        {preview ? (
          <div className="alert ai-confirm">
            <p id={warningId} role="status">
              Enable Immediate for {noun} <strong>{targetName}</strong> on <strong>{endpointName}</strong>?{" "}
              {noun === "stack"
                ? "This can interrupt every service, including containers individually set to Locked."
                : "This can interrupt the service."}
            </p>
            <div className="ai-confirm-actions">
              <button className="btn primary" type="button" aria-describedby={warningId} disabled={Boolean(saving)} onClick={() => void save("immediate")}>
                Enable Immediate for this {noun}
              </button>
              <button className="btn" type="button" disabled={Boolean(saving)} onClick={cancel}>Cancel</button>
            </div>
          </div>
        ) : null}
        <p className="ai-help">Both the credential and this {noun} policy must allow the action. The more restrictive setting wins.</p>
        <p className="ai-help">{grantScopeHelp(noun)}</p>
        {value.state === "immediate" ? <p className="ai-help">{immediateGrantHelp(noun)}</p> : null}
        <p className="ai-help">Your browser session is unrestricted in every state.</p>
        {value.forcedLocked ? (
          <p className="ai-help">Set by Pisces. Not editable while that risk exists.</p>
        ) : (
          <p className="ai-status" role="status">
            {saving ? "Saving…" : saved ? `Saved ${clock(saved)}.` : ""}
          </p>
        )}
        {canPropose ? (
          <Link className="ai-link" href="/ai-access/proposals">
            {pending === null ? "View proposals" : pending === 0 ? "The proposal queue is empty." : `Review ${pending} pending proposal${pending === 1 ? "" : "s"}.`}
          </Link>
        ) : null}
        {value.state === "immediate" ? <p className="ai-help">Immediate actions appear in the <Link href="/audit-log">Audit log</Link>.</p> : null}
        {failure ? (
          <div className="alert bad" role="alert">
            <strong>{failure}</strong>
          </div>
        ) : null}
      </div>
    </section>
  );
}

export function ContainerAiAccess({
  endpointId,
  endpointName,
  containerId,
  containerName,
}: {
  endpointId: string;
  endpointName: string;
  containerId: string;
  containerName: string;
}) {
  return (
    <AiAccessControl
      key={`${endpointId}/${containerId}`}
      endpointName={endpointName}
      path={`/api/ai-access/${endpointId}/${encodeURIComponent(containerId)}`}
      noun="container"
      targetName={containerName}
      copy={{
        locked: "Default. The agent sees one list row — name, state, image, ports. No logs, no details, no actions.",
        read: "The agent can read logs and non-secret details. Environment values, label values, mount paths, and the console stay hidden, and it cannot change anything.",
        immediate: "Start, stop or ordinary restart of this container can apply without approval only with an Immediate credential. Other changes still require approval.",
        forced: "This container has host access that the policy cannot override.",
      }}
    />
  );
}

export function StackAiAccess({
  endpointId,
  endpointName,
  project,
}: {
  endpointId: string;
  endpointName: string;
  project: string;
}) {
  return (
    <AiAccessControl
      key={`${endpointId}/${project}`}
      endpointName={endpointName}
      path={`/api/ai-access/stacks/${endpointId}/${encodeURIComponent(project)}`}
      noun="stack"
      targetName={project}
      copy={{
        locked: "Default. The agent cannot see or act on this stack. Each container keeps its own access policy.",
        read: "The agent can inspect the stack but cannot change it. Environment values, label values, mount sources, Compose secrets, and stack.env values stay hidden.",
        immediate: "Start, stop or ordinary restart of this stack can apply without approval only with an Immediate credential. Container actions still use each container policy. Updates, image pulls and deletion still require approval.",
        forced: "A service in this stack has host access that the policy cannot override.",
      }}
    />
  );
}

/** The list-row form of the policy: never asks the API for more detail. */
export function AiAccessBadge({ access }: { access?: AiAccessLabel | null }) {
  if (!access) return <span className="note">—</span>;
  if (access.forcedLocked) {
    return (
      <span className="badge muted" title={`Forced lock: ${access.reason}${access.mount ? ` (${access.mount})` : ""}`}>
        <i className="sq" />Locked · forced
      </span>
    );
  }
  const tone = tones[access.state];
  const label = labels[access.state];
  return (
    <span className={`badge ${tone}`}>
      <i className={`sq ${tone}`} />{label}
    </span>
  );
}
