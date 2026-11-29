#!/usr/bin/env node
/**
 * Behaviour tests for the Orbit guard extension entry.
 *
 * Run: node --test contrib/orbit-guard-extension/index.test.mjs
 *
 * Drives the extension the way pi does — `activate(pi)`, then `tool_call`
 * events — with a fake `pi` and a fake `ctx.ui`, asserting exactly when a
 * tool call is prompted, allowed, or blocked.
 */

import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test, { beforeEach } from "node:test";
import { EventEmitter } from "node:events";
import { observeApprovals } from "../orbit-subagents-extension/index.js";
import activateWorkflow from "../orbit-workflow-extension/index.js";

import activate from "./index.js";
import { OPTION_ALLOW_ONCE, OPTION_ALWAYS_ALLOW, OPTION_DENY } from "./policy.js";

let home;
let selectCalls;
let selectResult;
let lastOptions;
let lastTitle;

function approvalReason() {
  const [, metadata] = lastTitle.split("\n");
  return metadata ? JSON.parse(metadata) : undefined;
}

beforeEach(() => {
  home = fs.mkdtempSync(path.join(os.tmpdir(), "orbit-guard-entry-"));
  fs.mkdirSync(path.join(home, ".orbit-pi"), { recursive: true });
  selectCalls = 0;
  selectResult = OPTION_ALLOW_ONCE;
  lastOptions = [];
  lastTitle = undefined;
  process.env.HOME = home;
});

function modeFile(id = "session-a") {
  return path.join(home, ".orbit-pi", "access-sessions", `${id}.json`);
}

function setMode(mode, id = "session-a") {
  fs.mkdirSync(path.dirname(modeFile(id)), { recursive: true });
  fs.writeFileSync(modeFile(id), JSON.stringify({ mode }));
}

function allowFile() {
  fs.mkdirSync(path.dirname(modeFile()), { recursive: true });
  return path.join(path.dirname(modeFile()), "session-a.allow.json");
}

function fakePi() {
  const handlers = new Map();
  return {
    on(event, handler) {
      handlers.set(event, handler);
    },
    fire(event, payload, ctx) {
      const handler = handlers.get(event);
      assert.ok(handler, `no handler for ${event}`);
      return handler(payload, ctx);
    },
  };
}

function fakeCtx({ hasUI = true } = {}) {
  return {
    hasUI,
    sessionManager: { getSessionId: () => "session-a" },
    ui: {
      select: async (title, options) => {
        selectCalls += 1;
        lastOptions = options;
        lastTitle = title;
        assert.ok(options.includes(OPTION_ALLOW_ONCE), "offers allow-once");
        assert.ok(options.includes(OPTION_DENY), "offers deny");
        assert.ok(title.startsWith("[orbit-guard] "), "title carries the marker");
        return selectResult;
      },
    },
  };
}

function commitPrompt(pi, ctx, message, input = { source: "rpc", text: message.content }, id = "user-current") {
  const transform = pi.fire("input", input, ctx);
  pi.fire("before_agent_start", { messageType: "user", prompt: message.content, images: transform?.images }, ctx);
  pi.fire("message_end", { message }, ctx);
  ctx.sessionManager.getBranch = () => [{ id, type: "message", message }];
}

function reviewContext(pi, { verdict = "ALLOW", stopReason = "stop", complete, raw = "Edit the example file", api } = {}) {
  const model = { provider: "test-provider", id: "review-model", api };
  const calls = [];
  const ctx = {
    ...fakeCtx(),
    model: { provider: "other", id: "session-model" },
    sessionManager: { ...fakeCtx().sessionManager, getBranch: () => [
      { type: "message", message: { role: "user", content: "old request" } },
      { id: "user-current", type: "message", message: { role: "user", content: "Edit the example file" } },
    ] },
    modelRegistry: {
      find: (provider, id) => provider === model.provider && id === model.id ? model : undefined,
      hasConfiguredAuth: () => true,
      complete: async (...args) => {
        calls.push(args);
        return complete ? complete() : { stopReason, content: [{ type: "text", text: verdict }] };
      },
    },
  };
  commitPrompt(pi, ctx, { role: "user", content: "Edit the example file" }, { source: "rpc", text: raw });
  return { ctx, calls, model };
}

test("only the committed message object from the user-originated run can authorize a call", async () => {
  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi);
  setMode("auto-review");
  setReview(model);
  const content = "Edit the example file";
  for (const replace of [true, false]) {
    const matchingMessage = { role: "user", content };
    const input = pi.fire("input", { source: "rpc", text: content }, ctx);
    pi.fire("before_agent_start", { messageType: "user", prompt: content, images: replace ? input?.images : undefined }, ctx);
    pi.fire("message_end", { message: matchingMessage }, ctx);
    ctx.sessionManager.getBranch = () => [{ id: "same-text", type: "message", message: { ...matchingMessage } }];
    await pi.fire("tool_call", sampleEdit, ctx);
    assert.deepEqual(approvalReason(), { code: "ineligible" });
  }
  assert.equal(calls.length, 0);
});

test("queued user messages and adjacent extension prompts with matching text stay manual", async () => {
  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi);
  setMode("auto-review");
  setReview(model);
  const content = "Edit the example file";
  pi.fire("input", { source: "rpc", text: content, streamingBehavior: "steer" }, ctx);
  const message = { role: "user", content };
  pi.fire("message_end", { message }, ctx);
  ctx.sessionManager.getBranch = () => [{ id: "queued", type: "message", message }];
  await pi.fire("tool_call", sampleEdit, ctx);
  assert.deepEqual(approvalReason(), { code: "ineligible" });
  commitPrompt(pi, ctx, { role: "user", content }, { source: "extension", text: content }, "extension");
  await pi.fire("tool_call", sampleEdit, ctx);
  assert.deepEqual(approvalReason(), { code: "ineligible" });
  assert.equal(calls.length, 0);
});

