"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError, api } from "../../../lib/api";
import { auditLabel } from "../../../lib/ai-access";
import type { AuditEvent, AuditPage } from "../../../lib/types";
import { Empty, ErrorState } from "../../../components/bits";
import { Pager } from "../../../components/gate";
import { PageFrame } from "../../../components/shell";

const TIME_RANGES = [
  { value: "1h", label: "Last hour" },
  { value: "24h", label: "Last 24 hours" },
  { value: "7d", label: "Last 7 days" },
  { value: "30d", label: "Last 30 days" },
  { value: "custom", label: "Custom range" },
] as const;

type TimeRange = (typeof TIME_RANGES)[number]["value"];

export default function AuditLogPage() {
  const refreshRef = useRef<() => void>(() => {});
  return (
    <PageFrame title="Audit Log" crumbs={[{ label: "Audit Log" }]} onRefresh={() => refreshRef.current()}>
      <AuditLogScreen refreshRef={refreshRef} />
    </PageFrame>
  );
}

function AuditLogScreen({ refreshRef }: { refreshRef: { current: () => void } }) {
  const [q, setQ] = useState("");
  const [appliedQ, setAppliedQ] = useState("");
  const [kind, setKind] = useState("all");
  const [range, setRange] = useState<TimeRange>("24h");
  const [action, setAction] = useState("");
  const [fromDate, setFromDate] = useState("");
  const [toDate, setToDate] = useState("");
  const [offset, setOffset] = useState(0);
  const [data, setData] = useState<AuditPage | null>(null);
  const [status, setStatus] = useState<"loading" | "ready" | "error">("loading");
  const [code, setCode] = useState("");
  const [message, setMessage] = useState("");
  const [attempts, setAttempts] = useState(0);
  const [at, setAt] = useState<Date | undefined>();
  const requestRef = useRef(0);

  useEffect(() => {
    const timer = setTimeout(() => {
      setAppliedQ(q);
      setOffset(0);
    }, 200);
    return () => clearTimeout(timer);
  }, [q]);

  const load = useCallback(async (retry: boolean) => {
    const request = ++requestRef.current;
    if (retry) setAttempts((count) => count + 1);
    setStatus("loading");
    const params = new URLSearchParams();
    if (appliedQ) params.set("q", appliedQ);
    if (kind !== "all") params.set("kind", kind);
    if (action) params.set("action", action);
    const bounds = timeBounds(range, fromDate, toDate);
    if (bounds.from != null) params.set("from", String(bounds.from));
    if (bounds.to != null) params.set("to", String(bounds.to));
    params.set("limit", "50");
    if (offset) params.set("cursor", String(offset));
    try {
      const body = await api<AuditPage>(`/api/audit-log?${params.toString()}`);
      if (request !== requestRef.current) return;
      setData(body);
      setStatus("ready");
    } catch (err) {
      if (request !== requestRef.current) return;
      setCode(err instanceof ApiError ? err.code : "daemon_unreachable");
      setMessage("The audit log could not be loaded. Existing audit data was not modified.");
      setAt(new Date());
      setStatus("error");
    }
  }, [action, appliedQ, fromDate, kind, offset, range, toDate]);

  useEffect(() => {
    setAttempts(0);
    void load(false);
  }, [load]);

  useEffect(() => {
    refreshRef.current = () => void load(false);
  }, [load, refreshRef]);

  function changeRange(value: TimeRange) {
    setRange(value);
    if (value === "custom") {
      const today = inputDate(new Date());
      setFromDate((current) => current || today);
      setToDate((current) => current || today);
    }
    setOffset(0);
  }

  function clearFilters() {
    setQ("");
    setAppliedQ("");
    setKind("all");
    setRange("24h");
    setAction("");
    setFromDate("");
    setToDate("");
    setOffset(0);
  }

  const activeFilters = Number(Boolean(appliedQ)) + Number(kind !== "all") + Number(range !== "24h") + Number(Boolean(action));
  const rows = data?.items ?? [];
  const actions = data?.actions ?? (action ? [action] : []);
  const forbidden = status === "error" && code === "forbidden";

  return (
    <section className="widget" aria-label="Audit events">
      <div className="widget-head audit-filters">
        <input
          className="field search"
          type="search"
          placeholder="actor, action, or target"
          aria-label="Search actor, action, or target"
          value={q}
          onChange={(event) => setQ(event.target.value)}
        />
        <select className="select kind" aria-label="Actor kind" value={kind} onChange={(event) => { setKind(event.target.value); setOffset(0); }}>
          <option value="all">All actors</option>
          <option value="human">Human</option>
          <option value="ai">AI</option>
        </select>
        <select className="select time" aria-label="Time range" value={range} onChange={(event) => changeRange(event.target.value as TimeRange)}>
          {TIME_RANGES.map((item) => <option key={item.value} value={item.value}>{item.label}</option>)}
        </select>
        {range === "custom" ? (
          <>
            <label className="sr-only" htmlFor="audit-from">From</label>
            <input id="audit-from" className="field date" type="date" value={fromDate} onChange={(event) => { setFromDate(event.target.value); setOffset(0); }} />
            <label className="sr-only" htmlFor="audit-to">To</label>
            <input id="audit-to" className="field date" type="date" value={toDate} onChange={(event) => { setToDate(event.target.value); setOffset(0); }} />
          </>
        ) : null}
        <select className="select action" aria-label="Action" value={action} onChange={(event) => { setAction(event.target.value); setOffset(0); }}>
          <option value="">All actions</option>
          {actions.map((item) => <option key={item} value={item}>{item}</option>)}
        </select>
        <div className="grow" />
        <span className="active-filter">{activeFilters === 0 ? "No filters active" : `${activeFilters} ${activeFilters === 1 ? "filter" : "filters"} active`}</span>
        {activeFilters > 0 ? <button className="btn" type="button" onClick={clearFilters}>Clear filters</button> : null}
      </div>

      {status === "loading" ? <AuditLoading /> : null}
      {forbidden ? (
        <div className="state" role="alert">
          <h2>You do not have permission to view the audit log.</h2>
          <p>Ask an administrator for audit read access. Filters and event data stay hidden until permission is granted.</p>
        </div>
      ) : null}
      {status === "error" && !forbidden ? (
        <ErrorState
          title="The Pisces API did not answer within 10 seconds. Nothing on this page was changed."
          message={message || "The audit log could not be loaded. Existing audit data was not modified."}
          attempts={attempts}
          at={at}
          onRetry={() => void load(true)}
        />
      ) : null}
      {status === "ready" && rows.length === 0 ? (
        data?.unfilteredTotal === 0 && activeFilters === 0 ? (
          <Empty title="No audit events yet." body="Human and AI actions will appear here after the first recorded change. The log is read-only." />
        ) : (
          <Empty
            title="No audit events match these filters."
            body="The current actor kind, time range, action, or search text is hiding every event."
            action={activeFilters > 0 ? { label: "Clear filters", onClick: clearFilters } : undefined}
          />
        )
      ) : null}
      {status === "ready" && rows.length > 0 && data ? (
        <div className="table-wrap audit-table-wrap">
          <table>
            <thead>
              <tr>
                <th>Time</th>
                <th>Actor</th>
                <th>Kind</th>
                <th>Action</th>
                <th>Endpoint</th>
                <th>Target</th>
                <th>Outcome</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((item) => <AuditRow key={item.id} item={item} />)}
            </tbody>
          </table>
          <Pager
            total={data.total}
            offset={offset}
            noun="audit events"
            nextCursor={data.nextCursor}
            onPrev={() => setOffset(Math.max(0, offset - 50))}
            onNext={() => data.nextCursor && setOffset(Number(data.nextCursor))}
          />
        </div>
      ) : null}
    </section>
  );
}

