#!/usr/bin/env node
/**
 * Behaviour tests for the Orbit auto-title extension entry.
 *
 * Run: node --test contrib/orbit-title-extension/index.test.mjs
 *
 * Drives the extension the way pi does — `activate(pi)`, then an
 * `agent_settled` event — with a fake `pi`/`ctx` and a temp HOME holding the
 * same `~/.orbit-pi/auto-title.json` Orbit writes, asserting exactly which
 * model is asked and which title reaches `pi.setSessionName`.
 */

import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test, { beforeEach } from "node:test";

import activate, { pendingTitle } from "./index.js";

let home;

beforeEach(() => {
  home = fs.mkdtempSync(path.join(os.tmpdir(), "orbit-title-entry-"));
  fs.mkdirSync(path.join(home, ".orbit-pi"), { recursive: true });
  process.env.HOME = home;
});

function setConfig(config) {
  fs.writeFileSync(path.join(home, ".orbit-pi", "auto-title.json"), JSON.stringify(config));
}

function fakePi({ name = "", entries = [], sessionId = "session-1" } = {}) {
  const handlers = new Map();
  const commands = new Map();
  const state = { name, set: [] };
  const history = {
    branch: exchange(),
    getSessionId: () => sessionId,
    getBranch: () => history.branch,
    getEntries: () => [...history.branch, ...entries],
  };
  function append(entry) {
    entries.push({ id: `metadata-${entries.length}`, ...entry });
  }
  if (name && entries.length === 0) append({ type: "session_info", name });
  function attachSession(ctx) {
    ctx.sessionManager.getSessionId ??= history.getSessionId;
    ctx.sessionManager.getEntries ??= () => [...ctx.sessionManager.getBranch(), ...entries];
  }
  return {
    state,
    history,
    entries,
    commands,
    on(event, handler) {
      handlers.set(event, handler);
    },
    registerCommand(name, options) {
      commands.set(name, { ...options, handler: (args, ctx) => {
        attachSession(ctx);
        return options.handler(args, ctx);
      } });
    },
    fire(event, payload, ctx) {
      attachSession(ctx);
      const handler = handlers.get(event);
      assert.ok(handler, `no handler for ${event}`);
      return handler(payload, ctx);
    },
    getSessionName() {
      return state.name;
    },
    setSessionName(title) {
      state.name = title;
      state.set.push(title);
      append({ type: "session_info", name: title });
    },
    appendEntry(customType, data) {
      append({ type: "custom", customType, data });
    },
  };
}

function exchange(id = "initial", user = "fix the redirect loop on login") {
  return [
    { type: "message", id: `${id}-user`, message: { role: "user", content: user } },
    {
      type: "message",
      id: `${id}-assistant`,
      message: { role: "assistant", content: [{ type: "text", text: "I traced it to the oauth callback." }] },
    },
  ];
}

function fakeCtx({ title = "Fix login redirect", model = { provider: "active", id: "session-model" } } = {}) {
  const calls = [];
  return {
    calls,
    model,
    signal: undefined,
    sessionManager: { getBranch: () => exchange() },
    modelRegistry: {
      find: () => undefined,
      hasConfiguredAuth: () => true,
      complete: async (chosen, request, options) => {
        calls.push({ chosen, request, options });
        return { content: [{ type: "text", text: `"${title}"` }] };
      },
    },
  };
}

test("titles the session from the first exchange with the active model", async () => {
  setConfig({ enabled: true, model: null });
  const pi = fakePi();
  activate(pi);
  const ctx = fakeCtx();
  await pi.fire("agent_settled", {}, ctx);
  await pendingTitle();

  assert.deepEqual(pi.state.set, ["Fix login redirect"]);
  assert.equal(ctx.calls.length, 1);
  assert.deepEqual(ctx.calls[0].chosen, { provider: "active", id: "session-model" });
  assert.match(ctx.calls[0].request.messages[0].content[0].text, /fix the redirect loop on login/);
  // The budget has to cover a reasoning model's thinking, or the answer is
  // starved and no title is ever produced.
  assert.ok(ctx.calls[0].options.maxTokens >= 256);
});