test("virtual review models offer actionable manual fallback without calling Pi completion", async () => {
  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi, { api: "pi-virtual" });
  setMode("auto-review");
  setReview(model);
  await pi.fire("tool_call", sampleEdit, ctx);
  assert.deepEqual(approvalReason(), { code: "reviewer", reason: "Choose a nonvirtual model in Auto Review settings." });
  assert.equal(calls.length, 0);
});

test("a running child checks live Plan and Ask before direct allow and after relay replies", async (t) => {
  const events = new EventEmitter();
  const worker = { ...fakePi(), events };
  activate(worker);
  activateWorkflow({ ...fakePi(), events });
  const dir = fs.mkdtempSync(path.join(home, "approval-"));
  const setWorkflow = (mode) => fs.writeFileSync(path.join(home, ".orbit-pi", "workflow.json"), JSON.stringify({ "session-a": mode }));
  const stop = observeApprovals(dir, (_request, _signal, resolve, accept) => {
    accept();
    setWorkflow("ask");
    resolve(OPTION_ALLOW_ONCE);
  }, 5);
  t.after(stop);
  const env = { ORBIT_SUBAGENT_APPROVAL: dir, ORBIT_SUBAGENT_AGENT: "worker",
    ORBIT_SUBAGENT_CEILING: "edit", ORBIT_SUBAGENT_PARENT: "session-a", ORBIT_WORKFLOW_MODE: "build" };
  Object.assign(process.env, env);
  t.after(() => { for (const key of Object.keys(env)) delete process.env[key]; });
  const fire = (event) => worker.fire("tool_call", event, { ...fakeCtx({ hasUI: false }), signal: AbortSignal.timeout(500) });
  setMode("full-access");
  for (const mode of ["plan", "ask"]) {
    setWorkflow(mode);
    assert.match((await fire(sampleEdit))?.reason ?? "", /Switch to Build/);
    assert.equal(await fire({ toolName: "read", input: { path: "example.txt" } }), undefined);
  }
  process.env.ORBIT_SUBAGENT_CEILING = "exec";
  assert.equal(await fire(readCommand), undefined);
  assert.match((await fire(sampleCommand))?.reason ?? "", /read-only allowlist/);
  process.env.ORBIT_SUBAGENT_CEILING = "edit";
  setWorkflow("build");
  assert.equal((await fire(sampleCommand)).block, true);
  setMode("supervised");
  assert.match((await fire(sampleEdit))?.reason ?? "", /Switch to Build/);
});

function setReview(model, enabled = true) {
  fs.writeFileSync(path.join(home, ".orbit-pi", "auto-review.json"), JSON.stringify({ enabled, model }));
}

const sampleEdit = { toolName: "edit", input: { path: "example.txt", oldText: "old", newText: "new" } };
const sampleCommand = { toolName: "bash", input: { command: "mkdir example" } };
const readCommand = { toolName: "bash", input: { command: "git status --short" } };

test("Auto Review allows verified inspection and reviews changes and unknown tools", async () => {
  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi);
  setReview(model, false);
  setMode("auto-review");
  for (const event of [{ toolName: "bash", input: { command: "pwd" } }, { toolName: "read", input: { path: "example.txt" } }]) {
    assert.equal(await pi.fire("tool_call", event, ctx), undefined);
  }
  assert.equal(calls.length, 0);
  for (const event of [sampleEdit, { toolName: "custom", input: {} }, sampleCommand]) {
    assert.equal(await pi.fire("tool_call", event, ctx), undefined);
  }
  assert.equal(calls.length, 3);
  assert.equal(calls[0][0], model);
  assert.equal(selectCalls, 0);
  ctx.sessionManager.getSessionId = () => "session-b";
  assert.equal(await pi.fire("tool_call", sampleCommand, ctx), undefined);
  assert.equal(calls.length, 3);
  assert.equal(selectCalls, 1);
});

test("Auto Review discards an in-flight verdict when access or workflow changes", async () => {
  const pi = fakePi();
  activate(pi);
  selectResult = OPTION_DENY;
  for (const change of ["access", "workflow"]) {
    const { ctx, calls, model } = reviewContext(pi, { complete: () => {
      if (change === "access") setMode("supervised");
      else fs.writeFileSync(path.join(home, ".orbit-pi", "workflow.json"), JSON.stringify({ "session-a": "plan" }));
      return { stopReason: "stop", content: [{ type: "text", text: "ALLOW" }] };
    } });
    setReview(model, false);
    setMode("auto-review");
    assert.equal((await pi.fire("tool_call", sampleCommand, ctx)).block, true);
    assert.equal(calls.length, 1);
  }
  assert.equal(selectCalls, 2);
});

test("Auto Review leaves Plan, Ask, remote, and child approvals manual", async () => {
  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi);
  setReview(model, false);
  setMode("auto-review");
  const workflow = path.join(home, ".orbit-pi", "workflow.json");
  for (const mode of ["plan", "ask"]) {
    fs.writeFileSync(workflow, JSON.stringify({ "session-a": mode }));
    await pi.fire("tool_call", sampleCommand, ctx);
  }
  fs.unlinkSync(workflow);
  process.env.ORBIT_REMOTE_SESSION = "1";
  try {
    await pi.fire("tool_call", sampleCommand, ctx);
  } finally {
    delete process.env.ORBIT_REMOTE_SESSION;
  }
  process.env.ORBIT_SUBAGENT_CEILING = "edit";
  process.env.ORBIT_SUBAGENT_PARENT = "session-a";
  try {
    assert.equal((await pi.fire("tool_call", sampleCommand, ctx)).block, true);
    await pi.fire("tool_call", sampleEdit, ctx);
  } finally {
    delete process.env.ORBIT_SUBAGENT_CEILING;
    delete process.env.ORBIT_SUBAGENT_PARENT;
  }
  assert.equal(calls.length, 0);
  assert.equal(selectCalls, 3);
});

