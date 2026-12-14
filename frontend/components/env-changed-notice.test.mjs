import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import ts from "typescript";

const frontendRoot = fileURLToPath(new URL("../", import.meta.url));
const tempDir = mkdtempSync(join(frontendRoot, ".env-notice-test-"));
let EnvChangedNotice;
try {
  const source = readFileSync(join(frontendRoot, "components", "env-changed-notice.tsx"), "utf8");
  const compiled = ts.transpileModule(source, {
    compilerOptions: {
      jsx: ts.JsxEmit.ReactJSX,
      module: ts.ModuleKind.ES2022,
      target: ts.ScriptTarget.ES2022,
    },
  }).outputText;
  const modulePath = join(tempDir, "env-changed-notice.mjs");
  writeFileSync(modulePath, compiled);
  ({ EnvChangedNotice } = await import(pathToFileURL(modulePath).href));
} finally {
  rmSync(tempDir, { recursive: true, force: true });
}

function render(keys) {
  return renderToStaticMarkup(createElement(EnvChangedNotice, { keys }));
}

function chipCount(html) {
  return (html.match(/<li><code>/g) ?? []).length;
}

test("empty state uses simple copy without a key list or value note", () => {
  const html = render([]);
  assert.match(html, /class="help"/);
  assert.ok(html.includes("No environment keys changed."));
  assert.doesNotMatch(html, /env-key-list/);
  assert.doesNotMatch(html, /Values stay hidden/);
});

test("one key uses singular copy and renders one static chip", () => {
  const html = render(["MixedCase_KEY"]);
  assert.ok(html.includes("Environment key changed (1)"));
  assert.ok(html.includes("Values stay hidden."));
  assert.equal(chipCount(html), 1);
  assert.ok(html.includes("<code>MixedCase_KEY</code>"));
  assert.doesNotMatch(html, /<button|<input|title=/);
});

test("many keys use plural copy and render every key", () => {
  const keys = ["DATABASE_URL", "LIBRA_AUTH_TOKEN", "REDIS_URL"];
  const html = render(keys);
  assert.ok(html.includes("Environment keys changed (3)"));
  assert.equal(chipCount(html), keys.length);
  for (const key of keys) assert.ok(html.includes(`<code>${key}</code>`));
  assert.doesNotMatch(html, /\+\d+ more/);
});

test("a long key renders in full and chip styles wrap instead of truncating", () => {
  const longKey = `LIBRA_${"VERY_LONG_ENVIRONMENT_KEY_SEGMENT_".repeat(4)}NAME`;
  const html = render([longKey]);
  assert.ok(html.includes(`<code>${longKey}</code>`));

  const css = readFileSync(join(frontendRoot, "app", "globals.css"), "utf8");
  const block = /\.env-key-list code\s*\{(?<rules>[^}]*)\}/.exec(css)?.groups?.rules ?? "";
  assert.match(block, /max-width:\s*100%/);
  assert.match(block, /overflow-wrap:\s*anywhere/);
  assert.doesNotMatch(block, /text-overflow|white-space:\s*nowrap/);
});

test("update dialog scrolls the diff and key list without forcing short lists taller", () => {
  const page = readFileSync(join(frontendRoot, "app", "(console)", "e", "[id]", "stacks", "[project]", "page.tsx"), "utf8");
  const dialogTag = page.split("\n").find((line) => line.includes('<Dialog title="Are you sure?"')) ?? "";
  assert.ok(dialogTag.includes('className="stack-update-dialog"'));
  assert.match(page, /<div className="stack-update-preview">/);
  assert.ok(page.indexOf("<StackUpdatePreview") < page.indexOf('className="dialog-actions stack-update-actions"'));

  const css = readFileSync(join(frontendRoot, "app", "globals.css"), "utf8");
  const dialog = /\.dialog\.stack-update-dialog\s*\{(?<rules>[^}]*)\}/.exec(css)?.groups?.rules ?? "";
  assert.match(dialog, /max-height:/);
  assert.match(dialog, /display:\s*flex/);
  assert.match(dialog, /overflow:\s*hidden/);

  const preview = /\.stack-update-preview\s*\{(?<rules>[^}]*)\}/.exec(css)?.groups?.rules ?? "";
  assert.match(preview, /flex:\s*0 1 auto/);
  assert.match(preview, /min-height:\s*0/);
  assert.match(preview, /overflow-y:\s*auto/);

  const diff = /^\.diff\s*\{(?<rules>[^}]*)\}/m.exec(css)?.groups?.rules ?? "";
  assert.match(diff, /overflow:\s*auto/);

  const keys = /\.stack-update-preview \.env-key-list\s*\{(?<rules>[^}]*)\}/.exec(css)?.groups?.rules ?? "";
  assert.match(keys, /max-height:\s*180px/);
  assert.match(keys, /overflow-y:\s*auto/);
  assert.doesNotMatch(keys, /(^|[;\s])height:/);
});