test("uses the configured model when the setting names one", async () => {
  setConfig({ enabled: true, model: { provider: "ollama", id: "glm-5.3" } });
  const pi = fakePi();
  activate(pi);
  const chosen = { provider: "ollama", id: "glm-5.3" };
  const ctx = fakeCtx();
  ctx.modelRegistry.find = (provider, id) =>
    provider === "ollama" && id === "glm-5.3" ? chosen : undefined;
  await pi.fire("agent_settled", {}, ctx);
  await pendingTitle();

  assert.equal(ctx.calls[0].chosen, chosen);
  assert.equal(pi.state.name, "Fix login redirect");
});

test("does nothing when the setting is disabled", async () => {
  setConfig({ enabled: false });
  const pi = fakePi();
  activate(pi);
  const ctx = fakeCtx();
  await pi.fire("agent_settled", {}, ctx);
  await pendingTitle();

  assert.equal(ctx.calls.length, 0);
  assert.deepEqual(pi.state.set, []);
});

test("turning off automatic titling discards an in-flight reply", async () => {
  const pi = fakePi();
  activate(pi);
  const ctx = fakeCtx();
  let resolveTitle;
  ctx.modelRegistry.complete = (_model, _request, _options) => new Promise((resolve) => {
    resolveTitle = resolve;
  });
  pi.fire("agent_settled", {}, ctx);
  assert.ok(resolveTitle, "on by default, even without a config file");

  setConfig({ enabled: false, revision: "disabled" });
  resolveTitle({ content: [{ type: "text", text: "Stale title" }] });
  await pendingTitle();
  assert.deepEqual(pi.state.set, []);

  setConfig({ enabled: true, revision: "enabled-again" });
  const next = fakeCtx();
  pi.fire("agent_settled", {}, next);
  await pendingTitle();
  assert.deepEqual(pi.state.set, ["Fix login redirect"]);
});

test("turning automatic titling back on does not revive a previous reply", async () => {
  setConfig({ enabled: true, revision: "initial" });
  const pi = fakePi();
  activate(pi);
  const ctx = fakeCtx();
  let resolveTitle;
  ctx.modelRegistry.complete = () => new Promise((resolve) => {
    resolveTitle = resolve;
  });
  pi.fire("agent_settled", {}, ctx);
  assert.ok(resolveTitle, "the first request is in flight");

  setConfig({ enabled: false, revision: "disabled" });
  setConfig({ enabled: true, revision: "enabled-again" });
  resolveTitle({ content: [{ type: "text", text: "Stale title" }] });
  await pendingTitle();
  assert.deepEqual(pi.state.set, []);
});

test("never clobbers a name that is already set", async () => {
  setConfig({ enabled: true, model: null });
  const pi = fakePi({ name: "Manual title" });
  activate(pi);
  const ctx = fakeCtx();
  await pi.fire("agent_settled", {}, ctx);
  await pendingTitle();

  assert.equal(ctx.calls.length, 0, "an already-named session is left alone");
  assert.deepEqual(pi.state.set, []);
});

test("titles a first turn that called tools (several assistant messages)", async () => {
  setConfig({ enabled: true, model: null });
  const pi = fakePi();
  activate(pi);
  const ctx = fakeCtx();
  // A real tool-using turn streams toolCall-only assistants before the final
  // text reply; with one user prompt the session is still fresh and titleable.
  ctx.sessionManager.getBranch = () => [
    { type: "message", message: { role: "user", content: "fix the redirect loop on login" } },
    { type: "message", message: { role: "assistant", content: [{ type: "toolCall", name: "read" }] } },
    { type: "message", message: { role: "toolResult", content: [{ type: "text", text: "…" }] } },
    {
      type: "message",
      message: { role: "assistant", content: [{ type: "text", text: "I traced it to the oauth callback." }] },
    },
  ];
  await pi.fire("agent_settled", {}, ctx);
  await pendingTitle();

  assert.deepEqual(pi.state.set, ["Fix login redirect"]);
  assert.equal(ctx.calls.length, 1);
  assert.match(ctx.calls[0].request.messages[0].content[0].text, /I traced it to the oauth callback/);
});