test("child access inherits live or stays custom under guard restrictions", async () => {
  const pi = fakePi();
  activate(pi);
  const ctx = fakeCtx({ hasUI: false });
  const childEnv = {
    ORBIT_SUBAGENT_AGENT: "worker",
    ORBIT_SUBAGENT_CEILING: "exec",
    ORBIT_SUBAGENT_PARENT: "session-a",
  };
  Object.assign(process.env, childEnv);
  try {
    setMode("supervised");
    assert.equal((await pi.fire("tool_call", sampleEdit, ctx)).block, true);
    setMode("full-access");
    assert.equal(await pi.fire("tool_call", sampleEdit, ctx), undefined);

    process.env.ORBIT_SUBAGENT_ACCESS = "supervised";
    fs.writeFileSync(allowFile(), JSON.stringify({ supervised: ["edit"] }));
    assert.equal((await pi.fire("tool_call", sampleEdit, ctx)).block, true, "custom ignores parent grants");
    process.env.ORBIT_SUBAGENT_ACCESS = "auto-review";
    assert.match((await pi.fire("tool_call", sampleEdit, ctx)).reason, /no UI/);
    assert.match((await pi.fire("tool_call", sampleCommand, ctx)).reason, /no UI/);

    process.env.ORBIT_SUBAGENT_ACCESS = "full-access";
    fs.writeFileSync(path.join(home, ".orbit-pi", "access-rules.json"), JSON.stringify({
      rules: [{ scope: "agent:worker", target: "edit", pattern: "", action: "deny" }],
    }));
    assert.match((await pi.fire("tool_call", sampleEdit, ctx)).reason, /permission rule/);
    process.env.ORBIT_SUBAGENT_CEILING = "read";
    assert.match((await pi.fire("tool_call", sampleEdit, ctx)).reason, /read-only/);
    process.env.ORBIT_SUBAGENT_CEILING = "exec";
    process.env.ORBIT_REMOTE_SESSION = "1";
    assert.match((await pi.fire("tool_call", sampleCommand, ctx)).reason, /no UI/);
  } finally {
    for (const name of [...Object.keys(childEnv), "ORBIT_SUBAGENT_ACCESS", "ORBIT_REMOTE_SESSION"]) {
      delete process.env[name];
    }
  }
});

test("modes and remembered grants are isolated by session", async () => {
  const pi = fakePi();
  activate(pi);
  const a = fakeCtx();
  const b = { ...fakeCtx(), sessionManager: { getSessionId: () => "session-b" } };
  setMode("full-access");
  selectResult = OPTION_DENY;
  assert.equal(await pi.fire("tool_call", sampleEdit, a), undefined);
  assert.equal((await pi.fire("tool_call", sampleEdit, b)).block, true);
  setMode("supervised");
  selectResult = OPTION_ALWAYS_ALLOW;
  await pi.fire("tool_call", sampleEdit, a);
  selectResult = OPTION_DENY;
  assert.equal(await pi.fire("tool_call", sampleEdit, a), undefined);
  assert.equal((await pi.fire("tool_call", sampleEdit, b)).block, true);
  assert.equal(selectCalls, 3);
});

test("expanded slash commands are never sent for review", async () => {
  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi, { raw: "/skill:example" });
  setMode("auto-review");
  setReview(model);
  await pi.fire("tool_call", sampleCommand, ctx);
  assert.equal(calls.length, 0);
  assert.equal(selectCalls, 1);
  assert.deepEqual(approvalReason(), { code: "ineligible" });
});

test("image prompts and oversized heredocs never send partial evidence", async () => {
  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi);
  setMode("auto-review");
  setReview(model);
  const image = { type: "image", data: "fake-image-data", mimeType: "image/png" };
  pi.fire("input", { source: "rpc", text: "Inspect the screenshot", images: [image] });
  const getBranch = ctx.sessionManager.getBranch;
  ctx.sessionManager.getBranch = () => [{ type: "message", message: {
    role: "user", content: [{ type: "text", text: "Inspect the screenshot" }, image],
  } }];
  await pi.fire("tool_call", sampleCommand, ctx);
  assert.deepEqual(approvalReason(), { code: "image_input" });
  ctx.sessionManager.getBranch = getBranch;
  const command = `python3 - <<'PY'\n${"a".repeat(24_000)}\nPY`;
  await pi.fire("tool_call", { toolName: "bash", input: { command } }, ctx);
  assert.deepEqual(approvalReason(), { code: "evidence_too_large" });
  assert.equal(calls.length, 0);
  assert.equal(selectCalls, 2);
});

test("an aborted review cancels the provider and skips fallback", async () => {
  const pi = fakePi();
  activate(pi);
  let started;
  const ready = new Promise((resolve) => { started = resolve; });
  const { ctx, calls, model } = reviewContext(pi, { complete: () => {
    started();
    return new Promise(() => {});
  } });
  const controller = new AbortController();
  ctx.signal = controller.signal;
  setMode("auto-review");
  setReview(model);
  const result = pi.fire("tool_call", sampleCommand, ctx);
  await ready;
  controller.abort();
  assert.equal((await result).block, true);
  assert.equal(calls[0][2].signal.aborted, true);
  assert.equal(selectCalls, 0);
});

