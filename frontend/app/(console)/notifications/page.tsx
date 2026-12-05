"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import Link from "next/link";
import { ApiError, api } from "../../../lib/api";
import { exactTime, relativeTime, retentionLabel } from "../../../lib/notifications";
import type { AppNotification, NotificationPage } from "../../../lib/types";
import { Empty, ErrorState } from "../../../components/bits";
import { PageFrame } from "../../../components/shell";

export default function NotificationsPage() {
  const [q, setQ] = useState("");
  const [appliedQ, setAppliedQ] = useState("");
  const [severity, setSeverity] = useState("all");
  const [kind, setKind] = useState("all");
  const [offset, setOffset] = useState(0);
  const [data, setData] = useState<NotificationPage | null>(null);
  const [status, setStatus] = useState<"loading" | "ready" | "error">("loading");
  const [code, setCode] = useState("");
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
    if (severity !== "all") params.set("severity", severity);
    if (kind !== "all") params.set("type", kind);
    params.set("limit", "50");
    if (offset) params.set("cursor", String(offset));
    try {
      const body = await api<NotificationPage>(`/api/notifications?${params.toString()}`);
      if (request !== requestRef.current) return;
      setData(body);
      setStatus("ready");
    } catch (err) {
      if (request !== requestRef.current) return;
      if (err instanceof ApiError && err.code === "cancelled") return;
      setCode(err instanceof ApiError ? err.code : "daemon_unreachable");
      setAt(new Date());
      setStatus("error");
    }
  }, [appliedQ, kind, offset, severity]);

  useEffect(() => {
    setAttempts(0);
    void load(false);
  }, [load]);

  function clearFilters() {
    setQ("");
    setAppliedQ("");
    setSeverity("all");
    setKind("all");
    setOffset(0);
  }

  const rows = data?.items ?? [];
  const activeFilters = Number(Boolean(appliedQ)) + Number(severity !== "all") + Number(kind !== "all");
  const forbidden = status === "error" && code === "forbidden";
  const filteredEmpty = status === "ready" && rows.length === 0 && (activeFilters > 0 || data?.unfilteredTotal !== 0);

  return (
    <PageFrame title="Notifications" count={data?.unfilteredTotal} crumbs={[{ label: "Notifications" }]} onRefresh={() => void load(false)}>
      {status === "ready" && data ? (
        <div className="summary" aria-label="Notification summary">
          <span className="seg bad"><i className="sq bad" /> {plural(data.summary.failures, "failure")}</span>
          <span className="seg warn"><i className="sq warn" /> {plural(data.summary.warnings, "warning")}</span>
          <span className="seg"><i className="sq ok" /> {plural(data.summary.actionResults, "action result")}</span>
        </div>
      ) : null}

      <section className="widget" aria-label="Notification history">
        <div className="widget-head notification-filters">
          <div className="widget-title">History</div>
          <input
            className="field search"
            type="search"
            placeholder="Search notifications..."
            aria-label="Search notifications"
            value={q}
            onChange={(event) => setQ(event.target.value)}
          />
          <div className="grow" />
          <select className="select severity" aria-label="Filter by severity" value={severity} onChange={(event) => { setSeverity(event.target.value); setOffset(0); }}>
            <option value="all">All severities</option>
            <option value="success">Success</option>
            <option value="info">Info</option>
            <option value="warning">Warning</option>
            <option value="error">Error</option>
          </select>
          <select className="select type" aria-label="Filter by type" value={kind} onChange={(event) => { setKind(event.target.value); setOffset(0); }}>
            <option value="all">All types</option>
            <option value="action_result">Action results</option>
            <option value="docker_state">Docker state</option>
          </select>
        </div>

        {status === "loading" ? <NotificationsLoading /> : null}
        {forbidden ? (
          <div className="state" role="alert">
            <h2>You cannot view notifications.</h2>
            <p>This account does not have permission to read the notification history. Sign in with an operator account or ask the administrator to review access.</p>
          </div>
        ) : null}
        {status === "error" && !forbidden ? (
          <ErrorState
            title="Notifications could not load."
            message="The API did not answer within 10 seconds. No notification was changed."
            attempts={attempts}
            at={at}
            onRetry={() => void load(true)}
          />
        ) : null}
        {status === "ready" && rows.length === 0 && !filteredEmpty ? (
          <Empty title="No notifications yet." body="Action results and Docker state changes will appear here for 30 days." />
        ) : null}
        {status === "ready" && rows.length === 0 && filteredEmpty ? (
          <Empty
            title={appliedQ ? `No notifications match “${appliedQ}”.` : "No notifications match these filters."}
            body="The current search or filters are hiding every notification from the last 30 days."
            action={{ label: "Clear filters", onClick: clearFilters }}
          />
        ) : null}
        {status === "ready" && rows.length > 0 && data ? (
          <div className="table-wrap notification-table-wrap">
            <table>
              <thead>
                <tr>
                  <th>State</th>
                  <th>Notice</th>
                  <th>Environment</th>
                  <th>Happened</th>
                  <th>Retention</th>
                  <th>Open</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((item) => <NotificationRow key={item.id} item={item} />)}
              </tbody>
            </table>
            <NotificationPager
              total={data.total}
              offset={offset}
              nextCursor={data.nextCursor}
              onPrev={() => setOffset(Math.max(0, offset - 50))}
              onNext={() => data.nextCursor && setOffset(Number(data.nextCursor))}
            />
          </div>
        ) : null}
      </section>
    </PageFrame>
  );
}

