// `node --test lib/files.test.mjs` from frontend/.
import assert from "node:assert/strict";
import test from "node:test";
import { fileSize, joinPath, modifiedLabel, parentPath, sortFileEntries } from "./files.ts";

test("sortFileEntries puts folders first and orders names case-insensitively", () => {
  const entries = [
    { name: "zeta.txt", kind: "file", permissions: "-rw-r--r--", sizeBytes: 1, modifiedAt: 1 },
    { name: "beta", kind: "folder", permissions: "drwxr-xr-x", sizeBytes: null, modifiedAt: 1 },
    { name: "Alpha.txt", kind: "file", permissions: "-rw-r--r--", sizeBytes: 1, modifiedAt: 1 },
    { name: "alpha", kind: "folder", permissions: "drwxr-xr-x", sizeBytes: null, modifiedAt: 1 },
  ];
  assert.deepEqual(sortFileEntries(entries).map((entry) => entry.name), ["alpha", "beta", "Alpha.txt", "zeta.txt"]);
});

test("path helpers join and ascend POSIX paths", () => {
  assert.equal(joinPath("/", "etc"), "/etc");
  assert.equal(joinPath("/var/log", "nginx"), "/var/log/nginx");
  assert.equal(parentPath("/"), null);
  assert.equal(parentPath("/etc"), "/");
  assert.equal(parentPath("/var/log/nginx"), "/var/log");
});

test("fileSize keeps folder placeholders and reuses compact byte units", () => {
  assert.equal(fileSize(null), "--");
  assert.equal(fileSize(512), "1 KB");
  assert.equal(fileSize(2048), "2 KB");
  assert.equal(fileSize(3 * 1024 * 1024), "3.0 MB");
});

test("modifiedLabel uses relative recent times and dates for older files", () => {
  const now = Date.UTC(2026, 5, 10, 12, 0, 0);
  assert.equal(modifiedLabel((now - 5 * 60_000) / 1000, now), "5m ago");
  assert.equal(modifiedLabel((now - 3 * 3600_000) / 1000, now), "3h ago");
  assert.equal(modifiedLabel((now - 4 * 24 * 3600_000) / 1000, now), "4d ago");
  assert.equal(modifiedLabel(new Date(2026, 0, 2, 12).getTime() / 1000, now), "Jan 2");
  assert.equal(modifiedLabel(new Date(2025, 11, 2, 12).getTime() / 1000, now), "Dec 2, 2025");
});