test("review timeout falls back to human confirmation", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const pi = fakePi();
  activate(pi);
  let started;
  const ready = new Promise((resolve) => { started = resolve; });
  const { ctx, calls, model } = reviewContext(pi, { complete: () => {
    started();
    return new Promise(() => {});
  } });
  setMode("auto-review");
  setReview(model, false);
  const result = pi.fire("tool_call", sampleCommand, ctx);
  await ready;
  t.mock.timers.tick(11_999);
  assert.equal(selectCalls, 0);
  t.mock.timers.tick(1);
  assert.equal(await result, undefined);
  assert.equal(calls[0][2].signal.aborted, true);
  assert.equal(selectCalls, 1);
  assert.deepEqual(approvalReason(), { code: "timeout" });
});

test("the parent guard rejects child review requests even with Auto Review enabled", async () => {
  const parent = { ...fakePi(), events: new EventEmitter() };
  activate(parent);
  const { ctx, calls, model } = reviewContext(parent);
  setReview(model);
  let accepted = false;
  const result = await new Promise((resolve) => {
    parent.events.emit("orbit:child-approval", {
      request: { phase: "review", tool: "edit", input: sampleEdit.input },
      ctx, signal: new AbortController().signal, resolve,
      accept: () => { accepted = true; }, agent: "alpha", cwd: null,
    });
  });
  assert.equal(accepted, true);
  assert.equal(calls.length, 0);
  assert.equal(selectCalls, 0);
  assert.equal(result, null);
});

test("trusted relay uses live Full access, explains missing modes, and reviews inherited Auto Review", async () => {
  const parent = { ...fakePi(), events: new EventEmitter() };
  activate(parent);
  const { ctx, calls, model } = reviewContext(parent, { verdict: "ASK: This could overwrite valuable data." });
  setReview(model);
  const delegation = {
    sessionId: "session-a", access: "inherit", workflowMode: "build", ceiling: "exec", sameWorkspace: true, userEntryId: "user-current",
  };
  const approve = (event, policy = delegation) => new Promise((resolve) => parent.events.emit("orbit:child-approval", {
    request: { phase: "ask", tool: event.toolName, input: event.input },
    ctx, signal: new AbortController().signal, resolve, accept() {}, agent: "worker", delegation: policy,
  }));
  setMode("full-access");
  assert.deepEqual(await approve(readCommand), { decision: "orbit:allow-by-policy" });
  assert.equal(selectCalls, 0);
  fs.unlinkSync(modeFile());
  fs.writeFileSync(path.join(home, ".orbit-pi", "access.json"), JSON.stringify({ mode: "full-access" }));
  await approve(readCommand);
  assert.equal(selectCalls, 1);
  assert.match(lastTitle, /session access mode is unavailable/i);
  setMode("auto-review");
  await approve(sampleEdit);
  assert.equal(calls.length, 1);
  assert.deepEqual(JSON.parse(calls[0][1].messages[0].content[0].text), {
    userRequest: "Edit the example file", tool: "edit", arguments: sampleEdit.input,
  });
  assert.deepEqual(approvalReason(), { code: "reviewer", reason: "This could overwrite valuable data." });
  await approve(sampleEdit, { ...delegation, userEntryId: "old-turn" });
  assert.equal(calls.length, 1);
  await approve(sampleEdit, { ...delegation, sessionId: "stale-id" });
  assert.equal(calls.length, 1);
  assert.match(lastTitle, /session access mode is unavailable/i);
  setRules([{ scope: "agent:worker", target: "edit", pattern: "", action: "ask" }]);
  await approve(sampleEdit);
  assert.deepEqual(approvalReason(), { code: "explicit_ask" });
  assert.equal(calls.length, 1);
});

test("a relayed reviewer approval is single-call and cannot override an intervening Ask rule", async (t) => {
  const parent = { ...fakePi(), events: new EventEmitter() };
  const worker = fakePi();
  activate(parent);
  activate(worker);
  const { ctx, calls, model } = reviewContext(parent);
  setMode("auto-review");
  setReview(model);
  const dir = fs.mkdtempSync(path.join(home, "approval-"));
  const delegation = {
    sessionId: "session-a", access: "inherit", workflowMode: "build",
    ceiling: "exec", sameWorkspace: true, userEntryId: "user-current",
  };
  let addAskRule = false;
  const stop = observeApprovals(dir, (request, signal, resolve, accept) => {
    parent.events.emit("orbit:child-approval", {
      request, ctx, signal, accept, agent: "worker", delegation,
      resolve(value) {
        if (addAskRule) setRules([{ scope: "agent:worker", target: "edit", pattern: "", action: "ask" }]);
        resolve(value);
      },
    });
  }, 5);
  t.after(stop);
  const fire = () => {
    Object.assign(process.env, { ORBIT_SUBAGENT_APPROVAL: dir, ORBIT_SUBAGENT_AGENT: "worker",
      ORBIT_SUBAGENT_CEILING: "exec", ORBIT_SUBAGENT_PARENT: "session-a" });
    try {
      return worker.fire("tool_call", sampleEdit, { ...fakeCtx({ hasUI: false }), signal: AbortSignal.timeout(1500) });
    } finally {
      for (const key of ["APPROVAL", "AGENT", "CEILING", "PARENT"]) delete process.env[`ORBIT_SUBAGENT_${key}`];
    }
  };
  assert.equal(await fire(), undefined);
  addAskRule = true;
  assert.equal((await fire()).block, true);
  assert.equal(calls.length, 2);
  assert.equal(selectCalls, 0);
});

test("review evidence with an image or credential-like argument stays manual", async () => {
  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi);
  setMode("auto-review");
  setReview(model);
  for (const input of [{ token: "synthetic-secret" }, { blob: { type: "image", data: "image-bytes" } }]) {
    await pi.fire("tool_call", { toolName: "custom", input }, ctx);
  }
  assert.equal(calls.length, 0);
  assert.equal(selectCalls, 2);
});