function NotificationsLoading() {
  return (
    <div>
      <div className="skel" />
      <div className="skel" />
      <div className="skel" />
      <div className="skel" />
      <p className="note notification-loading" role="status">Loading notifications</p>
    </div>
  );
}

function NotificationRow({ item }: { item: AppNotification }) {
  const tone = item.severity === "success" ? "ok" : item.severity === "warning" ? "warn" : item.severity === "error" ? "bad" : "info";
  const retention = retentionLabel(item.expiresAt);
  return (
    <tr>
      <td className="cell-status"><span className={`badge ${tone}`}><i className={`sq ${tone}`} aria-hidden="true" />{item.severity}</span></td>
      <td className="cell-name notice-cell">
        <div className="notice-main">
          <span className="notice-title">
            {item.title}
            {item.occurrenceCount > 1 ? <span className="notice-count"> ×{item.occurrenceCount}</span> : null}
          </span>
          <span className="notice-body"><NotificationBody item={item} /></span>
        </div>
      </td>
      <td className="cell-meta notice-endpoint" title={item.endpointName}>{item.endpointName || "Pisces"}</td>
      <td className="cell-meta notice-time">
        <span>{relativeTime(item.lastOccurredAt)}</span>
        <span className="exact">{exactTime(item.lastOccurredAt)}</span>
      </td>
      <td className="cell-meta notice-retention">
        <span className={retention.warning ? "retention-warning" : undefined}>{retention.text}</span>
      </td>
      <td className="cell-action"><Link className="btn tiny" href={item.href || "/notifications"}>Open</Link></td>
    </tr>
  );
}

function NotificationBody({ item }: { item: AppNotification }) {
  if (item.resourceName && item.body.startsWith(item.resourceName)) {
    return (
      <>
        <span className="u-mono">{item.resourceName}</span>
        {item.body.slice(item.resourceName.length)}
      </>
    );
  }
  return item.body;
}

function NotificationPager({
  total,
  offset,
  nextCursor,
  onPrev,
  onNext,
}: {
  total: number;
  offset: number;
  nextCursor?: string | null;
  onPrev: () => void;
  onNext: () => void;
}) {
  const start = total === 0 ? 0 : offset + 1;
  const end = Math.min(offset + 50, total);
  const page = Math.floor(offset / 50) + 1;
  const pages = Math.max(1, Math.ceil(total / 50));
  return (
    <p className="pager notification-pager">
      <span>Showing {start}–{end} of {total.toLocaleString()} notices · newest first · page {page} of {pages}</span>
      {total > 50 ? (
        <span className="pager-buttons">
          <button className="btn tiny" type="button" disabled={offset === 0} onClick={onPrev}>Previous</button>
          <button className="btn tiny" type="button" disabled={!nextCursor} onClick={onNext}>Next</button>
        </span>
      ) : null}
    </p>
  );
}

function plural(count: number, noun: string): string {
  return `${count} ${noun}${count === 1 ? "" : "s"}`;
}
