/**
 * Orbit's subagent tool (pi extension).
 *
 * Orbit loads this file with `--extension` on every session it spawns. It
 * registers one model-callable tool, `subagent`, which delegates a scoped task
 * to a child `pi --mode json -p --no-session` process and returns only the
 * child's report plus its cost. The child burns its own context; the parent's
 * context grows by the answer, not by the reading.
 *
 * Deliberate properties, each enforced here rather than in the UI:
 *   - the child inherits the parent's guardrails (access mode, workflow mode)
 *     and its declared tool list is clamped by a derived ceiling;
 *   - a delegation that cannot succeed is refused before it spends anything;
 *   - abort and timeout kill the whole process group, never leaving a child;
 *   - nothing is reported that an event did not say.
 *
 * See `docs/plans/subagents.md` for the decisions (D-A … D-Z).
 */

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn as nodeSpawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { fileURLToPath } from "node:url";

import { buildDescription, buildPromptGuidelines, discoverAgents, loadBuiltins, userAgentDir } from "./agents.js";
import {
  HARD_CAPS,
  agentEntry,
  allowedCeiling,
  ceilingAllowed,
  effectiveCeiling,
  isExactModelId,
  loadConfig,
  modeLabel,
  readAccessMode,
  readRules,
  readWorkflowStore,
  resolveWorkflowMode,
} from "./mode.js";
import { openChildLog, pruneLogs } from "./log.js";
import { parseBundledExtensions } from "./resources.js";
import {
  BOUNDS,
  LIMITS,
  LineDecoder,
  applyEvent,
  assemblePrompt,
  buildArgv,
  buildEnv,
  emptyUsage,
  finalizeChild,
  newChildState,
  parseRecord,
  runContent,
  runDetails,
  totalUsage,
  truncate,
} from "./run.js";

/** The tool's name. Prompts and muscle memory already use it (D-C). */
export const TOOL_NAME = "subagent";

/**
 * The tool's one-line entry in the `<tools>` section of the system prompt. pi
 * shows it only while the tool is active, and without it the model is told
 * only "Additional tools may be available" — the tool was never considered
 * early enough to win against doing the work inline.
 */
export const PROMPT_SNIPPET =
  "Delegate a scoped task to a child agent with its own context window.";

/**
 * One JSON Schema for all three modes (D-I). Plain JSON Schema, not TypeBox:
 * pi validates any schema object, and `contrib/` ships no dependencies.
 */
const MODEL_PARAMETER = {
  type: "string",
  description: "Optional exact provider/model ID allowed by the selected profile. Omit to use the profile’s default model.",
};
const REQUESTED_MODEL_ENV = "ORBIT_SUBAGENT_REQUESTED_MODEL";

export const PARAMETERS = {
  type: "object",
  additionalProperties: false,
  properties: {
    agent: { type: "string", description: "Agent name for a single delegation." },
    task: { type: "string", description: "The task for the child. It sees nothing else." },
    model: MODEL_PARAMETER,
    chain: {
      type: "array",
      description: "Sequential steps; later tasks may use {previous}.",
      items: {
        type: "object",
        additionalProperties: false,
        properties: { agent: { type: "string" }, task: { type: "string" }, model: MODEL_PARAMETER },
        required: ["agent", "task"],
      },
    },
    tasks: {
      type: "array",
      description: "Independent tasks to run at once.",
      items: {
        type: "object",
        additionalProperties: false,
        properties: { agent: { type: "string" }, task: { type: "string" }, model: MODEL_PARAMETER },
        required: ["agent", "task"],
      },
    },
    cwd: { type: "string", description: "Working directory; defaults to the session's." },
  },
};

/** Children spawned per parent session in this process. */
const sessionCounts = new Map();

/**
 * This file, so an ownership check can tell our own registration from a
 * foreign one. Orbit materializes the extension at a stable path and passes
 * that path with `--extension`, so the resolved path is the identity.
 */
const SELF_PATH = (() => {
  try {
    return fileURLToPath(import.meta.url);
  } catch {
    return null;
  }
})();

/**
 * Activate the extension. `overrides` exists for tests: `spawn`, `home`,
 * `env`, `now`, `tempDir`, `piBinary`.
 */
