// `node --test lib/compose-highlight.test.mjs` from frontend/.
import assert from "node:assert/strict";
import test from "node:test";
import { commentStart, highlightCompose, highlightYamlLine, missingRequiredEnvVars } from "./compose-highlight.ts";

function types(line) {
  return highlightYamlLine(line).map((token) => [token.type, token.text]);
}

test("keys are colored, the colon and value stay plain", () => {
  assert.deepEqual(types("  image: nginx"), [
    ["plain", "  "],
    ["key", "image"],
    ["plain", ": nginx"],
  ]);
});

test("keys with dashes are one key token", () => {
  const tokens = types("libra-redis:");
  assert.deepEqual(tokens[0], ["key", "libra-redis"]);
});

test("quoted strings in values are colored", () => {
  assert.deepEqual(types("- '60'"), [
    ["plain", "- "],
    ["string", "'60'"],
  ]);
});

test("port mappings are not numbers", () => {
  assert.deepEqual(types("- 13000:3000"), [
    ["plain", "- 13000:3000"],
  ]);
});

test("bare numbers are colored", () => {
  assert.deepEqual(types("  PORT: 3000"), [
    ["plain", "  "],
    ["key", "PORT"],
    ["plain", ": "],
    ["number", "3000"],
  ]);
});

test("booleans and null are keywords", () => {
  assert.deepEqual(types("  restart: true"), [
    ["plain", "  "],
    ["key", "restart"],
    ["plain", ": "],
    ["keyword", "true"],
  ]);
  assert.deepEqual(types("x: null").at(-1), ["keyword", "null"]);
});

test("comments are colored and win over everything after them", () => {
  assert.deepEqual(types("image: nginx # latest"), [
    ["key", "image"],
    ["plain", ": nginx "],
    ["comment", "# latest"],
  ]);
});

test("a hash inside quotes is not a comment", () => {
  assert.equal(commentStart('x: "a#b"'), -1);
  assert.equal(commentStart("x: a#b"), -1);
  assert.equal(commentStart("x: a #b"), 5);
  assert.equal(commentStart("# full line"), 0);
});

test("urls keep one plain token", () => {
  assert.deepEqual(types("  REDIS_URL: redis://libra-redis:6379"), [
    ["plain", "  "],
    ["key", "REDIS_URL"],
    ["plain", ": redis://libra-redis:6379"],
  ]);
});

test("list item keys are colored", () => {
  assert.deepEqual(types("- image: nginx"), [
    ["plain", "- "],
    ["key", "image"],
    ["plain", ": nginx"],
  ]);
});

test("empty lines yield no tokens", () => {
  assert.deepEqual(highlightYamlLine(""), []);
});

test("highlightCompose keeps one token list per line, trailing newline included", () => {
  const lines = highlightCompose("a: 1\n");
  assert.equal(lines.length, 2);
  assert.equal(lines[1].length, 0);
});

test("required env expressions do not warn when their keys are present", () => {
  const compose = [
    "SEARXNG_API_URL: ${SEARXNG_API_URL:?SEARXNG_API_URL is not set}",
    "LIBRA_AUTH_TOKEN: ${LIBRA_AUTH_TOKEN:?LIBRA_AUTH_TOKEN is not set}",
    "- ${LIBRA_DATA_PATH:?LIBRA_DATA_PATH is not set}:${LIBRA_DATA_DIR:-/data}",
  ].join("\n");
  assert.deepEqual(missingRequiredEnvVars(compose, ["SEARXNG_API_URL", "LIBRA_AUTH_TOKEN", "LIBRA_DATA_PATH"]), []);
});

test("a genuinely missing required env key still warns", () => {
  const compose = [
    "SEARXNG_API_URL: ${SEARXNG_API_URL:?SEARXNG_API_URL is not set}",
    "LIBRA_AUTH_TOKEN: ${LIBRA_AUTH_TOKEN:?LIBRA_AUTH_TOKEN is not set}",
  ].join("\n");
  assert.deepEqual(missingRequiredEnvVars(compose, ["SEARXNG_API_URL"]), ["LIBRA_AUTH_TOKEN"]);
});

test("defaulted and plain substitutions do not warn, but a bare required marker does", () => {
  const compose = [
    "PORT: ${LIBRA_CONTAINER_PORT:-3000}",
    "USER: ${LIBRA_USER?}",
    "PLAIN: ${MISSING_but_not_required}",
  ].join("\n");
  assert.deepEqual(missingRequiredEnvVars(compose, []), ["LIBRA_USER"]);
});

test("comments and escaped dollars do not produce required-env warnings", () => {
  assert.deepEqual(missingRequiredEnvVars("# ${COMMENTED:?ignored}", []), []);
  assert.deepEqual(missingRequiredEnvVars("x: $${ESCAPED:?ignored}", []), []);
  assert.deepEqual(missingRequiredEnvVars("x: $$${REAL:?required}", []), ["REAL"]);
});