test("simultaneous workers relay independently and cancellation releases the approval bar", async (t) => {
  const parent = { ...fakePi(), events: new EventEmitter() };
  activate(parent);
  const { ctx, calls, model } = reviewContext(parent, { verdict: "ASK" });
  setReview(model);
  const shown = [];
  const dismissed = [];
  const phases = [];
  const pending = new EventEmitter();
  ctx.ui.select = (title, options, { signal }) => new Promise((resolve) => {
    assert.deepEqual(options, [OPTION_ALLOW_ONCE, OPTION_DENY]);
    signal.addEventListener("abort", () => resolve(undefined), { once: true });
    shown.push({ title, resolve });
    pending.emit("show");
  });
  ctx.ui.setStatus = (key, title) => dismissed.push({ key, title });
  const workers = ["alpha", "beta"].map((agent) => {
    const pi = fakePi();
    activate(pi);
    const dir = fs.mkdtempSync(path.join(home, "approval-"));
    const stop = observeApprovals(dir, (request, signal, resolve, accept) => {
      phases.push(request.phase);
      parent.events.emit("orbit:child-approval", { request, ctx, signal, resolve, accept, agent });
    }, 5);
    t.after(stop);
    const controller = new AbortController();
    return { agent, pi, dir, controller, ctx: { ...fakeCtx({ hasUI: false }), signal: controller.signal } };
  });
  const fire = ({ pi, dir, ctx: childCtx, agent }, event = sampleEdit) => {
    const env = { ORBIT_SUBAGENT_APPROVAL: dir, ORBIT_SUBAGENT_AGENT: agent,
      ORBIT_SUBAGENT_CEILING: "edit", ORBIT_SUBAGENT_PARENT: "session-a" };
    Object.assign(process.env, env);
    try { return pi.fire("tool_call", event, childCtx); }
    finally { for (const key of Object.keys(env)) delete process.env[key]; }
  };
  setMode("full-access", "session-b");
  const results = workers.map((worker) => fire(worker));
  await new Promise((resolve) => pending.once("show", resolve));
  const first = workers.findIndex(({ agent }) => shown[0].title.includes(agent));
  assert.ok(first >= 0);
  assert.deepEqual(JSON.parse(shown[0].title.split("\n")[1]), { code: "child_manual" });
  const next = new Promise((resolve) => pending.once("show", resolve));
  workers[first].controller.abort();
  assert.equal((await results[first]).block, true);
  await next;
  assert.deepEqual(dismissed, [{ key: "orbit:approval-cancel", title: shown[0].title }]);
  assert.match(shown[1].title, new RegExp(workers[1 - first].agent));
  shown[1].resolve(OPTION_ALLOW_ONCE);
  assert.equal(await results[1 - first], undefined);
  assert.deepEqual(phases, ["ask", "ask"]);
  assert.equal(calls.length, 0);
  const live = workers[1 - first];
  setMode("auto-accept-edits");
  assert.equal(await fire(live), undefined);
  setMode("full-access");
  fs.writeFileSync(path.join(home, ".orbit-pi", "access-rules.json"), JSON.stringify({
    rules: [{ scope: `agent:${live.agent}`, target: "edit", action: "deny" }],
  }));
  assert.match((await fire(live)).reason, /permission rule/);
  assert.match((await fire(live, { toolName: "bash", input: {} })).reason, /cannot use bash/i);
  assert.equal(shown.length, 2);
});

test("only Auto Review uses the saved model, regardless of legacy opt-in", async () => {
  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi);
  setReview(model);
  for (const mode of ["supervised", "auto-accept-edits", "full-access"]) {
    setMode(mode);
    await pi.fire("tool_call", sampleCommand, ctx);
    assert.equal(calls.length, 0);
  }
  assert.equal(selectCalls, 2);
  setMode("auto-review");
  assert.equal(await pi.fire("tool_call", sampleCommand, ctx), undefined);
  assert.equal(selectCalls, 2);
  assert.equal(calls.length, 1);
  assert.equal(calls[0][0], model);
  const evidence = JSON.parse(calls[0][1].messages[0].content[0].text);
  assert.deepEqual(evidence, { userRequest: "Edit the example file", tool: "bash", arguments: sampleCommand.input });
  assert.equal(calls[0][1].tools, undefined);
  assert.equal(fs.existsSync(allowFile()), false);
});

test("explicit Ask and Deny stay authoritative", async () => {
  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi);
  setMode("auto-review");
  setReview(model, false);
  for (const action of ["ask", "deny"]) {
    fs.writeFileSync(path.join(home, ".orbit-pi", "access-rules.json"), JSON.stringify({
      rules: [{ scope: "any", target: "any", pattern: "", action }],
    }));
    const result = await pi.fire("tool_call", sampleEdit, ctx);
    assert.equal(Boolean(result?.block), action === "deny");
  }
  assert.equal(calls.length, 0);
  assert.equal(selectCalls, 1);
  assert.deepEqual(approvalReason(), { code: "explicit_ask" });
});

test("a completed ASK carries a safe reviewer explanation", async () => {
  const pi = fakePi();
  activate(pi);
  setMode("auto-review");
  for (const [verdict, reason] of [
    ["ASK: The request does not authorize this command.", { code: "reviewer", reason: "The request does not authorize this command." }],
    ["DENY: This operation needs authorization.", { code: "reviewer", reason: "This operation needs authorization." }],
    ["ASK: 用户只授权查看目录，写入文件需要确认。", { code: "reviewer", reason: "用户只授权查看目录，写入文件需要确认。" }],
    ["ASK: 用户只允许查看目录中的文件而没有授权修改任何文件内容。", { code: "reviewer", reason: "用户只允许查看目录中的文件而没有授权修改任何文件内容。" }],
    ["ASK: The credential is sk-example-123456.", { code: "reviewer_reason_hidden" }],
    ["ASK: The command contains a secret phrase.", { code: "reviewer_reason_hidden" }],
    ["ASK: The credential is Secret.", { code: "reviewer_reason_hidden" }],
    ["DENY:", { code: "reviewer_reason_missing" }],
  ]) {
    const { ctx, model, calls } = reviewContext(pi, { verdict });
    setReview(model);
    await pi.fire("tool_call", { toolName: "bash", input: { command: "secret phrase" } }, ctx);
    assert.match(calls[0][1].systemPrompt, /Always include a reason/);
    assert.deepEqual(approvalReason(), reason);
  }
});