export default function activate(pi, overrides = {}) {
  const deps = {
    spawn: overrides.spawn ?? nodeSpawn,
    now: overrides.now ?? (() => Date.now()),
    home: overrides.home ?? process.env.HOME ?? process.env.USERPROFILE,
    env: overrides.env ?? process.env,
    tempDir: overrides.tempDir ?? os.tmpdir(),
    piBinary: overrides.piBinary ?? "pi",
  };

  if (typeof pi?.registerTool !== "function") {
    return { active: false, reason: "no tool registration API" };
  }

  const expectedModel = deps.env[REQUESTED_MODEL_ENV];
  if (deps.env.ORBIT_SUBAGENT_DEPTH === String(LIMITS.depth) && expectedModel) {
    // Pi's CLI allows fuzzy and custom-ID fallback. A fresh child can also load
    // a different registry, for example if it runs in an untrusted workspace.
    pi.on("input", (_event, ctx) => {
      if (modelId(ctx.model) === expectedModel && availableModel(ctx, expectedModel)) return;
      console.error(`Requested model ${modelLabel(expectedModel)} is unavailable in the delegated Pi session.`);
      return { action: "handled" };
    });
    return { active: false, reason: "delegated child" };
  }

  let registered = null;
  /**
   * Whether the `subagent` name is ours to register (D-C). Decided once the
   * runtime is bound, so `null` until the first session starts.
   */
  let ownership = null;

  /** Build the prompt surface from the enabled agents and register on change. */
  function refreshDescription() {
    const builtins = safeBuiltins();
    const { agents } = discoverAgents({ builtins, userDir: userAgentDir(deps.home) });
    const config = loadConfig(configPath(deps));
    const enabled = agents.filter((agent) => agentEntry(config, agent.name).enabled);
    const prompt = {
      description: buildDescription(enabled.map((agent) => {
        const profile = agentEntry(config, agent.name);
        return {
          ...agent,
          allowedModels: profile.allowParentModelOverride ? profile.allowedModels : [],
        };
      })),
      promptGuidelines: buildPromptGuidelines(enabled),
    };
    const signature = JSON.stringify(prompt);
    if (signature === registered) return enabled;
    registered = signature;
    pi.registerTool({
      name: TOOL_NAME,
      label: "Subagent",
      ...prompt,
      promptSnippet: PROMPT_SNIPPET,
      parameters: PARAMETERS,
      async execute(toolCallId, params, signal, onUpdate, ctx) {
        return executeTool({ params, signal, onUpdate, ctx, pi, deps });
      },
    });
    return enabled;
  }

  // D-C is decided here rather than at load, and the tool is registered here
  // too: during load `pi.getAllTools()` is an unbound stub that throws, and
  // reading that throw as "no tools yet" made us register second, so pi exited
  // on `Tool "subagent" conflicts with …` before it served the session (issue
  // #122). At `session_start` the list is bound and every entry carries
  // `sourceInfo.path`, so a foreign owner is distinguishable from our own
  // earlier registration in this process.
  // A new session may also have different agent files, so this is where the
  // catalog is read and re-registered when it changed — the one place the
  // request prefix changes (D-S).
  pi.on?.("session_start", (_event, ctx) => {
    // Decided afresh at every `session_start` rather than cached: the answer
    // changes when the user installs or removes the extension that owns the
    // name, and a cached verdict would turn one unreadable tool list into a
    // stand-down that outlives its cause. Our own earlier registration in this
    // process is filtered out by `isSelf`, so a repeat session still decides in
    // our favour.
    ownership = decideOwnership(pi);
    if (ownership.active) {
      refreshDescription();
      // pi keeps the *first* registration for a name (`getAllRegisteredTools`
      // is first-wins), so an inert registration has to be reported, not
      // pretended.
      const winner = findTool(pi, TOOL_NAME);
      if (winner && !isSelf(winner?.sourceInfo?.path)) {
        ownership = {
          active: false,
          reason: "shadowed by an earlier registration",
          owner: winner?.sourceInfo?.path ?? null,
        };
      }
    }
    // Later session_start handlers may still register this name. Do not
    // publish a provisional active verdict as if startup had completed.
    if (ownership.active) clearStatus(deps);
    else {
      recordStatus(deps, ownership, ctx);
      announceInactive(ctx, ownership);
    }
  });

  // Unlike a timer scheduled from session_start, this hook runs after every
  // session_start handler has completed, including handlers that await I/O.
  pi.on?.("before_agent_start", (_event, ctx) => {
    const winner = findTool(pi, TOOL_NAME);
    if (winner && !isSelf(winner.sourceInfo?.path)) {
      const wasActive = ownership?.active;
      ownership = { active: false, reason: "shadowed by another registration", owner: winner.sourceInfo?.path ?? null };
      if (wasActive) announceInactive(ctx, ownership);
    }
    if (ownership) recordStatus(deps, ownership, ctx);
  });

  // `deferred`: nothing is registered yet; `session_start` decides (D-C).
  return { active: true, deferred: true };
}

/**
 * Read pi's tool list, `null` when the call throws.
 *
 * The distinction matters: an unreadable list is not an empty one, and a
 * decision taken on a guess is what produced the conflict this guards against.
 */