test("titles from a reply that leads with a thinking block", async () => {
  setConfig({ enabled: true, model: null });
  const pi = fakePi();
  activate(pi);
  const ctx = fakeCtx();
  // Reasoning models emit a `thinking` block before the text answer; the
  // title comes from the text, never the thinking.
  ctx.modelRegistry.complete = async (chosen, request, options) => {
    ctx.calls.push({ chosen, request, options });
    return {
      content: [
        { type: "thinking", thinking: "The user wants a short title…" },
        { type: "text", text: '"Fix login redirect"' },
      ],
    };
  };
  await pi.fire("agent_settled", {}, ctx);
  await pendingTitle();

  assert.deepEqual(pi.state.set, ["Fix login redirect"]);
});

test("does not retry the first exchange after a title ask that produced no text", async () => {
  setConfig({ enabled: true, model: null });
  const pi = fakePi();
  activate(pi);
  pi.history.branch.push(...exchange("earlier-follow-up", "Check the redirect in another browser"));
  const ctx = fakeCtx();
  // A clean completion with no text (the whole budget went to thinking) is
  // deterministic: asking again would only repeat the empty reply.
  ctx.modelRegistry.complete = async (chosen, request, options) => {
    ctx.calls.push({ chosen, request, options });
    return { content: [{ type: "thinking", thinking: "…" }] };
  };
  await settle(pi, ctx);
  await settle(pi, ctx);
  assert.equal(ctx.calls.length, 1);
  assert.equal(pi.entries.at(-1).data.cursor, "initial-assistant");

  pi.history.branch.push(...exchange("follow-up", "Add regression tests for the redirect loop"));
  await settle(pi, ctx);
  assert.equal(ctx.calls.length, 1, "the follow-up does not change the first exchange");
  assert.deepEqual(pi.state.set, []);

  assert.equal((await settle(reopen(pi))).calls.length, 0, "the first exchange stays checkpointed on reopen");
});

test("recognizes an older empty title checkpoint recorded at the branch tail", async () => {
  const pi = fakePi({ entries: [{
    type: "custom", customType: "orbit:auto-title",
    data: { sessionId: "session-1", nameId: null, cursor: "old-tail-assistant" },
  }] });
  pi.history.branch.push(...exchange("old-tail"), ...exchange("follow-up"));
  activate(pi);

  assert.equal((await settle(pi)).calls.length, 0);
});

test("the /generate-title command re-titles an already-named session", async () => {
  // Manual titling is an explicit request: it works even when the automatic
  // setting is off and even when the session already carries a name.
  setConfig({ enabled: false });
  const pi = fakePi({ name: "Old title" });
  activate(pi);
  const ctx = fakeCtx();
  const command = pi.commands.get("generate-title");
  assert.ok(command, "generate-title is registered");

  await command.handler("", ctx);

  assert.deepEqual(pi.state.set, ["Fix login redirect"]);
  assert.equal(ctx.calls.length, 1);
});

for (const stopReason of ["error", "aborted"]) {
  test(`Generate title uses the latest successful exchange after a turn ends with ${stopReason}`, async () => {
    const pi = fakePi();
    activate(pi);
    await settle(pi);
    const [failedUser, failedAssistant] = exchange("failed", "Failed task should stay out of the prompt");
    failedAssistant.message.stopReason = stopReason;
    pi.history.branch.push(...exchange("pivot", PIVOT), failedUser, {
      type: "message", id: "preamble", message: {
        role: "assistant", stopReason: "toolUse", content: "Preamble should stay out of the prompt",
      },
    }, failedAssistant);
    assert.equal((await settle(pi)).calls.length, 0, "automatic refresh waits for a successful latest turn");

    const ctx = fakeCtx({ title: "Plan billing migration" });
    ctx.sessionManager = pi.history;
    await pi.commands.get("generate-title").handler("", ctx);

    assert.equal(pi.state.name, "Plan billing migration");
    assert.equal(ctx.calls.length, 1);
    const prompt = ctx.calls[0].request.messages[0].content[0].text;
    assert.match(prompt, /Design the database migration/);
    assert.doesNotMatch(prompt, /Failed task|Preamble/);
  });
}

