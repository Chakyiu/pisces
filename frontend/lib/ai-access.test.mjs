import assert from "node:assert/strict";
import test from "node:test";
import { arrowChoice, auditLabel, grantScopeHelp, immediateGrantHelp, levels, selectPolicy } from "./ai-access.ts";

test("arrow keys and clicks can only preview a new Immediate grant", () => {
  assert.deepEqual(levels, ["locked", "read", "operate", "immediate"]);
  for (const [saved, key] of [
    ["operate", "ArrowRight"], ["operate", "ArrowDown"],
    ["locked", "ArrowLeft"], ["locked", "ArrowUp"],
  ]) {
    const choice = arrowChoice(saved, key);
    assert.equal(choice, "immediate");
    assert.deepEqual(selectPolicy(saved, choice), { preview: true, save: null });
  }
  for (const key of ["Tab", "Enter", " ", "Escape"]) assert.equal(arrowChoice("immediate", key), null);
  for (const saved of levels) {
    assert.equal(selectPolicy(saved, "immediate").save, null);
    assert.deepEqual(selectPolicy(saved, saved), { preview: false, save: null });
  }
  assert.equal(arrowChoice("immediate", "ArrowLeft"), "operate");
  assert.equal(arrowChoice("immediate", "ArrowRight"), "locked");
  for (const next of ["locked", "read", "operate"]) {
    assert.deepEqual(selectPolicy("immediate", next), { preview: false, save: next });
  }
});

test("audit labels distinguish queueing, execution, denial and past events", () => {
  for (const [executionMode, outcome, label] of [
    ["proposal", "queued", "Proposal queued"],
    ["immediate", "success", "Applied immediately"],
    ["immediate", "failure", "Immediate action failed"],
    ["immediate", "unknown", "Completion unknown"],
    ["denied", "failure", "Denied"],
    [undefined, "success", "Success"],
    ["operator", "failure", "Failure"],
  ]) assert.equal(auditLabel({ executionMode, outcome }), label);
});

test("operator copy keeps stack and container grants independent", () => {
  assert.match(grantScopeHelp("stack"), /stack actions only/);
  assert.match(grantScopeHelp("container"), /independent of any stack policy/);
  assert.match(immediateGrantHelp("container"), /Immediate credential/);
  assert.match(immediateGrantHelp("stack"), /Operate credential queues a proposal/);
});