function readToolList(pi) {
  try {
    const all = pi?.getAllTools?.();
    return Array.isArray(all) ? all : null;
  } catch {
    return null;
  }
}

function findTool(pi, name) {
  return readToolList(pi)?.find((tool) => tool?.name === name) ?? null;
}

function isSelf(sourcePath) {
  if (!sourcePath || !SELF_PATH) return false;
  try {
    return path.resolve(sourcePath) === path.resolve(SELF_PATH);
  } catch {
    return false;
  }
}

/**
 * D-C: is the `subagent` name ours to register in this process?
 *
 * Every `reason` here is a sentence the user may read: the page shows it
 * verbatim when no owner file is known, and the toast composes it when none is.
 */
function decideOwnership(pi) {
  const all = readToolList(pi);
  if (all === null) {
    return { active: false, reason: "pi's tool list could not be read", owner: null };
  }
  const claimed = all.find((tool) => tool?.name === TOOL_NAME && !isSelf(tool?.sourceInfo?.path));
  if (claimed) {
    const owner = claimed?.sourceInfo?.path ?? null;
    return {
      active: false,
      // An extension that registers without a source file still owns the name;
      // naming a path we were never given would be a guess.
      reason: owner ? "owned by another extension" : "claimed by an extension that did not report its file",
      owner,
    };
  }
  return { active: true, reason: "available", owner: SELF_PATH };
}

/** Stand down out loud, through the one channel a session has. */
function announceInactive(ctx, ownership) {
  // Say what actually happened: blaming another extension for an unreadable
  // tool list sends the user looking for a package that is not installed.
  const message = ownership?.owner
    ? `Orbit subagents is inactive: another extension (for example pi-subagents) already provides a \`subagent\` tool (${ownership.owner}).`
    : `Orbit subagents is inactive: ${ownership?.reason ?? "the \`subagent\` tool name is not available"}.`;
  ctx?.ui?.notify?.(message, "warning");
}

function statusPath(deps) {
  const token = deps.env.ORBIT_SUBAGENT_STATUS_TOKEN;
  if (!token || !/^[a-zA-Z0-9-]+$/.test(token)) return null;
  return path.join(deps.home ?? os.homedir(), ".orbit-pi", `subagents-status-${token}.json`);
}

/**
 * Leave the decision where Settings → Subagents can read it (D-C). A toast is
 * the only channel a session has, and it is gone in seconds; the page has to be
 * able to say this in plain words.
 *
 * Best effort by design: a read-only home must not take the session down with
 * it, and a stale file is worse than a new one but better than a crash.
 */
function clearStatus(deps) {
  const file = statusPath(deps);
  if (file) {
    try { fs.unlinkSync(file); } catch { /* no previous report */ }
  }
}

function recordStatus(deps, ownership, ctx) {
  const file = statusPath(deps);
  if (!file) return;
  const payload = {
    sessionId: ctx?.sessionManager?.getSessionId?.() ?? null,
    active: ownership.active === true,
    tool: TOOL_NAME,
    reason: ownership.reason ?? "",
    owner: ownership.owner ?? null,
    updatedAt: deps.now(),
  };
  try {
    fs.mkdirSync(path.dirname(file), { recursive: true });
    const temporary = `${file}.${process.pid}.tmp`;
    fs.writeFileSync(temporary, `${JSON.stringify(payload, null, 2)}\n`);
    fs.renameSync(temporary, file);
  } catch {
    // The session matters more than the page's copy of this fact.
  }
}

function configPath(deps) {
  return path.join(deps.home ?? os.homedir(), ".orbit-pi", "subagents.json");
}

function safeBuiltins() {
  try {
    return loadBuiltins();
  } catch {
    return [];
  }
}

/** Resolve the requested shape into a list of tasks and a mode. */
export function parseRequest(params) {
  const value = params ?? {};
  const single = typeof value.agent === "string" && value.agent !== "";
  const chain = Array.isArray(value.chain) && value.chain.length > 0;
  const parallel = Array.isArray(value.tasks) && value.tasks.length > 0;
  const count = [single, chain, parallel].filter(Boolean).length;
  if (count !== 1) {
    return { error: "Give exactly one of: `agent` + `task`, `chain`, or `tasks`." };
  }
  if (single) {
    if (typeof value.task !== "string" || value.task.trim() === "") {
      return { error: "`task` is required with `agent`." };
    }
    return { mode: "single", tasks: [{ agent: value.agent, task: value.task, model: value.model }], cwd: value.cwd };
  }
  if (value.model !== undefined) {
    return { error: "Set `model` on each task or chain step that needs it." };
  }
  const list = chain ? value.chain : value.tasks;
  for (const [index, step] of list.entries()) {
    if (typeof step?.agent !== "string" || step.agent === "") {
      return { error: `Step ${index + 1} is missing an agent name.` };
    }
    if (typeof step?.task !== "string" || step.task.trim() === "") {
      return { error: `Step ${index + 1} is missing a task.` };
    }
  }
  return { mode: chain ? "chain" : "parallel", tasks: list, cwd: value.cwd };
}