test("the /generate-title command titles a resumed session", async () => {
  setConfig({ enabled: true, model: null });
  const pi = fakePi();
  activate(pi);
  const ctx = fakeCtx();
  // More than one user prompt means the automatic pass would skip it; a
  // manual request still describes the session from its first exchange.
  ctx.sessionManager.getBranch = () => [
    ...exchange(),
    { type: "message", message: { role: "user", content: "again" } },
    { type: "message", message: { role: "assistant", content: [{ type: "text", text: "done" }] } },
  ];

  await pi.commands.get("generate-title").handler("", ctx);

  assert.deepEqual(pi.state.set, ["Fix login redirect"]);
});

test("titles a resumed session that carries no name", async () => {
  setConfig({ enabled: true, model: null });
  const pi = fakePi();
  activate(pi);
  const ctx = fakeCtx();
  // A session Orbit reopened from disk has several user prompts already. It is
  // untitled, so the next settle names it — "fresh vs resumed" is answered by
  // whether a name exists, not by how many prompts the branch holds.
  ctx.sessionManager.getBranch = () => [
    ...exchange(),
    { type: "message", message: { role: "user", content: "again" } },
    { type: "message", message: { role: "assistant", content: [{ type: "text", text: "done" }] } },
  ];
  await pi.fire("agent_settled", {}, ctx);
  await pendingTitle();

  assert.deepEqual(pi.state.set, ["Fix login redirect"]);
  assert.equal(ctx.calls.length, 1);
});

test("titles through a steering message queued during the first run", async () => {
  setConfig({ enabled: true, model: null });
  const pi = fakePi();
  activate(pi);
  const ctx = fakeCtx();
  // Sending a second prompt while the first turn runs used to leave the session
  // with two user prompts at settle time, which read as "resumed" and cost it
  // the title.
  ctx.sessionManager.getBranch = () => [
    { type: "message", message: { role: "user", content: "fix the redirect loop on login" } },
    { type: "message", message: { role: "assistant", content: [{ type: "text", text: "Working on it." }] } },
    { type: "message", message: { role: "user", content: "also add a test" } },
    {
      type: "message",
      message: { role: "assistant", content: [{ type: "text", text: "I traced it to the oauth callback." }] },
    },
  ];
  await pi.fire("agent_settled", {}, ctx);
  await pendingTitle();

  assert.deepEqual(pi.state.set, ["Fix login redirect"]);
});

test("a settle with no reply to describe does not write the session off", async () => {
  setConfig({ enabled: true, model: null });
  const pi = fakePi();
  activate(pi);
  const ctx = fakeCtx();
  // A first settle that lands before the assistant produced text (an aborted or
  // tool-only turn) has nothing to describe; the next turn still titles it.
  ctx.sessionManager.getBranch = () => [
    { type: "message", message: { role: "user", content: "fix the redirect loop on login" } },
  ];
  await pi.fire("agent_settled", {}, ctx);
  await pendingTitle();
  assert.equal(ctx.calls.length, 0, "nothing to describe yet");

  ctx.sessionManager.getBranch = () => exchange();
  await pi.fire("agent_settled", {}, ctx);
  await pendingTitle();

  assert.deepEqual(pi.state.set, ["Fix login redirect"]);
  assert.equal(ctx.calls.length, 1);
});

test("a failed ask is retried on the next settle", async () => {
  setConfig({ enabled: true, model: null });
  const pi = fakePi();
  activate(pi);
  const ctx = fakeCtx();
  let attempt = 0;
  ctx.modelRegistry.complete = async (chosen, request) => {
    attempt += 1;
    if (attempt === 1) {
      throw new Error("provider hiccup");
    }
    return { content: [{ type: "text", text: '"Fix login redirect"' }] };
  };
  await pi.fire("agent_settled", {}, ctx);
  await pendingTitle();
  assert.deepEqual(pi.state.set, []);

  // The retry happens after the user's next prompt, so the branch has grown by
  // then — which is exactly the case the old "only one user prompt" rule
  // rejected, making the retry dead in practice.
  ctx.sessionManager.getBranch = () => [
    ...exchange(),
    { type: "message", message: { role: "user", content: "thanks, now add a test" } },
    { type: "message", message: { role: "assistant", content: [{ type: "text", text: "Added." }] } },
  ];
  await pi.fire("agent_settled", {}, ctx);
  await pendingTitle();
  assert.deepEqual(pi.state.set, ["Fix login redirect"]);
});