test("indeterminate, incomplete, and failed reviews fall back to manual approval", async () => {
  const pi = fakePi();
  activate(pi);
  setMode("auto-review");
  for (const [opts, code] of [[{ verdict: "ASK" }, "reviewer_reason_missing"],
    [{ verdict: "ALLOW with reservations" }, "review_failed"],
    [{ stopReason: "length" }, "review_failed"],
    [{ stopReason: "error", verdict: "ASK: Provider error detail" }, "review_failed"],
    [{ complete: () => { throw new Error("private provider error"); } }, "review_failed"],
  ]) {
    const { ctx, model, calls } = reviewContext(pi, opts);
    setReview(model, false);
    await pi.fire("tool_call", sampleCommand, ctx);
    assert.equal(calls.length, 1);
    assert.deepEqual(approvalReason(), { code });
    assert.doesNotMatch(lastTitle, /provider error/i);
  }
  const { ctx, calls, model } = reviewContext(pi);
  for (const [saved, code] of [[null, "missing_model"], [{ provider: "test-provider", id: "removed" }, "missing_model"], [model, "missing_auth"]]) {
    setReview(saved, false);
    ctx.modelRegistry.hasConfiguredAuth = () => false;
    await pi.fire("tool_call", sampleCommand, ctx);
    assert.deepEqual(approvalReason(), { code });
  }
  assert.equal(calls.length, 0);
  assert.equal(selectCalls, 8);
});

test("an in-flight verdict cannot outrun a newly saved Deny or a cleared model", async () => {
  const pi = fakePi();
  activate(pi);
  setMode("auto-review");
  for (const change of ["clear", "deny"]) {
    const { ctx, model, calls } = reviewContext(pi, { complete: () => {
      if (change === "clear") setReview(null);
      else fs.writeFileSync(path.join(home, ".orbit-pi", "access-rules.json"), JSON.stringify({
        rules: [{ scope: "any", target: "any", pattern: "", action: "deny" }],
      }));
      return { stopReason: "stop", content: [{ type: "text", text: "ALLOW" }] };
    } });
    setReview(model);
    const result = await pi.fire("tool_call", sampleCommand, ctx);
    assert.equal(calls.length, 1);
    assert.equal(Boolean(result?.block), change === "deny");
  }
  assert.equal(selectCalls, 1);
});

test("a broken rules store blocks tools even when the mode normally allows them", async () => {
  fs.writeFileSync(path.join(home, ".orbit-pi", "access-rules.json"), "{broken");
  const pi = fakePi();
  activate(pi);
  for (const mode of ["supervised", "auto-accept-edits", "full-access"]) {
    setMode(mode);
    for (const toolName of ["read", "webfetch", "edit", "bash"]) {
      const result = await pi.fire("tool_call", { toolName, input: {} }, fakeCtx());
      assert.equal(result.block, true, `${mode} ${toolName}`);
      assert.match(result.reason, /permission rules/i);
    }
  }
  assert.equal(selectCalls, 0);
});

test("full-access never prompts", async () => {
  setMode("full-access");
  const pi = fakePi();
  activate(pi);
  const result = await pi.fire(
    "tool_call",
    { toolName: "bash", input: { command: "rm -rf build" } },
    fakeCtx(),
  );
  assert.equal(result, undefined);
  assert.equal(selectCalls, 0);
});

test("supervised allows reads and prompts for edits", async () => {
  setMode("supervised");
  const pi = fakePi();
  activate(pi);

  const read = await pi.fire("tool_call", { toolName: "read", input: { path: "a" } }, fakeCtx());
  assert.equal(read, undefined, "reads pass through");
  assert.equal(selectCalls, 0);

  const edit = await pi.fire("tool_call", { toolName: "edit", input: { path: "a" } }, fakeCtx());
  assert.equal(edit, undefined, "allowed once runs");
  assert.equal(selectCalls, 1);
});

test("a denied call blocks with a reason", async () => {
  setMode("supervised");
  selectResult = OPTION_DENY;
  const pi = fakePi();
  activate(pi);
  const result = await pi.fire(
    "tool_call",
    { toolName: "bash", input: { command: "sudo rm -rf /" } },
    fakeCtx(),
  );
  assert.equal(result.block, true);
  assert.match(result.reason, /Denied/);
});

test("always allow records a whole-file tool and stops prompting for it", async () => {
  setMode("supervised");
  selectResult = OPTION_ALWAYS_ALLOW;
  const pi = fakePi();
  activate(pi);

  await pi.fire("tool_call", { toolName: "edit", input: { path: "a" } }, fakeCtx());
  assert.equal(selectCalls, 1);
  assert.ok(lastOptions.includes(OPTION_ALWAYS_ALLOW), "edit may be granted");
  const written = JSON.parse(fs.readFileSync(allowFile(), "utf8"));
  assert.deepEqual(written.supervised, ["edit"]);

  // A second edit in the same mode is allowed without a prompt.
  const second = await pi.fire("tool_call", { toolName: "edit", input: { path: "b" } }, fakeCtx());
  assert.equal(second, undefined);
  assert.equal(selectCalls, 1, "no second prompt");
});