/**
 * Execute one `subagent` call. Returns the tool result pi hands to the parent:
 * `{ content, details, usage }`.
 */
export async function executeTool({ params, signal, onUpdate, ctx, pi, deps, counts = sessionCounts }) {
  const now = deps.now;
  const sessionId = safeSessionId(ctx);
  const entries = branchEntries(ctx);
  const userEntryId = entries.findLast((entry) => entry?.type === "message" && entry.message?.role === "user")?.id;
  const cwd = typeof params?.cwd === "string" && params.cwd !== "" ? params.cwd : ctx?.cwd ?? process.cwd();

  const builtins = safeBuiltins();
  const { agents } = discoverAgents({ builtins, userDir: userAgentDir(deps.home) });
  const config = loadConfig(configPath(deps));

  if (!config.enabled) {
    return refusal("subagent", "", "Subagents are disabled in Settings → Subagents.", {
      mode: "single",
      cwd,
      now: now(),
    });
  }

  const request = parseRequest(params);
  if (signal?.aborted) {
    return refusal("subagent", "", "The turn was aborted before the delegation started.", {
      mode: request.mode ?? "single",
      cwd,
      now: now(),
    });
  }
  if (request.error) {
    const available = agents.map((agent) => agent.name).join(", ");
    return refusal("subagent", "", `${request.error} Available agents: ${available}.`, {
      mode: "single",
      cwd,
      now: now(),
    });
  }

  if (deps.env?.ORBIT_SUBAGENT_DEPTH === String(LIMITS.depth)) {
    return refusal("subagent", "", "A subagent cannot start another subagent (depth limit 1).", {
      mode: request.mode,
      cwd,
      now: now(),
    });
  }

  const orbitDir = path.join(deps.home ?? os.homedir(), ".orbit-pi");
  const remote = Boolean(deps.env?.ORBIT_REMOTE_SESSION);
  const extensions = parseBundledExtensions(deps.env?.ORBIT_BUNDLED_EXTENSIONS);
  const workflowIndex = extensions.findIndex((file) => path.basename(path.dirname(file)) === "workflow-extension");
  // Pi runs tool-call hooks in extension order. Let the workflow block
  // restricted calls before they can open a review or approval.
  if (workflowIndex > 0) extensions.unshift(...extensions.splice(workflowIndex, 1));
  const canRelay = !remote && ctx?.hasUI && extensions.some((file) =>
    path.basename(file) === "index.js" && path.basename(path.dirname(file)) === "guard-extension") &&
    typeof pi?.events?.emit === "function";
  const workflowMode = resolveWorkflowMode({
    sessionId,
    store: readWorkflowStore(path.join(deps.home ?? os.homedir(), ".orbit-pi", "workflow.json")),
    env: deps.env,
    entries,
  });
  // In the absence of a relay, only previously authorized tool families
  // may raise the launch ceiling. Pattern rules still apply per call.
  const rules = readRules(path.join(deps.home ?? os.homedir(), ".orbit-pi", "access-rules.json"));

  const agentMode = (agent) => {
    if (workflowMode !== "build") return workflowMode;
    const pinned = agentEntry(config, agent.name).mode;
    return pinned === "plan" || pinned === "ask" ? pinned : workflowMode;
  };
  const byName = new Map(agents.map((agent) => [agent.name, agent]));
  const resolved = [];
  for (const task of request.tasks) {
    const agent = byName.get(task.agent);
    if (!agent) {
      const available = agents.map((candidate) => candidate.name).join(", ");
      return refusal(task.agent, task.task, `Agent "${task.agent}" not found; available: ${available}.`, {
        mode: request.mode,
        cwd,
        now: now(),
        workflowMode,
      });
    }
    const profile = agentEntry(config, agent.name);
    if (!profile.enabled) {
      return refusal(
        agent.name,
        task.task,
        `Agent "${agent.name}" is disabled in Settings → Subagents.`,
        { mode: request.mode, cwd, now: now(), workflowMode },
      );
    }
    const childMode = agentMode(agent);
    const access = profile.access ?? "inherit";
    const accessMode = remote ? "supervised" : access === "inherit" ? readAccessMode(sessionId, orbitDir) : access;
    const effective = effectiveCeiling({
      agentName: agent.name,
      allowed: allowedCeiling(accessMode, childMode),
      workflowMode: childMode,
      rules,
    });
    if (!(canRelay && childMode === "build") && !ceilingAllowed(agent.ceiling, effective)) {
      const modeSource = remote ? "this remote session" : access === "inherit" ? "this session" : "this profile";
      const nextStep = remote || childMode !== "build"
        ? "Delegate to a read-only agent."
        : remedy(agent.ceiling, access !== "inherit");
      return refusal(
        agent.name,
        task.task,
        `${agent.name} is ${capabilityPhrase(agent.ceiling)}; ${modeSource} is ${modeLabel(accessMode, childMode)}. ${nextStep}`,
        { mode: request.mode, cwd, now: now(), workflowMode },
      );
    }
    const modelError = validateRequestedModel(ctx, agent, profile, task.model);
    if (modelError) {
      return refusal(agent.name, task.task, modelError, { mode: request.mode, cwd, now: now(), workflowMode });
    }
    resolved.push({ agent, task: task.task, access, requestedModel: task.model });
  }

  if (resolved.length > Math.min(config.maxTasksPerRun, HARD_CAPS.maxTasksPerRun)) {
    return refusal(
      resolved[0].agent.name,
      "",
      `That is ${resolved.length} tasks; the limit is ${config.maxTasksPerRun} per run.`,
      { mode: request.mode, cwd, now: now(), workflowMode },
    );
  }

  const already = counts.get(sessionId) ?? 0;
  if (already + resolved.length > config.maxChildrenPerSession) {
    return refusal(
      resolved[0].agent.name,
      "",
      `This session has already started ${already} children; the limit is ${config.maxChildrenPerSession}.`,
      { mode: request.mode, cwd, now: now(), workflowMode },
    );
  }
  counts.set(sessionId, already + resolved.length);

  const children = [];
  const progress = trailingProgress((force) => emitProgress(onUpdate, request.mode, children, force));
  // One id per delegation names its children's live logs; last week's logs
  // are cleared first. Both are display-only and never fail the run.
  const runId = `${now().toString(36)}${randomUUID().replaceAll("-", "").slice(0, 12)}`;
  pruneLogs({ home: deps.home, now: now() });
  const parentWorkspace = canonicalWorkspace(ctx?.cwd);
  const runOne = async ({ agent, task, access, requestedModel }) => {
    // Use the same resolved path for spawn, trust, and the approval relay.
    // Do not resolve the model-supplied path again once the child is running.
    const workspace = canonicalWorkspace(cwd);
    const sameWorkspace = parentWorkspace !== null && workspace === parentWorkspace;
    const state = newChildState({
      id: `c${children.length + 1}`,
      agent,
      task,
      cwd: workspace ?? cwd,
      workflowMode: agentMode(agent),
      now: now(),
    });
    children.push(state);
    if (requestedModel !== undefined) {
      // Chain steps and queued parallel jobs can start after the user edits the profile.
      const liveProfile = agentEntry(loadConfig(configPath(deps)), agent.name);
      const error = validateRequestedModel(ctx, agent, liveProfile, requestedModel);
      if (error) {
        state.status = "failed";
        state.phase = "spawning";
        state.error = error;
        state.endedAt = now();
        return state;
      }
    }
    return runChild(state, {
      agent,
      deps,
      extensions,
      signal,
      timeoutMinutes: config.timeoutMinutes,
      sessionId,
      access,
      requestedModel,
      parentModel: modelId(ctx?.model),
      parentThinking: typeof ctx?.thinkingLevel === "string" ? ctx.thinkingLevel : null,
      sameWorkspace,
      onProgress: progress.push,
      approval: canRelay ? (request, signal, resolve, accept) => {
        if (request.phase !== "ask") return;
        pi.events.emit("orbit:child-approval", {
          request, ctx, signal, resolve, accept, agent: agent.name,
          cwd: sameWorkspace ? null : state.cwd,
          delegation: { sessionId, access, workflowMode: state.workflowMode, ceiling: state.capability, sameWorkspace, cwd: state.cwd, userEntryId },
        });
      } : null,
      runId,
    });
  };

  if (request.mode === "chain") {
    let previous = "";
    for (const step of resolved) {
      const state = await runOne({ ...step, task: step.task.replaceAll("{previous}", previous) });
      if (state.status !== "done") break;
      previous = state.report ?? "";
    }
  } else if (request.mode === "parallel") {
    await runPool(resolved, Math.min(config.maxConcurrent, LIMITS.concurrent), runOne);
  } else {
    await runOne(resolved[0]);
  }
  // The result below is the last word; nothing may update the card after it.
  progress.stop();

  const details = runDetails(request.mode, children);
  return {
    content: [{ type: "text", text: runContent(children) }],
    details,
    usage: totalUsage(children),
  };
}

