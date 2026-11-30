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
  const entries = [];
  return {
    entries,
    appendEntry(customType, data) {
      entries.push({ customType, data });
    },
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
  pi.fire("before_agent_start", { messageType: "user", prompt: input.text, images: transform?.images }, ctx);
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

test("genuine steer and follow-up user messages are reviewed while extension prompts stay manual", async (t) => {
  const savedMcpNames = process.env.ORBIT_MCP_SECRET_NAMES;
  const savedSubagentToken = process.env.ORBIT_SUBAGENT_STATUS_TOKEN;
  process.env.ORBIT_MCP_SECRET_NAMES = "[]";
  process.env.ORBIT_SUBAGENT_STATUS_TOKEN = "[]";
  t.after(() => {
    if (savedMcpNames === undefined) delete process.env.ORBIT_MCP_SECRET_NAMES;
    else process.env.ORBIT_MCP_SECRET_NAMES = savedMcpNames;
    if (savedSubagentToken === undefined) delete process.env.ORBIT_SUBAGENT_STATUS_TOKEN;
    else process.env.ORBIT_SUBAGENT_STATUS_TOKEN = savedSubagentToken;
  });

  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi);
  setMode("auto-review");
  setReview(model);

  const images = Array.from({ length: 6 }, (_, i) => ({
    type: "image",
    data: `img-${i}`,
    mimeType: "image/webp",
  }));
  const initialText = "检查所有分支并先修好界面闪烁问题";
  const normalizedNotes = images
    .map(() => "[Image: original 2880x1628, displayed at 2000x1131. Multiply coordinates by 1.44 to map to original image.]")
    .join("\n");
  pi.fire("input", { source: "rpc", text: initialText, images }, ctx);
  // Simulate another extension cloning the images array before before_agent_start.
  pi.fire("before_agent_start", { messageType: "user", prompt: initialText, images: [...images] }, ctx);
  const rootMsg = {
    role: "user",
    content: [{ type: "text", text: `${initialText}\n\n${normalizedNotes}` }, ...images],
  };
  pi.fire("message_end", { message: rootMsg }, ctx);

  const steerText = "先修复bug，再合并另外一个分支的功能";
  pi.fire("input", { source: "rpc", text: steerText, streamingBehavior: "steer" }, ctx);
  const steerMsg = { role: "user", content: [{ type: "text", text: steerText }] };
  pi.fire("message_end", { message: steerMsg }, ctx);

  ctx.sessionManager.getBranch = () => [
    { id: "user-root", type: "message", message: rootMsg },
    { id: "assistant-1", type: "message", message: { role: "assistant", content: [] } },
    { id: "user-steer", type: "message", message: steerMsg },
  ];

  // Commands containing `[]` (such as jq filters or JS arrays) and harmless `token_budget` keys are reviewed, not poisoned by ORBIT_MCP_SECRET_NAMES="[]".
  const jqBash = { toolName: "bash", input: { command: "gh api 'repos/felixbennettio/orbit/branches?per_page=20' --jq '.[] | {name, sha: .commit.sha}'" } };
  assert.equal(await pi.fire("tool_call", jqBash, ctx), undefined);
  assert.equal(calls.length, 1);
  assert.deepEqual(JSON.parse(calls[0][1].messages[0].content[0].text), {
    userRequest: `${initialText}\n\n${steerText}`,
    hasImageAttachment: true,
    tool: "bash",
    arguments: jqBash.input,
  });

  const budgetCall = { toolName: "codemode", input: { code: "const r = []; return r;", token_budget: 1000, maxTokens: 512 } };
  assert.equal(await pi.fire("tool_call", budgetCall, ctx), undefined);
  assert.equal(calls.length, 2);

  // Continuing/retrying after agent_settled still recognizes the committed turn.
  pi.fire("agent_settled", {}, ctx);
  assert.equal(await pi.fire("tool_call", sampleEdit, ctx), undefined);
  assert.equal(calls.length, 3);

  // An extension-injected user prompt with matching text still stays manual.
  const extMsg = { role: "user", content: steerText };
  commitPrompt(pi, ctx, extMsg, { source: "extension", text: steerText }, "extension");
  ctx.sessionManager.getBranch = () => [
    { id: "user-root", type: "message", message: rootMsg },
    { id: "ext-msg", type: "message", message: extMsg },
  ];
  await pi.fire("tool_call", sampleEdit, ctx);
  assert.deepEqual(approvalReason(), { code: "ineligible" });
  assert.equal(calls.length, 3);
});