function AuditLoading() {
  return (
    <div>
      <div className="skel" />
      <div className="skel" />
      <div className="skel" />
      <div className="skel" />
      <p className="note audit-loading" role="status">Loading audit events</p>
    </div>
  );
}

function AuditRow({ item }: { item: AuditEvent }) {
  const human = item.actorKind === "human";
  const tone = item.outcome === "unknown" || item.executionMode === "proposal" ? "warn" : item.outcome === "success" ? "ok" : "bad";
  const target = item.targetType ? `${item.targetType} ${item.target}` : item.target;
  return (
    <tr>
      <td className="mono audit-time">{exactTime(item.timestamp)}</td>
      <td className="truncate audit-actor" title={item.actor}>{item.actor}</td>
      <td>
        <span className={`badge ${human ? "human" : "ai"}`}>
          <i className={`sq ${human ? "human" : "ai"}`} aria-hidden="true" />
          {human ? "Human" : "AI"}
        </span>
      </td>
      <td className="mono" title={item.action}>{item.action}</td>
      <td className="mono truncate" title={item.endpointId}>{item.endpointId ?? "—"}</td>
      <td className="mono truncate audit-target" title={target}>{target}</td>
      <td>
        <span className={`badge ${tone}`}>
          <i className={`sq ${tone}`} aria-hidden="true" />
          {auditLabel(item)}
        </span>
      </td>
    </tr>
  );
}

function exactTime(unix: number): string {
  return new Date(unix * 1000).toLocaleString([], {
    year: "numeric",
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hourCycle: "h23",
  });
}

function inputDate(date: Date): string {
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

function timeBounds(range: TimeRange, fromDate: string, toDate: string): { from?: number; to?: number } {
  const now = Math.floor(Date.now() / 1000);
  if (range === "1h") return { from: now - 3600 };
  if (range === "24h") return { from: now - 86400 };
  if (range === "7d") return { from: now - 7 * 86400 };
  if (range === "30d") return { from: now - 30 * 86400 };
  const bounds: { from?: number; to?: number } = {};
  if (fromDate) {
    const from = new Date(`${fromDate}T00:00:00`);
    if (!Number.isNaN(from.getTime())) bounds.from = Math.floor(from.getTime() / 1000);
  }
  if (toDate) {
    const to = new Date(`${toDate}T00:00:00`);
    if (!Number.isNaN(to.getTime())) bounds.to = Math.floor(to.getTime() / 1000) + 86399;
  }
  return bounds;
}