/** A refusal: a text result the parent can act on, and a card that says why. */
function refusal(agentName, task, message, { mode, cwd, now, workflowMode = "build" }) {
  const child = {
    id: "c1",
    agent: agentName,
    source: "builtin",
    capability: "read",
    task: truncate(task, BOUNDS.task),
    status: "failed",
    phase: "refused",
    current: null,
    tools: 0,
    toolCounts: {},
    steps: [],
    stepsTotal: 0,
    report: null,
    error: message,
    stderrTail: "",
    blocked: [],
    model: null,
    thinking: null,
    workflowMode,
    cwd,
    usage: emptyUsage(),
    stopReason: null,
    queuedAt: now,
    lastEventAt: now,
    startedAt: null,
    endedAt: now,
    aborted: false,
    timedOut: false,
    sawAssistant: false,
  };
  return {
    content: [{ type: "text", text: message }],
    details: runDetails(mode, [child]),
    usage: emptyUsage(),
  };
}

function capabilityPhrase(ceiling) {
  if (ceiling === "read") return "read-only";
  if (ceiling === "edit") return "an editing agent";
  if (ceiling === "all") return "a tool-using agent";
  return "a command-running agent";
}

function remedy(ceiling, customAccess) {
  if (ceiling === "read") return "Its tool list is below this mode's limit, so this should not happen.";
  const changeAccess = customAccess ? "Set this profile's Access in Settings → Subagents to" : "Switch the session to";
  if (ceiling === "edit")
    return `${changeAccess} Auto-accept edits or Full access, allow File edits for this agent in Settings → Permissions, or delegate to a read-only agent.`;
  if (ceiling === "all")
    return `${changeAccess} Full access, allow the tool family for this agent in Settings → Permissions, or delegate to an agent whose tools are file tools only.`;
  return `${changeAccess} Full access, allow Commands for this agent in Settings → Permissions, or delegate to a read-only agent.`;
}