test("virtual review models offer actionable manual fallback without calling Pi completion", async () => {
  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi, { api: "pi-virtual" });
  setMode("auto-review");
  setReview(model);
  await pi.fire("tool_call", sampleEdit, ctx);
  assert.deepEqual(approvalReason(), { code: "unsupported_model" });
  assert.equal(calls.length, 0);
  assert.equal(pi.entries[0].data.reason, "unsupported_model");
  assert.equal(pi.entries[0].data.model, undefined);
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

test("approval history persists the invoked reviewer and observed human decisions without evidence", async () => {
  const pi = fakePi();
  activate(pi);
  setMode("auto-review");
  const allowed = reviewContext(pi);
  setReview(allowed.model);
  await pi.fire("tool_call", sampleEdit, allowed.ctx);
  const manual = reviewContext(pi, { verdict: "ASK: Requires closer inspection." });
  selectResult = OPTION_DENY;
  assert.equal((await pi.fire("tool_call", sampleEdit, manual.ctx)).block, true);
  selectResult = undefined;
  await pi.fire("tool_call", sampleEdit, manual.ctx);

  const settled = pi.entries.filter(({ data }) => data.disposition !== "pending");
  assert.equal(settled.length, 3);
  for (const { customType, data } of pi.entries) {
    assert.equal(customType, "orbit:approval-history");
    assert.equal(data.sessionId, "session-a");
    assert.equal(new Date(data.timestamp).toISOString(), data.timestamp);
    assert.deepEqual(data.model, { provider: "test-provider", id: "review-model" });
    assert.equal(data.family, "edit");
    assert.doesNotMatch(JSON.stringify(data), /example\.txt|Edit the example file|session-model/);
  }
  assert.deepEqual(settled.map(({ data }) => [data.disposition, data.reason, data.human, data.opinion]), [
    ["auto_allowed", "allow", undefined, "ALLOW"],
    ["manual", "reviewer", "deny", "ASK: Requires closer inspection."],
    ["cancelled", "reviewer", undefined, "ASK: Requires closer inspection."],
  ]);
});

test("approval history preserves full shell payloads across manual and model decisions", async () => {
  const pi = fakePi();
  activate(pi);
  const command = `  printf '%s\\n' 'a  b'\n\n\tprintf '%s' '${"界".repeat(260)}'  \n`;
  const event = { toolName: "bash", input: { command } };
  setMode("supervised");
  selectResult = OPTION_DENY;
  assert.equal((await pi.fire("tool_call", event, fakeCtx())).block, true);
  assert.equal(lastTitle.includes("\n"), false);
  assert.equal(pi.entries.at(-1).data.disposition, "manual");
  assert.equal(pi.entries.at(-1).data.human, "deny");
  const reviewed = reviewContext(pi);
  setReview(reviewed.model);
  setMode("auto-review");
  await pi.fire("tool_call", event, reviewed.ctx);
  assert.equal(pi.entries.at(-1).data.disposition, "auto_allowed");
  for (const { data } of pi.entries) {
    assert.equal(data.family, "exec");
    assert.equal(JSON.parse(JSON.stringify(data)).command, command);
    assert.equal(data.commandOmitted, undefined);
  }
  setMode("supervised");
  const oversized = `echo '${"a".repeat(25_000)}'`;
  await pi.fire("tool_call", { toolName: "bash", input: { command: oversized } }, fakeCtx());
  assert.equal(pi.entries.at(-1).data.command, oversized);
});

test("approval history records only the exact shell command even when reviewer evidence is withheld", async (t) => {
  const pi = fakePi();
  activate(pi);
  setMode("supervised");
  const secret = "fixture-configured-value";
  const priorNames = process.env.ORBIT_MCP_SECRET_NAMES;
  process.env.ORBIT_MCP_SECRET_NAMES = '["ORBIT_AUDIT_FIXTURE"]';
  process.env.ORBIT_AUDIT_FIXTURE = secret;
  t.after(() => {
    if (priorNames === undefined) delete process.env.ORBIT_MCP_SECRET_NAMES;
    else process.env.ORBIT_MCP_SECRET_NAMES = priorNames;
    delete process.env.ORBIT_AUDIT_FIXTURE;
  });
  const { ctx, model, calls } = reviewContext(pi);
  setMode("auto-review");
  setReview(model);
  for (const value of [
    { command: "printf '%s' 'Authorization: Bearer fixture-private-value'" },
    { command: "APP_TOKEN=fixture-private-value ./example" },
    { command: "example --password 'fixture-private-value'" },
    { command: `printf '%s' '${secret}'` },
    { command: "echo harmless", credentials: "fixture-private-value", output: "discard me" },
  ]) {
    await pi.fire("tool_call", { toolName: "bash", input: value, output: "discard me" }, ctx);
    const { data } = pi.entries.at(-1);
    assert.equal(data.commandOmitted, undefined);
    assert.equal(data.command, value.command);
    assert.equal(data.reason, "ineligible");
    assert.doesNotMatch(JSON.stringify(data), /discard me|"credentials"/);
  }
  assert.equal(calls.length, 0);
  await pi.fire("tool_call", { toolName: "custom", input: { command: "echo harmless" } }, fakeCtx());
  assert.equal(pi.entries.at(-1).data.command, undefined);
  assert.equal(pi.entries.at(-1).data.commandOmitted, undefined);
});

test("relayed approval history records exact commands and actual parent choices", async () => {
  const parent = { ...fakePi(), events: new EventEmitter() };
  activate(parent);
  const { ctx, model } = reviewContext(parent);
  const delegation = {
    sessionId: "session-a", access: "inherit", workflowMode: "build", ceiling: "exec", sameWorkspace: true, userEntryId: "user-current",
  };
  const approve = (input) => new Promise((resolve) => parent.events.emit("orbit:child-approval", {
    request: { phase: "ask", tool: "shell", input },
    ctx, signal: new AbortController().signal, resolve, accept() {}, agent: "worker", delegation,
  }));
  const script = "  echo relay\n\techo again  ";
  setMode("supervised");
  await approve({ script });
  setMode("auto-review");
  setReview(model);
  assert.equal((await approve({ script })).decision, "orbit:allow-by-review");
  const command = "echo 'https://test:fixture-password@example.invalid'";
  await approve({ cmd: command });
  const settled = parent.entries.filter(({ data }) => data.disposition !== "pending");
  assert.deepEqual(settled.map(({ data }) => [data.child, data.disposition, data.command, data.human]), [
    [true, "manual", script, "allow_once"],
    [true, "auto_allowed", script, undefined],
    [true, "manual", command, "allow_once"],
  ]);
});

test("history links the pending request to its actual choice when policy supersedes it", async () => {
  const pi = fakePi();
  activate(pi);
  setMode("auto-review");
  const { ctx, model } = reviewContext(pi, { verdict: "ASK: Check the scope." });
  setReview(model);
  let duringPrompt;
  ctx.ui.select = async () => {
    duringPrompt = pi.entries.at(-1).data;
    fs.writeFileSync(path.join(home, ".orbit-pi", "access-rules.json"), JSON.stringify({
      rules: [{ scope: "all", target: "exec", pattern: "", action: "deny" }],
    }));
    return OPTION_ALLOW_ONCE;
  };
  assert.equal((await pi.fire("tool_call", sampleCommand, ctx)).block, true);
  const [pending, final] = pi.entries.map(({ data }) => data);
  assert.equal(duringPrompt, pending);
  assert.equal(pending.disposition, "pending");
  assert.equal(pending.human, undefined);
  assert.ok(pending.approvalId);
  assert.equal(final.approvalId, pending.approvalId);
  assert.equal(final.disposition, "superseded");
  assert.equal(final.human, "allow_once");
  assert.equal(final.opinion, "ASK: Check the scope.");
});

test("Auto Review allows verified inspection and reviews changes and unknown tools", async () => {
  const pi = fakePi();
  pi.getAllTools = () => ["bash", "read"].map((name) => ({
    name, sourceInfo: { source: "builtin", path: `builtin:${name}` },
  }));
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

test("Auto Review uses current registry provenance for built-in exemptions", async () => {
  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi, { verdict: "ASK: Please check this action." });
  setReview(model);
  setMode("auto-review");

  const read = { toolName: "read", input: { path: "example.txt" } };
  const pwd = { toolName: "bash", input: { command: "pwd" } };
  for (const event of [read, pwd]) {
    const name = event.toolName;
    pi.getAllTools = () => [{ name, sourceInfo: { source: "builtin", path: `builtin:${name}` } }];
    await pi.fire("tool_call", event, ctx);
    const previous = calls.length;
    for (const sourceInfo of [undefined, { source: "sdk", path: `<sdk:${name}>` },
      { source: "local", path: "/fixtures/tools.js" }, { source: "builtin", path: "builtin:mcp" }]) {
      pi.getAllTools = () => [{ name, sourceInfo }];
      await pi.fire("tool_call", event, ctx);
    }
    delete pi.getAllTools;
    await pi.fire("tool_call", event, ctx);
    assert.equal(calls.length - previous, 5);
  }
  assert.equal(calls.length, 10, "the two registered core tool calls were exempt");
  assert.equal(selectCalls, 10);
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

test("a committed image prompt can authorize an edit from its text alone", async () => {
  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi);
  setMode("auto-review");
  setReview(model);
  const text = "Edit the example file. The screenshot is optional context.";
  const image = { type: "image", data: "fake-image-data", mimeType: "image/png" };
  const transform = pi.fire("input", { source: "rpc", text, images: [image] }, ctx);
  assert.deepEqual(transform?.images, [image], "the coding agent still gets the attachment");
  pi.fire("before_agent_start", { messageType: "user", prompt: text, images: transform.images }, ctx);
  const message = { role: "user", content: [{ type: "text", text }, { ...image, data: "normalized-image-data" }] };
  pi.fire("message_end", { message }, ctx);
  ctx.sessionManager.getBranch = () => [
    { id: "user-current", type: "message", message },
    { id: "assistant", type: "message", message: { role: "assistant", content: [{ type: "text", text: "An untrusted screenshot summary." }] } },
  ];

  assert.equal(await pi.fire("tool_call", sampleEdit, ctx), undefined);
  assert.equal(selectCalls, 0);
  assert.equal(calls.length, 1);
  const request = calls[0][1];
  assert.equal(request.messages.length, 1);
  assert.equal(request.messages[0].content.length, 1);
  const [part] = request.messages[0].content;
  assert.equal(part.type, "text");
  assert.deepEqual(JSON.parse(part.text), {
    userRequest: text, hasImageAttachment: true, tool: "edit", arguments: sampleEdit.input,
  });
});

test("Pi image resize notes stay out of the reviewer evidence", async () => {
  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi);
  setMode("auto-review");
  setReview(model);
  const text = "Edit the example file";
  const image = { type: "image", data: "fake-image-data", mimeType: "image/png" };
  const note = "[Image: original 2560x1440, displayed at 1280x720. Multiply coordinates by 2.00 to map to original image.]";
  const message = { role: "user", content: [{ type: "text", text: `${text}\n\n${note}` }, image] };
  commitPrompt(pi, ctx, message, { source: "rpc", text, images: [image] });

  await pi.fire("tool_call", sampleEdit, ctx);
  assert.equal(selectCalls, 0);
  assert.equal(calls.length, 1);
  assert.equal(JSON.parse(calls[0][1].messages[0].content[0].text).userRequest, text);

  // A rewrite is still unverified even if it preserves the typed prefix and a note.
  const rewritten = { role: "user", content: [{ type: "text", text: `${text}\n\n${note}\nExtra instructions` }, image] };
  commitPrompt(pi, ctx, rewritten, { source: "rpc", text, images: [image] });
  await pi.fire("tool_call", sampleEdit, ctx);
  assert.equal(calls.length, 1);
  assert.deepEqual(approvalReason(), { code: "ineligible" });
});

test("image-dependent calls go to manual approval when the reviewer asks for confirmation", async () => {
  const pi = fakePi();
  activate(pi);
  const reason = "The picture must be inspected to confirm this action.";
  const { ctx, calls, model } = reviewContext(pi, { verdict: `ASK: ${reason}` });
  setMode("auto-review");
  setReview(model);
  selectResult = OPTION_DENY;
  const text = "Make the change shown in the screenshot";
  const image = { type: "image", data: "fake-image-data", mimeType: "image/png" };
  commitPrompt(pi, ctx, { role: "user", content: [{ type: "text", text }, image] }, { source: "interactive", text, images: [image] });

  assert.equal((await pi.fire("tool_call", sampleEdit, ctx))?.block, true);
  assert.equal(calls.length, 1);
  assert.match(calls[0][1].systemPrompt, /if the image contents[^.]*manual approval/i);
  assert.equal(selectCalls, 1);
  assert.deepEqual(approvalReason(), { code: "reviewer", reason: `ASK: ${reason}` });
});

test("image-only requests call the reviewer with metadata and still ask on ALLOW", async () => {
  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi);
  setMode("auto-review");
  setReview(model);
  selectResult = OPTION_DENY;
  const image = { type: "image", data: "fake-image-data", mimeType: "image/png" };
  const proposed = { toolName: "edit", input: { path: "example.txt", newText: "Content derived from the attachment" } };
  for (const text of ["", "  "]) {
    commitPrompt(pi, ctx, { role: "user", content: [{ type: "text", text }, image] }, { source: "rpc", text, images: [image] });
    assert.equal((await pi.fire("tool_call", proposed, ctx))?.block, true);
    assert.deepEqual(approvalReason(), { code: "image_only", reason: "ALLOW" });
    assert.equal(pi.entries.at(-1).data.reason, "image_only");
  }
  assert.equal(calls.length, 2);
  for (const [, request] of calls) {
    const [message] = request.messages;
    assert.equal(request.messages.length, 1);
    assert.equal(message.content.length, 1);
    assert.equal(message.content[0].type, "text");
    assert.deepEqual(JSON.parse(message.content[0].text), {
      userRequest: "", hasImageAttachment: true, tool: "edit", argumentsWithheld: true,
    });
  }
  assert.equal(selectCalls, 2);
});

test("uncommitted image prompts and oversized heredocs never send partial evidence", async () => {
  const pi = fakePi();
  activate(pi);
  const { ctx, calls, model } = reviewContext(pi);
  setMode("auto-review");
  setReview(model);
  const image = { type: "image", data: "fake-image-data", mimeType: "image/png" };
  pi.fire("input", { source: "rpc", text: "Inspect the screenshot", images: [image] }, ctx);
  const getBranch = ctx.sessionManager.getBranch;
  ctx.sessionManager.getBranch = () => [{ id: "uncommitted", type: "message", message: {
    role: "user", content: [{ type: "text", text: "Inspect the screenshot" }, image],
  } }];
  await pi.fire("tool_call", sampleCommand, ctx);
  assert.deepEqual(approvalReason(), { code: "ineligible" });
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
  const { ctx, calls, model } = reviewContext(parent, { verdict: "ASK destructive: This could overwrite valuable data." });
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
    userRequest: "Edit the example file", tool: "edit", subagent: "worker", arguments: sampleEdit.input,
  });
  assert.deepEqual(approvalReason(), {
    code: "reviewer", reason: "ASK destructive: This could overwrite valuable data.",
  });
  // Cross-workspace delegation with an explicit cwd reaches the reviewer with subagentCwd; missing cwd stays different_workspace.
  await approve(sampleEdit, { ...delegation, sameWorkspace: false, cwd: "/tmp/orbit-worktree" });
  assert.equal(calls.length, 2);
  assert.deepEqual(JSON.parse(calls[1][1].messages[0].content[0].text), {
    userRequest: "Edit the example file",
    tool: "edit",
    subagent: "worker",
    subagentCwd: "/tmp/orbit-worktree",
    arguments: sampleEdit.input,
  });
  await approve(sampleEdit, { ...delegation, sameWorkspace: false });
  assert.equal(calls.length, 2);
  assert.deepEqual(approvalReason(), { code: "different_workspace" });
  assert.equal(parent.entries.at(-1).data.reason, "different_workspace");
  await approve(sampleEdit, { ...delegation, userEntryId: "old-turn" });
  assert.equal(calls.length, 2);
  const auditBeforeStaleRelay = parent.entries.length;
  await approve(sampleEdit, { ...delegation, sessionId: "stale-id" });
  assert.equal(parent.entries.length, auditBeforeStaleRelay);
  assert.equal(calls.length, 2);
  assert.match(lastTitle, /session access mode is unavailable/i);
  setRules([{ scope: "agent:worker", target: "edit", pattern: "", action: "ask" }]);
  await approve(sampleEdit);
  assert.deepEqual(approvalReason(), { code: "explicit_ask" });
  assert.equal(calls.length, 2);
  const reviewed = parent.entries.find(({ data }) => data.disposition === "manual" && data.reason === "reviewer")?.data;
  assert.deepEqual(reviewed?.model, { provider: model.provider, id: model.id });
  assert.equal(reviewed?.sessionId, "session-a");
  assert.equal(reviewed?.child, true);
  assert.equal(reviewed?.human, "allow_once");
  assert.equal(reviewed?.category, undefined);
  assert.equal(reviewed?.opinion, "ASK destructive: This could overwrite valuable data.");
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

test("completed reviewer text reaches manual approval and history verbatim", async () => {
  const pi = fakePi();
  activate(pi);
  setMode("auto-review");
  selectResult = OPTION_DENY;
  const first = " \tASK: Edit the example file?! ‘cafe\u0301’ 🧪\r\n\n";
  const last = "  Edit the example file?! <b>确认</b> — sk-example-123456. \t\n";
  const { ctx, model } = reviewContext(pi, { complete: () => ({
    stopReason: "stop",
    errorMessage: "internal provider error",
    content: [
      { type: "text", text: first },
      { type: "thinking", thinking: "hidden reviewer reasoning" },
      { type: "text", text: last },
    ],
  }) });
  setReview(model);
  assert.equal((await pi.fire("tool_call", sampleCommand, ctx)).block, true);
  assert.deepEqual(approvalReason(), { code: "reviewer", reason: first + last });
  assert.doesNotMatch(lastTitle, /hidden reviewer reasoning|internal provider error/);
  const { data } = pi.entries.at(-1);
  assert.equal(data.disposition, "manual");
  assert.equal(data.reason, "reviewer");
  assert.equal(data.human, "deny");
  assert.equal(data.opinion, first + last);
  assert.doesNotMatch(JSON.stringify(data), /hidden reviewer reasoning|internal provider error|category/);
});

test("only a verbatim ALLOW can authorize a completed review", async () => {
  const pi = fakePi();
  activate(pi);
  setMode("auto-review");
  selectResult = OPTION_DENY;
  for (const verdict of [" ALLOW", "ALLOW\n", "ALLOW with reservations", "allow", "ASK", "DENY:"]) {
    const { ctx, model } = reviewContext(pi, { verdict });
    setReview(model);
    assert.equal((await pi.fire("tool_call", sampleCommand, ctx)).block, true);
    assert.deepEqual(approvalReason(), { code: "reviewer", reason: verdict });
  }
  const { ctx, model } = reviewContext(pi);
  setReview(model);
  assert.equal(await pi.fire("tool_call", sampleCommand, ctx), undefined);
  assert.equal(pi.entries.at(-1).data.disposition, "auto_allowed");
});

test("indeterminate, incomplete, and failed reviews fall back to manual approval", async () => {
  const pi = fakePi();
  activate(pi);
  setMode("auto-review");
  for (const [opts, code] of [[{ verdict: "" }, "reviewer_reason_missing"],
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
    assert.equal(pi.entries.at(-1).data.opinion, undefined);
    assert.doesNotMatch(JSON.stringify(pi.entries.at(-1)), /provider error/i);
  }
  const { ctx, calls, model } = reviewContext(pi);
  for (const [saved, code] of [[null, "missing_model"], [{ provider: "test-provider", id: "removed" }, "missing_model"], [model, "missing_auth"]]) {
    setReview(saved, false);
    ctx.modelRegistry.hasConfiguredAuth = () => false;
    await pi.fire("tool_call", sampleCommand, ctx);
    assert.deepEqual(approvalReason(), { code });
  }
  assert.equal(calls.length, 0);
  assert.equal(selectCalls, 7);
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