test("gives up after three transient failures", async () => {
  setConfig({ enabled: true, model: null });
  const pi = fakePi();
  activate(pi);
  const ctx = fakeCtx();
  let asked = 0;
  ctx.modelRegistry.complete = async () => {
    asked += 1;
    throw new Error("model unavailable");
  };
  for (let settle = 0; settle < 5; settle += 1) {
    await pi.fire("agent_settled", {}, ctx);
    await pendingTitle();
  }

  assert.equal(asked, 3, "bounded: a broken model is not asked every turn");
  assert.deepEqual(pi.state.set, []);
});

for (const selection of ["configured", "active"]) {
  test(`changing the ${selection} title model restores exhausted automatic retries`, async () => {
    const pi = fakePi();
    activate(pi);
    const broken = fakeCtx();
    await exhaustRetries(pi, broken);

    const model = { provider: "other", id: "working-model" };
    const working = fakeCtx({ model: selection === "active" ? model : broken.model });
    if (selection === "configured") {
      setConfig({ model });
      working.modelRegistry.find = () => model;
    }
    await settle(pi, working);

    assert.equal(working.calls.length, 1);
    assert.equal(working.calls[0].chosen, model);
    assert.equal(pi.state.name, "Fix login redirect");
  });
}

test("a successful manual title restores exhausted automatic retries", async () => {
  const pi = fakePi();
  activate(pi);
  const broken = fakeCtx();
  await exhaustRetries(pi, broken);

  await pi.commands.get("generate-title").handler("", broken);
  assert.equal((await settle(pi)).calls.length, 0, "a failed manual ask does not restore retries");

  const manual = fakeCtx();
  manual.sessionManager = pi.history;
  await pi.commands.get("generate-title").handler("", manual);
  assert.equal(pi.state.name, "Fix login redirect");
  pi.history.branch.push(...exchange("pivot", PIVOT));
  const automatic = await settle(pi, fakeCtx({ title: "Plan billing migration" }));

  assert.equal(automatic.calls.length, 1);
  assert.equal(pi.state.name, "Plan billing migration");
});

async function exhaustRetries(pi, ctx) {
  let asked = 0;
  ctx.modelRegistry.complete = async () => {
    asked += 1;
    throw new Error("model unavailable");
  };
  for (let i = 0; i < 4; i++) await settle(pi, ctx);
  assert.equal(asked, 3);
}

const PIVOT = "Design the database migration for billing invoices";

async function settle(pi, ctx = fakeCtx()) {
  ctx.sessionManager = pi.history;
  assert.equal(pi.fire("agent_settled", {}, ctx), undefined, "titling stays detached");
  await pendingTitle();
  return ctx;
}

function reopen(pi) {
  const resumed = fakePi({ name: pi.state.name, entries: pi.entries });
  resumed.history.branch = [...pi.history.branch];
  activate(resumed);
  return resumed;
}

test("reassesses a substantial topic change using only bounded recent text", async () => {
  const pi = fakePi();
  activate(pi);
  await settle(pi);
  for (let i = 0; i < 5; i++) pi.history.branch.push(...exchange(`old-${i}`, `old exchange ${i}`));
  const pivot = exchange("pivot", [{ type: "text", text: PIVOT }, { type: "image", data: "ATTACHMENT" }]);
  pi.history.branch.push(pivot[0], { type: "message", id: "tool", message: {
    role: "toolResult", content: [{ type: "text", text: "TOOL_OUTPUT" }],
  } }, pivot[1]);
  const ctx = await settle(pi, fakeCtx({ title: "Plan billing migration" }));
  assert.deepEqual(pi.state.set, ["Fix login redirect", "Plan billing migration"]);
  assert.equal(ctx.calls.length, 1);
  const prompt = ctx.calls[0].request.messages[0].content[0].text;
  assert.match(prompt, /KEEP/);
  assert.match(prompt, /Fix login redirect/);
  assert.match(prompt, /Design the database migration/);
  assert.doesNotMatch(prompt, /ATTACHMENT|TOOL_OUTPUT|old exchange 0|fix the redirect loop/);
});