function safeSessionId(ctx) {
  try {
    const id = ctx?.sessionManager?.getSessionId?.();
    // Never use a valid-looking placeholder to access another session's policy.
    return typeof id === "string" && /^[a-zA-Z0-9_-]{1,128}$/.test(id) ? id : null;
  } catch {
    return null;
  }
}

/** The resumed branch is the workflow extension's final on-disk fallback. */
function branchEntries(ctx) {
  try {
    return ctx?.sessionManager?.getBranch?.() ?? [];
  } catch {
    return [];
  }
}

/** Only an existing, resolved workspace can establish trust. */
function canonicalWorkspace(cwd) {
  if (typeof cwd !== "string" || cwd.trim() === "") return null;
  try {
    return fs.realpathSync.native(cwd);
  } catch {
    return null;
  }
}

function availableModel(ctx, id) {
  try {
    return ctx?.modelRegistry?.getAvailable().some((model) => modelId(model) === id) === true;
  } catch {
    return false;
  }
}

function modelLabel(id) {
  return JSON.stringify(truncate(id, 150));
}

function validateRequestedModel(ctx, agent, profile, id) {
  if (id === undefined) return null;
  if (profile.allowParentModelOverride !== true) {
    return `Agent "${agent.name}" does not allow parent model overrides.`;
  }
  if (!isExactModelId(id)) return "`model` must be an exact provider/model ID.";
  if (!profile.allowedModels.includes(id)) {
    return `Requested model ${modelLabel(id)} is not on the allowlist for "${agent.name}".`;
  }
  if (!availableModel(ctx, id)) return `Requested model ${modelLabel(id)} is not available in Pi’s model registry.`;
  if (ctx.scopedModels?.length && !ctx.scopedModels.some(({ model }) => modelId(model) === id)) {
    return `Requested model ${modelLabel(id)} is outside the session’s model scope.`;
  }
  return null;
}

function modelId(model) {
  if (typeof model === "string" && model !== "") return model;
  if (model && typeof model.provider === "string" && typeof model.id === "string") {
    return `${model.provider}/${model.id}`;
  }
  return null;
}

/** Run `count` workers over `items`, never more than `limit` at once. */
export async function runPool(items, limit, run) {
  const results = new Array(items.length);
  let next = 0;
  const workers = Array.from({ length: Math.min(limit, items.length) }, async () => {
    while (true) {
      const index = next;
      next += 1;
      if (index >= items.length) return;
      results[index] = await run(items[index], index);
    }
  });
  await Promise.all(workers);
  return results;
}

/**
 * The trailing edge of the coalesced progress. `emitProgress` drops an update
 * that lands inside its 400 ms window; without a trailing send, a child that
 * starts a tool 100 ms after the last update and then runs it silently for a
 * minute would sit on the card as "thinking" — and, once the card reports
 * silence, as "no activity" — the whole time. One timer per run sends the
 * latest state when the window closes. `stop` cancels it once the result is
 * final.
 */
