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
