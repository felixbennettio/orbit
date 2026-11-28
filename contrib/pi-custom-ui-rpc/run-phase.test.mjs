import assert from "node:assert/strict";
import test from "node:test";
import { runInNewContext } from "node:vm";
import { withRunPhase } from "./run-phase.js";

const source = `let state2 = {pendingMessageCount:session.pendingMessageCount};return success(id,"get_state",state2)`;
const patched = withRunPhase(source, "1.6.1");

function phase(session, activeCommands = 1, pendingExtensionRequests = new Map()) {
  return runInNewContext(`(function () { ${patched} })()`, {
    session: { isIdle: true, retryAttempt: 0, pendingMessageCount: 0, ...session },
    activeCommands,
    pendingExtensionRequests,
    id: "heartbeat",
    success: (_id, _command, state) => state.orbitRunPhaseV1,
  });
}

test("Pi 1.6.1 idle during the awaited settled hook remains finalizing", () => {
  assert.equal(phase({ _isEmittingAgentSettled: true }), "finalizing");
  assert.equal(phase({ _isEmittingAgentSettled: false }), "settled");
  assert.equal(phase({}), "busy");
});

test("remaining commands, UI requests, and retries prevent an authoritative settle", () => {
  const before = { _isEmittingAgentSettled: false };
  assert.equal(phase(before, 2), "busy");
  assert.equal(phase(before, 1, new Map([["approval", {}]])), "busy");
  assert.equal(phase({ ...before, retryAttempt: 1 }), "busy");
  assert.equal(phase({ ...before, isIdle: false }), "busy");
});

test("unknown versions and ambiguous anchors do not advertise the capability", () => {
  assert.equal(withRunPhase(source, "1.6.2"), source);
  assert.equal(withRunPhase(source + source, "1.6.1"), source + source);
  assert.equal(withRunPhase(patched, "1.6.1"), patched);
});