test("a command can never be granted for the whole session", async () => {
  // Approving `ls` once must not approve every later command: the button is not
  // offered for exec tools, and a legacy `["bash"]` grant in the file is ignored.
  setMode("supervised");
  selectResult = OPTION_ALWAYS_ALLOW;
  const pi = fakePi();
  activate(pi);

  const result = await pi.fire(
    "tool_call",
    { toolName: "bash", input: { command: "ls" } },
    fakeCtx(),
  );
  assert.ok(!lastOptions.includes(OPTION_ALWAYS_ALLOW), "no grant button for bash");
  assert.equal(result.block, true, "an unsupported choice is a denial, not an allow");
  assert.equal(fs.existsSync(allowFile()), false, "nothing recorded");

  // A grant written by an older Orbit does not survive either.
  fs.writeFileSync(allowFile(), JSON.stringify({ supervised: ["bash"] }));
  selectResult = OPTION_DENY;
  await pi.fire("tool_call", { toolName: "bash", input: { command: "ls" } }, fakeCtx());
  assert.equal(selectCalls, 2, "still asks after a stale grant");
});

test("auto-accept-edits skips the prompt for edits but asks for exec", async () => {
  setMode("auto-accept-edits");
  const pi = fakePi();
  activate(pi);

  const edit = await pi.fire("tool_call", { toolName: "write", input: { path: "a" } }, fakeCtx());
  assert.equal(edit, undefined);
  assert.equal(selectCalls, 0, "edits are not confirmed");

  await pi.fire("tool_call", { toolName: "bash", input: { command: "ls" } }, fakeCtx());
  assert.equal(selectCalls, 1, "exec is confirmed");
});

test("without a UI a confirmation-required call is blocked, not allowed", async () => {
  setMode("supervised");
  const pi = fakePi();
  activate(pi);
  const result = await pi.fire(
    "tool_call",
    { toolName: "edit", input: { path: "a" } },
    fakeCtx({ hasUI: false }),
  );
  assert.equal(result.block, true);
  assert.equal(selectCalls, 0);
});

test("a dismissed or throwing prompt fails closed", async () => {
  setMode("supervised");
  const pi = fakePi();
  activate(pi);

  selectResult = undefined; // Esc / cancel
  const dismissed = await pi.fire("tool_call", { toolName: "bash", input: { command: "ls" } }, fakeCtx());
  assert.equal(dismissed.block, true);

  const throwing = {
    hasUI: true,
    ui: {
      select: async () => {
        throw new Error("dialog cancelled");
      },
    },
  };
  const threw = await pi.fire("tool_call", { toolName: "bash", input: { command: "ls" } }, throwing);
  assert.equal(threw.block, true);
});

test("a missing mode file behaves as supervised, not full-access", async () => {
  // The file is absent, so the guard has no mode to enforce: the safe reading is
  // "ask", never "allow everything".
  const pi = fakePi();
  activate(pi);
  const result = await pi.fire("tool_call", { toolName: "bash", input: { command: "ls" } }, fakeCtx());
  assert.equal(selectCalls, 1, "it asked instead of allowing");
  assert.equal(result, undefined, "the answer was allow-once");
});

test("a corrupt mode file behaves as supervised, not full-access", async () => {
  setMode("supervised");
  fs.writeFileSync(modeFile(), "{not json");
  const pi = fakePi();
  activate(pi);
  await pi.fire("tool_call", { toolName: "edit", input: { path: "a" } }, fakeCtx());
  assert.equal(selectCalls, 1, "a half-written file must not widen access");
});

test("parallel prompts are serialized, never stacked", async () => {
  setMode("supervised");
  let active = 0;
  let maxActive = 0;
  const ctx = {
    hasUI: true,
    ui: {
      select: async () => {
        active += 1;
        maxActive = Math.max(maxActive, active);
        await new Promise((resolve) => setTimeout(resolve, 5));
        active -= 1;
        return OPTION_ALLOW_ONCE;
      },
    },
  };
  const pi = fakePi();
  activate(pi);
  await Promise.all([
    pi.fire("tool_call", { toolName: "bash", input: { command: "a" } }, ctx),
    pi.fire("tool_call", { toolName: "bash", input: { command: "b" } }, ctx),
  ]);
  assert.equal(maxActive, 1, "only one prompt in flight at a time");
});

test("a child's ceiling is enforced even under full-access", async () => {
  setMode("full-access");
  process.env.ORBIT_SUBAGENT_CEILING = "read";
  process.env.ORBIT_SUBAGENT_AGENT = "scout";
  try {
    const pi = fakePi();
    activate(pi);
    const allowed = await pi.fire("tool_call", { toolName: "grep", input: { pattern: "x" } }, fakeCtx());
    assert.equal(allowed, undefined, "read tool runs");
    const blocked = await pi.fire("tool_call", { toolName: "bash", input: { command: "rm -rf x" } }, fakeCtx({ hasUI: false }));
    assert.equal(blocked.block, true);
    assert.match(blocked.reason, /Blocked: Subagent scout is read-only and cannot use bash/);
    assert.equal(selectCalls, 0, "a tier is not something the user can approve away");
  } finally {
    delete process.env.ORBIT_SUBAGENT_CEILING;
    delete process.env.ORBIT_SUBAGENT_AGENT;
  }
});

test("child tool scoping hides parent coordination before the first turn and after late activation", async () => {
  const childEnv = { ORBIT_SUBAGENT_CEILING: "exec", ORBIT_SUBAGENT_AGENT: "worker" };
  Object.assign(process.env, childEnv);
  try {
    let active = ["read", "bash", "todo", "mcp__sample__write"];
    const pi = { ...fakePi(), getActiveTools: () => active, setActiveTools: (next) => { active = next; } };
    activate(pi);
    pi.fire("session_start");
    assert.deepEqual(active, ["read", "bash"]);
    active.push("todo", "get_goal", "edit");
    pi.fire("before_agent_start", {}, fakeCtx());
    assert.deepEqual(active, ["read", "bash", "edit"]);
    process.env.ORBIT_SUBAGENT_CEILING = "all";
    active.push("todo", "mcp__sample__write");
    pi.fire("before_agent_start", {}, fakeCtx());
    assert.deepEqual(active, ["read", "bash", "edit", "mcp__sample__write"]);
    assert.match((await pi.fire("tool_call", { toolName: "todo", input: {} }, fakeCtx())).reason, /reserved for the parent/);
  } finally {
    for (const key of Object.keys(childEnv)) delete process.env[key];
  }
});