export function trailingProgress(
  send,
  { delay = 400, setTimer = setTimeout, clearTimer = clearTimeout } = {},
) {
  let timer = null;
  let stopped = false;
  return {
    push(force = false) {
      if (stopped) return;
      if (force) {
        if (timer !== null) clearTimer(timer);
        timer = null;
        send(true);
        return;
      }
      send(false);
      if (timer === null) {
        timer = setTimer(() => {
          timer = null;
          if (!stopped) send(true);
        }, delay);
        timer?.unref?.();
      }
    },
    stop() {
      stopped = true;
      if (timer !== null) clearTimer(timer);
      timer = null;
    },
  };
}

/** Send a coalesced progress update; a transition always sends. */
export function emitProgress(onUpdate, mode, children, force = false, now = Date.now()) {
  if (typeof onUpdate !== "function") return now;
  const last = emitProgress.last ?? {};
  const key = mode;
  if (!force && last[key] && now - last[key] < 400) return last[key];
  last[key] = now;
  emitProgress.last = last;
  const details = runDetails(mode, children);
  const running = children.filter((child) => child.status === "running").length;
  const text = running > 0 ? `${running} of ${children.length} running` : runContent(children);
  try {
    onUpdate({ content: [{ type: "text", text }], details });
  } catch {
    // A failing progress sink must never fail the delegation.
  }
  return now;
}

/** Remove a child's private prompt directory; the OS reclaims it if this fails. */
function removePromptDir(dir) {
  try {
    fs.rmSync(dir, { recursive: true, force: true });
  } catch {
    // Best effort; the temp dir is cleaned by the OS.
  }
}

// One in-flight request per private child directory. A child's removal of
// the request, parent abort, timeout, or process exit cancels its prompt.
export function observeApprovals(directory, dispatch, interval = 50) {
  const pending = path.join(directory, "approval-request.json");
  const reply = path.join(directory, "approval-reply.json");
  const temporary = path.join(directory, "approval-reply.tmp");
  let active = null;
  const poll = () => {
    let request;
    try {
      const file = fs.lstatSync(pending, { throwIfNoEntry: false });
      if (file?.isFile() && file.size <= 128 * 1024) request = JSON.parse(fs.readFileSync(pending, "utf8"));
    } catch { /* No complete request. */ }
    if (active && active.id !== request?.id) {
      active.controller.abort();
      active = null;
    }
    if (active || typeof request?.id !== "string") return;
    const current = { id: request.id, controller: new AbortController() };
    active = current;
    const resolve = (value) => {
      if (active !== current || current.controller.signal.aborted) return;
      try {
        fs.writeFileSync(temporary, JSON.stringify({ id: current.id, value }), { mode: 0o600 });
        fs.renameSync(temporary, reply);
      } catch { /* Directory was removed or the reply cannot be delivered. */ }
    };
    let accepted = false;
    try {
      dispatch(request, current.controller.signal, resolve, () => { accepted = true; });
    } catch {
      resolve(null);
    }
    if (!accepted) resolve(null);
  };
  const timer = setInterval(poll, interval);
  timer.unref?.();
  return () => {
    clearInterval(timer);
    active?.controller.abort();
    active = null;
  };
}

/**
 * Spawn and observe one child. Resolves with the settled state; never rejects
 * for a child-side failure (only an internal fault throws).
 */
