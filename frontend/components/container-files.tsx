"use client";

import { useEffect, useState } from "react";
import type { KeyboardEvent } from "react";
import { ApiError, api } from "../lib/api";
import { fileSize, joinPath, modifiedLabel, parentPath, sortFileEntries } from "../lib/files";
import type { ContainerFileEntry, ContainerFileList } from "../lib/types";
import { Icon } from "./bits";

export function ContainerFiles({
  endpointId,
  containerId,
  containerName,
  reload,
}: {
  endpointId: string;
  containerId: string;
  containerName: string;
  reload: number;
}) {
  const [path, setPath] = useState("/");
  const [entries, setEntries] = useState<ContainerFileEntry[]>([]);
  const [status, setStatus] = useState<"loading" | "ready" | "error">("loading");
  const [message, setMessage] = useState("");
  const [tick, setTick] = useState(0);
  const [retryCount, setRetryCount] = useState(0);
  const [lastAttemptAt, setLastAttemptAt] = useState<Date | null>(null);
  const [searchText, setSearchText] = useState("");
  const [query, setQuery] = useState("");

  useEffect(() => {
    const timer = setTimeout(() => setQuery(searchText.toLowerCase()), 250);
    return () => clearTimeout(timer);
  }, [searchText]);

  useEffect(() => {
    let cancelled = false;
    const ctrl = new AbortController();
    setStatus("loading");
    api<ContainerFileList>(
      `/api/endpoints/${endpointId}/containers/${encodeURIComponent(containerId)}/files?path=${encodeURIComponent(path)}`,
      { signal: ctrl.signal },
    )
      .then((body) => {
        if (cancelled) return;
        setEntries(body.entries);
        setMessage("");
        setStatus("ready");
      })
      .catch((err: unknown) => {
        if (cancelled || (err instanceof ApiError && err.code === "cancelled")) return;
        if (err instanceof ApiError && err.code === "forbidden" && err.message.startsWith("Permission denied for ")) {
          setMessage(`The engine returned permission denied for ${path}. Check the container user's read permission, then try again.`);
        } else {
          setMessage(err instanceof ApiError ? err.message : "The engine did not answer.");
        }
        setLastAttemptAt(new Date());
        setStatus("error");
      });
    return () => {
      cancelled = true;
      ctrl.abort();
    };
  }, [endpointId, containerId, path, reload, tick]);

  function refresh() {
    if (status !== "loading") setTick((value) => value + 1);
  }

  function retry() {
    setRetryCount((value) => value + 1);
    setTick((value) => value + 1);
  }

  function openPath(next: string) {
    if (next === path) return;
    setRetryCount(0);
    setEntries([]);
    setPath(next);
  }

  function openOnEnter(event: KeyboardEvent<HTMLButtonElement>, next: string) {
    if (event.key !== "Enter") return;
    event.preventDefault();
    event.stopPropagation();
    openPath(next);
  }

  const shown = sortFileEntries(entries).filter((entry) => !query || entry.name.toLowerCase().includes(query));
  const parent = parentPath(path);
  const loading = status === "loading";

  function nameContent(kind: "folder" | "file" | "up", label: string) {
    return (
      <>
        <span className={`files-kind-icon ${kind}`}><Icon name={kind === "up" ? "up" : kind} /></span>
        <span className="files-name-text">{label}</span>
      </>
    );
  }

  function parentRow() {
    if (!parent) return null;
    return (
      <tr className="files-row files-openable" onClick={() => openPath(parent)}>
        <td className="files-name-cell" title="Parent folder">
          <button
            className="files-name-button"
            type="button"
            onClick={(event) => {
              event.stopPropagation();
              openPath(parent);
            }}
            onKeyDown={(event) => openOnEnter(event, parent)}
          >
            {nameContent("up", "..")}
          </button>
        </td>
        <td className="files-num" />
        <td className="files-num" />
        <td className="files-num" />
        <td className="files-num" />
      </tr>
    );
  }

  return (
    <section className="widget files-widget">
      <div className="widget-head files-head">
        <div className="widget-title files-title">
          <span className="files-icon-tile"><Icon name="folder" /></span>
          <span className="files-heading">Files</span>
          <span className="mono files-path" title={`${containerName} · ${path}`}>{containerName} · {path}</span>
        </div>
        <div className="grow" />
        <label className="files-search">
          <Icon name="search" />
          <input
            className="field"
            type="search"
            aria-label="Search this folder"
            placeholder="Search this folder"
            value={searchText}
            disabled={loading}
            onChange={(event) => setSearchText(event.target.value)}
          />
        </label>
        <button
          className={loading ? "icon-btn files-refresh is-refreshing" : "icon-btn files-refresh"}
          type="button"
          aria-label="Refresh files"
          title="Refresh files"
          disabled={loading}
          onClick={refresh}
        >
          <Icon name="refresh" />
        </button>
      </div>

      {status === "error" ? (
        <div className="files-state files-error-state" role="alert">
          <span className="files-state-icon bad"><Icon name="warning" /></span>
          <h2>Files couldn’t be loaded</h2>
          <p>{message}</p>
          <button className="btn" type="button" onClick={retry}>Retry</button>
          {retryCount > 0 && lastAttemptAt ? (
            <p className="files-attempt">
              Last attempted: {lastAttemptAt.toLocaleTimeString([], { hour12: false })} · {retryCount} {retryCount === 1 ? "retry" : "retries"}
            </p>
          ) : null}
        </div>
      ) : (
        <>
          <div className="table-wrap files-table-wrap">
            <table className="files-table">
              <colgroup>
                <col />
                <col className="files-col-type" />
                <col className="files-col-perms" />
                <col className="files-col-size" />
                <col className="files-col-modified" />
              </colgroup>
              <thead>
                <tr>
                  <th className="files-name-head" aria-sort="ascending">Name ▲</th>
                  <th className="files-num">Type</th>
                  <th className="files-num">Perms</th>
                  <th className="files-num">Size</th>
                  <th className="files-num">Modified</th>
                </tr>
              </thead>
              <tbody>
                {loading ? (
                  Array.from({ length: 10 }, (_, index) => (
                    <tr className="files-row files-skeleton-row" aria-hidden="true" key={index}>
                      <td className="files-name-cell"><span className="files-skel wide" /></td>
                      <td className="files-num"><span className="files-skel tiny" /></td>
                      <td className="files-num"><span className="files-skel small" /></td>
                      <td className="files-num"><span className="files-skel small" /></td>
                      <td className="files-num"><span className="files-skel small" /></td>
                    </tr>
                  ))
                ) : (
                  <>
                    {parentRow()}
                    {shown.map((entry) => {
                      const folder = entry.kind === "folder";
                      return (
                        <tr
                          className={folder ? "files-row files-openable" : "files-row"}
                          key={entry.name}
                          onClick={folder ? () => openPath(joinPath(path, entry.name)) : undefined}
                        >
                          <td className="files-name-cell" title={entry.name}>
                            {folder ? (
                              <button
                                className="files-name-button"
                                type="button"
                                onClick={(event) => {
                                  event.stopPropagation();
                                  openPath(joinPath(path, entry.name));
                                }}
                                onKeyDown={(event) => openOnEnter(event, joinPath(path, entry.name))}
                              >
                                {nameContent(entry.kind, entry.name)}
                              </button>
                            ) : (
                              <span className="files-file-name">{nameContent(entry.kind, entry.name)}</span>
                            )}
                          </td>
                          <td className="files-num files-type">{folder ? "Folder" : "File"}</td>
                          <td className="files-num mono">{entry.permissions}</td>
                          <td className="files-num">{fileSize(entry.sizeBytes)}</td>
                          <td className="files-num">{modifiedLabel(entry.modifiedAt)}</td>
                        </tr>
                      );
                    })}
                  </>
                )}
              </tbody>
            </table>
          </div>
          {loading ? <p className="sr-only" role="status">Loading files</p> : null}
          {status === "ready" && shown.length === 0 ? (
            <div className="files-state">
              <span className="files-state-icon"><Icon name="folder" /></span>
              {query ? (
                <>
                  <h2>No files match “{searchText}” in this folder.</h2>
                  <p>Search only looks at names in {path}; it is not recursive.</p>
                </>
              ) : (
                <>
                  <h2>This folder is empty</h2>
                  <p>
                    There are no files or folders in {path}. {parent ? "Use the parent row to go up, or refresh if something changed outside Pisces." : "Refresh if something changed outside Pisces."}
                  </p>
                </>
              )}
              <button className="btn" type="button" onClick={refresh}>Refresh</button>
            </div>
          ) : null}
        </>
      )}
    </section>
  );
}