test("no ceiling leaves the previous behaviour untouched", async () => {
  setMode("supervised");
  delete process.env.ORBIT_SUBAGENT_CEILING;
  const pi = fakePi();
  activate(pi);
  const result = await pi.fire("tool_call", { toolName: "edit", input: { path: "a" } }, fakeCtx());
  assert.equal(result, undefined);
  assert.equal(selectCalls, 1);
});

// ── permission rules (Settings → Permissions) ───────────────────────────

/** Write the rules file Orbit's Settings page owns. */
function setRules(rules) {
  fs.writeFileSync(
    path.join(home, ".orbit-pi", "access-rules.json"),
    JSON.stringify({ version: 1, rules }),
  );
}

test("an allow rule runs a command without prompting", async () => {
  setMode("supervised");
  setRules([{ scope: "any", target: "exec", pattern: "git status*", action: "allow" }]);
  const pi = fakePi();
  activate(pi);

  const result = await pi.fire(
    "tool_call",
    { toolName: "bash", input: { command: "git status --short" } },
    fakeCtx(),
  );
  assert.equal(result, undefined, "runs");
  assert.equal(selectCalls, 0, "no prompt");
});

test("full-access never prompts, even with an ask rule stored", async () => {
  setMode("full-access");
  setRules([
    { scope: "any", target: "exec", pattern: "rm *", action: "ask" },
    { scope: "any", target: "edit", pattern: "", action: "deny" },
  ]);
  const pi = fakePi();
  activate(pi);

  for (const [tool, input] of [
    ["bash", { command: "rm -rf build" }],
    ["edit", { path: "a" }],
  ]) {
    const result = await pi.fire("tool_call", { toolName: tool, input }, fakeCtx());
    assert.equal(result, undefined, `${tool} runs`);
  }
  assert.equal(selectCalls, 0, "nothing asked");
});

test("a deny rule blocks without a prompt and names the call", async () => {
  setMode("supervised");
  setRules([{ scope: "any", target: "exec", pattern: "rm *", action: "deny" }]);
  const pi = fakePi();
  activate(pi);

  const result = await pi.fire("tool_call", { toolName: "bash", input: { command: "rm -rf .." } }, fakeCtx());
  assert.equal(result.block, true);
  assert.match(result.reason, /permission rule/);
  assert.match(result.reason, /rm -rf \.\./);
  assert.equal(selectCalls, 0, "nothing to approve");
});

test("a subagent-scoped rule applies to that child only", async () => {
  setMode("supervised");
  setRules([{ scope: "agent:worker", target: "exec", pattern: "git *", action: "allow" }]);
  const pi = fakePi();
  activate(pi);

  process.env.ORBIT_SUBAGENT_CEILING = "exec";
  process.env.ORBIT_SUBAGENT_AGENT = "worker";
  try {
    const child = await pi.fire(
      "tool_call",
      { toolName: "bash", input: { command: "git status" } },
      fakeCtx({ hasUI: false }),
    );
    assert.equal(child, undefined, "the worker's own rule allows it with no UI");
  } finally {
    delete process.env.ORBIT_SUBAGENT_CEILING;
    delete process.env.ORBIT_SUBAGENT_AGENT;
  }

  selectResult = OPTION_ALLOW_ONCE;
  await pi.fire("tool_call", { toolName: "bash", input: { command: "git status" } }, fakeCtx());
  assert.equal(selectCalls, 1, "the main session is still asked");
});

test("a main-session rule never applies to a child", async () => {
  setMode("supervised");
  setRules([{ scope: "session", target: "exec", pattern: "git *", action: "allow" }]);
  const pi = fakePi();
  activate(pi);

  process.env.ORBIT_SUBAGENT_CEILING = "exec";
  process.env.ORBIT_SUBAGENT_AGENT = "worker";
  try {
    const child = await pi.fire(
      "tool_call",
      { toolName: "bash", input: { command: "git status" } },
      fakeCtx({ hasUI: false }),
    );
    assert.equal(child.block, true, "a child has no UI, so an unruled call is blocked");
  } finally {
    delete process.env.ORBIT_SUBAGENT_CEILING;
    delete process.env.ORBIT_SUBAGENT_AGENT;
  }
});

test("a rule cannot widen a child past its ceiling", async () => {
  setMode("full-access");
  setRules([{ scope: "any", target: "exec", pattern: "*", action: "allow" }]);
  process.env.ORBIT_SUBAGENT_CEILING = "read";
  process.env.ORBIT_SUBAGENT_AGENT = "scout";
  try {
    const pi = fakePi();
    activate(pi);
    const result = await pi.fire(
      "tool_call",
      { toolName: "bash", input: { command: "ls" } },
      fakeCtx({ hasUI: false }),
    );
    assert.equal(result.block, true, "the ceiling still clamps");
    assert.match(result.reason, /read-only/);
  } finally {
    delete process.env.ORBIT_SUBAGENT_CEILING;
    delete process.env.ORBIT_SUBAGENT_AGENT;
  }
});

test("a missing rules file keeps the mode default", async () => {
  setMode("supervised");
  const pi = fakePi();
  activate(pi);
  await pi.fire("tool_call", { toolName: "edit", input: { path: "a" } }, fakeCtx());
  assert.equal(selectCalls, 1, "asked as supervised does");
});
