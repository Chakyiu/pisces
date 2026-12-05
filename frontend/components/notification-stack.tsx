"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import { useRouter } from "next/navigation";
import { MUTATION_EVENT, api } from "../lib/api";
import { openLabel, relativeTime } from "../lib/notifications";
import type { AppNotification, NoticeClearReason } from "../lib/types";
import { Icon } from "./bits";

export function NotificationStack() {
  const router = useRouter();
  const [items, setItems] = useState<AppNotification[]>([]);
  const [paused, setPaused] = useState(false);

  const clearNotice = useCallback((id: string, reason: NoticeClearReason) => {
    setItems((current) => current.filter((item) => item.id !== id));
    void api(`/api/notifications/${encodeURIComponent(id)}/clear`, {
      method: "POST",
      body: { reason },
    }).catch(() => undefined);
  }, []);

  useEffect(() => {
    let cancelled = false;
    let firstLoad = true;
    async function load() {
      try {
        const body = await api<{ items: AppNotification[] }>("/api/notifications/active");
        if (cancelled) return;
        let next = body.items;
        if (firstLoad) {
          firstLoad = false;
          const stale = next.filter((item) => autoExpires(item) && Date.now() - item.lastOccurredAt * 1000 >= 5000);
          if (stale.length) {
            const staleIds = new Set(stale.map((item) => item.id));
            next = next.filter((item) => !staleIds.has(item.id));
            for (const item of stale) {
              void api(`/api/notifications/${encodeURIComponent(item.id)}/clear`, {
                method: "POST",
                body: { reason: "expired" },
              }).catch(() => undefined);
            }
          }
        }
        setItems(next);
      } catch {
        // The shell already reports API loss; a card poll must not replace the page.
      }
    }
    void load();
    const timer = setInterval(() => void load(), 4000);
    window.addEventListener(MUTATION_EVENT, load);
    return () => {
      cancelled = true;
      clearInterval(timer);
      window.removeEventListener(MUTATION_EVENT, load);
    };
  }, []);

  function openNotice(item: AppNotification) {
    clearNotice(item.id, "opened");
    router.push(item.href || "/notifications");
  }

  const visible = items.slice(0, 3);
  const extra = items.length - visible.length;
  const polite = items.find((item) => item.severity !== "error");
  if (items.length === 0) return null;

  return (
    <div
      className="notification-stack"
      role="region"
      aria-label="Notifications"
      onMouseEnter={() => setPaused(true)}
      onMouseLeave={() => setPaused(false)}
      onFocus={() => setPaused(true)}
      onBlur={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setPaused(false);
      }}
    >
      <div className="sr-only" aria-live="polite">{polite ? `${polite.title}. ${polite.body}` : null}</div>
      {visible.map((item) => (
        <NoticeCard key={`${item.id}:${item.lastOccurredAt}`} item={item} paused={paused} onClear={clearNotice} onOpen={() => openNotice(item)} />
      ))}
      {extra > 0 ? (
        <button className="more-notices" type="button" onClick={() => router.push("/notifications")}>
          <span>+{extra} more in Notifications</span>
          <Icon name="chevron" />
        </button>
      ) : null}
    </div>
  );
}

function NoticeCard({
  item,
  paused,
  onClear,
  onOpen,
}: {
  item: AppNotification;
  paused: boolean;
  onClear: (id: string, reason: NoticeClearReason) => void;
  onOpen: () => void;
}) {
  const automatic = autoExpires(item);
  const remaining = useRef(5000);
  const started = useRef<number | null>(null);

  useEffect(() => {
    remaining.current = Math.max(0, 5000 - (Date.now() - item.lastOccurredAt * 1000));
  }, [item.lastOccurredAt]);

  useEffect(() => {
    if (!automatic || paused) return;
    started.current = Date.now();
    const timer = setTimeout(() => onClear(item.id, "expired"), remaining.current);
    return () => {
      clearTimeout(timer);
      if (started.current != null) {
        remaining.current = Math.max(0, remaining.current - (Date.now() - started.current));
        started.current = null;
      }
    };
  }, [automatic, item.id, onClear, paused]);

  const tone = item.severity === "success" ? "ok" : item.severity === "warning" ? "warn" : item.severity === "error" ? "bad" : "info";
  return (
    <article
      className="notice-card"
      data-tone={tone}
      role={item.severity === "error" ? "alert" : undefined}
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.preventDefault();
          onClear(item.id, "manual");
        }
      }}
    >
      <div className="notice-card-header">
        <span className={`badge ${tone}`}><i className={`sq ${tone}`} aria-hidden="true" />{item.severity}</span>
        <span className="notice-card-title" title={item.title}>{item.title}</span>
      </div>
      <button
        className="icon-btn notice-close"
        type="button"
        aria-label={`Dismiss ${item.title}`}
        onClick={() => onClear(item.id, "manual")}
      >
        <Icon name="clear" />
      </button>
      <div className="notice-card-body"><NoticeBody item={item} /></div>
      <div className="notice-card-footer">
        <span className="notice-time">{relativeTime(item.lastOccurredAt)}</span>
        <button className="notice-action" type="button" onClick={onOpen}>{openLabel(item.resourceType)}</button>
      </div>
    </article>
  );
}

function autoExpires(item: AppNotification): boolean {
  return item.severity === "success" || item.severity === "info" || (item.severity === "warning" && item.type === "action_result");
}

function NoticeBody({ item }: { item: AppNotification }) {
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