export async function runChild(state, {
  agent,
  deps,
  extensions,
  signal,
  timeoutMinutes,
  sessionId,
  access,
  requestedModel,
  parentModel,
  parentThinking,
  sameWorkspace = false,
  onProgress,
  approval = null,
  runId = null,
}) {
  const now = deps.now;
  const systemPrompt = assemblePrompt({ body: agent?.body ?? "" });
  // A private directory per child: the prompt holds the agent's instructions,
  // and `mkdtempSync` refuses a path another user could have prepared.
  let promptDir;
  let promptPath;
  try {
    promptDir = fs.mkdtempSync(path.join(deps.tempDir, "orbit-subagent-"));
    promptPath = path.join(promptDir, `${state.id}.md`);
    fs.writeFileSync(promptPath, systemPrompt, { mode: 0o600 });
  } catch (error) {
    if (promptDir) removePromptDir(promptDir);
    state.status = "failed";
    state.phase = "spawning";
    state.error = truncate(`could not write the child prompt: ${error?.message ?? error}`, 500);
    state.endedAt = now();
    return state;
  }

  // Always load this extension for an explicit choice so the child can
  // verify the selection before submitting the task prompt to its model.
  const childExtensions = requestedModel && SELF_PATH && !extensions.includes(SELF_PATH)
    ? [...extensions, SELF_PATH] : extensions;
  const argv = buildArgv({
    promptPath,
    prompt: `Task: ${state.task}`,
    extensions: childExtensions,
    model: requestedModel ?? state.model ?? parentModel,
    thinking: state.thinking ?? parentThinking,
    tools: agent?.tools ?? null,
    toolsPresent: agent?.toolsPresent === true,
    ceiling: state.capability,
    approveProject: sameWorkspace && deps.env?.ORBIT_PROJECT_TRUST === "1",
  });
  const env = buildEnv({
    parentEnv: deps.env,
    sameWorkspace,
    parentSessionId: sessionId ?? "",
    access,
    agentName: state.agent,
    ceiling: state.capability,
    workflowMode: state.workflowMode,
  });

  delete env[REQUESTED_MODEL_ENV];
  if (requestedModel) env[REQUESTED_MODEL_ENV] = requestedModel;

  const stopApprovals = approval ? observeApprovals(promptDir, approval) : () => {};
  if (approval) env.ORBIT_SUBAGENT_APPROVAL = promptDir;

  let child;
  try {
    child = deps.spawn(deps.piBinary, argv, {
      cwd: state.cwd,
      env,
      stdio: ["ignore", "pipe", "pipe"],
      detached: process.platform !== "win32",
      windowsHide: true,
    });
  } catch (error) {
    state.status = "failed";
    state.phase = "spawning";
    state.error = truncate(`could not start pi: ${error?.message ?? error}`, 500);
    state.endedAt = now();
    stopApprovals();
    removePromptDir(promptDir);
    return state;
  }

  state.phase = "spawning";
  state.startedAt = now();
  onProgress?.(true);

  let stderr = "";
  const decoder = new LineDecoder();
  // pi's own event lines, kept verbatim for Orbit's live transcript of this
  // child. `log` is null when no run id was given or the file can't be made.
  const log = runId === null ? null : openChildLog({ home: deps.home, run: runId, child: state.id });
  if (log) state.log = log.path;
  const consume = (line) => {
    const event = parseRecord(line);
    if (event) applyEvent(state, event, now());
  };
  const consumeAll = (lines) => {
    log?.append(lines.filter((line) => line.trim() !== ""));
    for (const line of lines) consume(line);
  };

  child.stdout?.on?.("data", (chunk) => {
    consumeAll(decoder.push(chunk));
    onProgress?.(false);
  });
  child.stderr?.on?.("data", (chunk) => {
    stderr = truncate(stderr + chunk.toString(), BOUNDS.stderr + 1);
    state.stderrTail = stderr;
  });

  let timedOut = false;
  const timer = timeoutMinutes > 0
    ? setTimeout(() => {
        timedOut = true;
        stopApprovals();
        killTree(child, "SIGTERM", deps);
        setTimeout(() => killTree(child, "SIGKILL", deps), 3000).unref?.();
      }, timeoutMinutes * 60_000)
    : null;
  timer?.unref?.();

  let onAbort;
  const abortPromise = new Promise((resolve) => {
    if (!signal) return;
    onAbort = () => {
      state.aborted = true;
      stopApprovals();
      killTree(child, "SIGTERM", deps);
      setTimeout(() => killTree(child, "SIGKILL", deps), 3000).unref?.();
      resolve();
    };
    if (signal.aborted) onAbort();
    else signal.addEventListener?.("abort", onAbort, { once: true });
  });

  const exitCode = await new Promise((resolve) => {
    let settled = false;
    const finish = (code) => {
      if (settled) return;
      settled = true;
      resolve(code);
    };
    child.once?.("error", () => finish(1));
    child.once?.("close", (code) => finish(typeof code === "number" ? code : 1));
    // An abort must not wait for a process that ignores SIGTERM.
    abortPromise.then(() => setTimeout(() => finish(1), 3500).unref?.());
  });

  stopApprovals();
  consumeAll(decoder.end());
  log?.close();
  if (timer) clearTimeout(timer);
  if (onAbort) signal?.removeEventListener?.("abort", onAbort);
  removePromptDir(promptDir);

  finalizeChild(state, { exitCode, timedOut, timeoutMinutes, now: now() });
  onProgress?.(true);
  return state;
}

/** Kill the child's whole process group; Windows needs `taskkill /T`. */
export function killTree(child, signal, deps = {}) {
  if (!child?.pid) return;
  const spawn = deps.spawn ?? nodeSpawn;
  if (process.platform === "win32") {
    try {
      spawn("taskkill", ["/pid", String(child.pid), "/T", "/F"], { stdio: "ignore", windowsHide: true });
    } catch {
      // Nothing else to try.
    }
    return;
  }
  try {
    process.kill(-child.pid, signal);
  } catch {
    try {
      child.kill?.(signal);
    } catch {
      // Already gone.
    }
  }
}