test("KEEP preserves the name and checkpoints the exchange across reopen", async () => {
  const pi = fakePi();
  activate(pi);
  await settle(pi);
  pi.history.branch.push(...exchange("tests", "Add regression tests for the redirect loop"));
  const decision = await settle(pi, fakeCtx({ title: "KEEP" }));
  assert.equal(decision.calls.length, 1);
  assert.deepEqual(pi.state.set, ["Fix login redirect"]);

  const resumed = reopen(pi);
  assert.equal((await settle(resumed)).calls.length, 0);
  resumed.history.branch.push(...exchange("pivot", PIVOT));
  await settle(resumed, fakeCtx({ title: "Plan billing migration" }));
  assert.deepEqual(resumed.state.set, ["Plan billing migration"]);
});

test("a real same-text rename locks the title across reopen until Generate title adopts it", async () => {
  const pi = fakePi();
  activate(pi);
  await settle(pi);
  pi.setSessionName(pi.state.name);
  const resumed = reopen(pi);
  resumed.history.branch.push(...exchange("pivot", PIVOT));
  assert.equal((await settle(resumed)).calls.length, 0);

  const adoption = fakeCtx({ title: "Plan billing migration" });
  adoption.sessionManager = resumed.history;
  await resumed.commands.get("generate-title").handler("", adoption);
  assert.equal(resumed.state.name, "Plan billing migration");
  assert.equal((await settle(resumed)).calls.length, 0, "Generate title checkpoints the current conversation");
  resumed.history.branch.push(...exchange("next", "Investigate why reports render blank in Safari"));
  await settle(resumed, fakeCtx({ title: "Fix blank Safari reports" }));
  assert.deepEqual(resumed.state.set, ["Plan billing migration", "Fix blank Safari reports"]);
});

test("automatic refresh drops a reply after another turn starts", async () => {
  const pi = fakePi();
  activate(pi);
  await settle(pi);
  pi.history.branch.push(...exchange("pivot", PIVOT));
  const ctx = fakeCtx();
  ctx.sessionManager = pi.history;
  let finish;
  ctx.modelRegistry.complete = () => new Promise((resolve) => { finish = resolve; });
  pi.fire("agent_settled", {}, ctx);
  assert.ok(finish, "topic reassessment has started");
  pi.fire("agent_start", {}, ctx);
  finish({ content: [{ type: "text", text: "Stale title" }] });
  await pendingTitle();
  assert.deepEqual(pi.state.set, ["Fix login redirect"]);
});

test("Generate title drops a pending reply after a real same-text rename", async () => {
  const pi = fakePi({ name: "Manual title" });
  activate(pi);
  const ctx = fakeCtx();
  ctx.sessionManager = pi.history;
  let finish;
  ctx.modelRegistry.complete = () => new Promise((resolve) => { finish = resolve; });
  const generation = pi.commands.get("generate-title").handler("", ctx);
  pi.setSessionName("Manual title");
  finish({ content: [{ type: "text", text: "Stale title" }] });
  await generation;
  assert.deepEqual(pi.state.set, ["Manual title"]);
});

test("skips short follow-ups and repeated prompts", async () => {
  const pi = fakePi();
  activate(pi);
  await settle(pi);
  pi.history.branch.push(...exchange("short", "thanks!"));
  assert.equal((await settle(pi)).calls.length, 0);
  pi.history.branch.push(...exchange("duplicate", "Fix the redirect loop on login!"));
  assert.equal((await settle(pi)).calls.length, 0);
});
