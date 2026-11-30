/**
 * Orbit-owned settings for the subagent tool, read fresh on every call.
 *
 * Three files, all Orbit-written and all read leniently (a missing, partial or
 * corrupt file falls back to the strict default, never to "unlimited"):
 *
 *   ~/.orbit-pi/subagents.json  the limits and the per-agent Orbit-only facts
 *   ~/.orbit-pi/workflow.json   pi session id → plan | build | ask (D8)
 *   ~/.orbit-pi/access-sessions/<session-id>.json   the per-session access mode
 *
 * The last two are the same files the workflow extension and the guard read,
 * so there is exactly one source of truth for each.
 */

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { CEILING_RANK } from "./agents.js";

/** Hard maxima. Configuration may lower these, never raise them. */
export const HARD_CAPS = {
  maxTasksPerRun: 8,
  maxConcurrent: 4,
  maxChildrenPerSession: 24,
  timeoutMinutes: 120,
};

/** Defaults, matching the plan's D-M. */
export const DEFAULT_CONFIG = {
  enabled: true,
  maxConcurrent: 4,
  maxChildrenPerSession: 24,
  maxTasksPerRun: 8,
  timeoutMinutes: 30,
  projectAgents: false,
  agents: {},
  disabled: [],
};

export const DEFAULT_WORKFLOW_MODE = "build";
export const DEFAULT_ACCESS_MODE = "supervised";

function home() {
  return process.env.HOME || process.env.USERPROFILE || os.homedir() || ".";
}

/** `~/.orbit-pi` — the directory Orbit owns. */
export function orbitDir(dir = path.join(home(), ".orbit-pi")) {
  return dir;
}

export function configPath(dir = orbitDir()) {
  return path.join(dir, "subagents.json");
}

export function workflowPath(dir = orbitDir()) {
  return path.join(dir, "workflow.json");
}

/** The per-command / per-agent permission rules Settings → Permissions writes. */
export function rulesPath(dir = orbitDir()) {
  return path.join(dir, "access-rules.json");
}

function readJson(filePath) {
  try {
    return JSON.parse(fs.readFileSync(filePath, "utf8"));
  } catch {
    return null;
  }
}

function clampInt(value, fallback, max) {
  const number = typeof value === "number" && Number.isFinite(value) ? Math.floor(value) : fallback;
  if (number < 1) return fallback;
  return Math.min(number, max);
}

/**
 * Read `subagents.json`, merged over the defaults and clamped to the hard
 * maxima. Unknown agent entries are preserved so a newer page cannot lose
 * settings to an older extension.
 */
export function loadConfig(filePath = configPath()) {
  const raw = readJson(filePath);
  const source = raw && typeof raw === "object" ? raw : {};
  const agents = {};
  if (source.agents && typeof source.agents === "object" && !Array.isArray(source.agents)) {
    for (const [name, entry] of Object.entries(source.agents)) {
      const hasOverrideToggle = Object.hasOwn(entry ?? {}, "allowParentModelOverride");
      agents[name] = {
        enabled: entry?.enabled !== false,
        mode: ["inherit", "plan", "build", "ask"].includes(entry?.mode) ? entry.mode : "inherit",
        access: Object.hasOwn(entry ?? {}, "access") ? normalizeAgentAccess(entry.access) : "inherit",
        // Legacy opt-in remains visible, with an empty list until the user selects models.
        allowParentModelOverride: hasOverrideToggle ? entry.allowParentModelOverride === true : entry?.modelMode === "parent-chooses",
        allowedModels: hasOverrideToggle && Array.isArray(entry.allowedModels)
          ? entry.allowedModels.filter(isExactModelId) : [],
      };
    }
  }
  const disabled = Array.isArray(source.disabled)
    ? source.disabled.filter((name) => typeof name === "string")
    : [];
  return {
    enabled: source.enabled !== false,
    maxConcurrent: clampInt(source.maxConcurrent, DEFAULT_CONFIG.maxConcurrent, HARD_CAPS.maxConcurrent),
    maxChildrenPerSession: clampInt(
      source.maxChildrenPerSession,
      DEFAULT_CONFIG.maxChildrenPerSession,
      HARD_CAPS.maxChildrenPerSession,
    ),
    maxTasksPerRun: clampInt(source.maxTasksPerRun, DEFAULT_CONFIG.maxTasksPerRun, HARD_CAPS.maxTasksPerRun),
    timeoutMinutes: clampInt(source.timeoutMinutes, DEFAULT_CONFIG.timeoutMinutes, HARD_CAPS.timeoutMinutes),
    projectAgents: source.projectAgents === true,
    agents,
    disabled,
  };
}

export function isExactModelId(id) {
  if (typeof id !== "string" || id !== id.trim()) return false;
  const slash = id.indexOf("/");
  return slash > 0 && slash < id.length - 1;
}

function normalizeAgentAccess(access) {
  return ["inherit", "supervised", "auto-accept-edits", "auto-review", "full-access"].includes(access)
    ? access : DEFAULT_ACCESS_MODE;
}

/** The per-agent Orbit-only facts, with the builtin defaults. */
export function agentEntry(config, name) {
  if (config.disabled.includes(name)) return { enabled: false, mode: "inherit", access: "inherit" };
  return config.agents[name] ?? { enabled: true, mode: "inherit", access: "inherit" };
}

/** The access mode Orbit's guard would use, read from its own store. */
export function readAccessMode(sessionId, directory = orbitDir()) {
  if (typeof sessionId !== "string" || !/^[a-zA-Z0-9_-]{1,128}$/.test(sessionId)) return DEFAULT_ACCESS_MODE;
  const raw = readJson(path.join(directory, "access-sessions", `${sessionId}.json`));
  const mode = raw?.mode;
  return ["supervised", "auto-accept-edits", "auto-review", "full-access"].includes(mode) ? mode : DEFAULT_ACCESS_MODE;
}

function validWorkflowMode(raw) {
  return typeof raw === "string" && ["plan", "build", "ask"].includes(raw) ? raw : undefined;
}

/**
 * Mirror the parent workflow extension exactly: this session's valid store
 * entry, then a valid environment fallback, then the newest valid
 * `orbit:workflow` entry on the resumed session branch. Invalid values are
 * absent evidence, not an instruction to Build; Build is only the final
 * default when no valid evidence exists.
 */
export function resolveWorkflowMode({ sessionId, store = null, env = process.env, entries = [] } = {}) {
  const stored = typeof sessionId === "string" && store && typeof store === "object" ? store[sessionId] : undefined;
  const storedMode = validWorkflowMode(stored);
  if (storedMode) return storedMode;
  const envMode = validWorkflowMode(env?.ORBIT_WORKFLOW_MODE);
  if (envMode) return envMode;
  const branch = Array.isArray(entries) ? entries : [];
  for (let index = branch.length - 1; index >= 0; index -= 1) {
    const entry = branch[index];
    if (entry?.type !== "custom" || entry.customType !== "orbit:workflow") continue;
    const branchMode = validWorkflowMode(entry.data?.mode);
    if (branchMode) return branchMode;
  }
  return DEFAULT_WORKFLOW_MODE;
}

/** Read the workflow store; `{}` when absent or malformed. */
export function readWorkflowStore(filePath = workflowPath()) {
  const raw = readJson(filePath);
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
  const out = {};
  for (const [sessionId, mode] of Object.entries(raw)) {
    // Preserve present strings so resolution can skip invalid values and use
    // the next source of evidence instead of normalizing them to Build.
    if (typeof mode === "string") out[sessionId] = mode;
  }
  return out;
}

/**
 * The maximum ceiling the session permits (D-Z).
 *
 * Access and workflow intersect: Plan/Ask make every child read-only whatever
 * the access mode says. In Build, Auto Review and Full access make the same
 * tool families available while the guard decides individual calls.
 */
export function allowedCeiling(accessMode, workflowMode) {
  const workflow = ["plan", "ask", "build"].includes(workflowMode) ? workflowMode : DEFAULT_WORKFLOW_MODE;
  if (workflow !== "build") return "read";
  if (accessMode === "full-access" || accessMode === "auto-review") return "all";
  if (accessMode === "auto-accept-edits") return "edit";
  return "read";
}

/** Whether `ceiling` is permitted by `allowed`. */
export function ceilingAllowed(ceiling, allowed) {
  return (CEILING_RANK[ceiling] ?? CEILING_RANK.all) <= (CEILING_RANK[allowed] ?? CEILING_RANK.read);
}

/** The ceiling a tool family needs, for the rule-aware pre-flight below. */
const FAMILY_CEILING = {
  read: "read",
  net: "read",
  edit: "edit",
  exec: "exec",
  mcp: "all",
  other: "all",
  delegate: "all",
  any: "all",
};

/** A scope the guard understands: `any`, `session`, or `agent:<name>`. */
function isRuleScope(scope) {
  if (scope === "any" || scope === "session") return true;
  return typeof scope === "string" && scope.startsWith("agent:") && scope.slice("agent:".length).trim() !== "";
}

/**
 * The rules Orbit's Permissions page wrote, read leniently. Only the fields the
 * pre-flight needs are kept; the guard validates the rest on its own.
 */
export function readRules(filePath = rulesPath()) {
  const raw = readJson(filePath);
  const list = Array.isArray(raw?.rules) ? raw.rules : [];
  return list
    .filter(
      (rule) =>
        rule &&
        typeof rule === "object" &&
        isRuleScope(rule.scope) &&
        typeof rule.target === "string" &&
        typeof rule.action === "string",
    )
    .map((rule) => ({
      scope: rule.scope,
      target: rule.target,
      pattern: typeof rule.pattern === "string" ? rule.pattern : "",
      action: rule.action,
    }))
    .slice(0, 200);
}

/** The scopes that apply to `agentName`, most specific first (guard order). */
function scopesFor(agentName) {
  const name = typeof agentName === "string" ? agentName.trim() : "";
  return name === "" ? ["session", "any"] : [`agent:${name}`, "any"];
}

/**
 * Whether an **unconditional** `allow` rule lets `agentName` use `family`.
 *
 * Unconditional means an empty pattern: a rule that authorizes `git status*`
 * authorizes those commands, not the family, and the pre-flight must not promise
 * a run it cannot finish. Deny and ask rules narrow, never widen; the guard's
 * scope precedence (most specific first) is mirrored here so the two agree.
 */
export function rulesAllowFamily(rules, agentName, family) {
  for (const scope of scopesFor(agentName)) {
    const matching = rules.filter(
      (rule) =>
        rule.scope === scope &&
        (rule.target === family || rule.target === "any") &&
        String(rule.pattern ?? "").trim() === "",
    );
    if (matching.length === 0) continue;
    return matching.every((rule) => rule.action === "allow");
  }
  return false;
}

/**
 * The ceiling a child may reach once its own rules are taken into account.
 *
 * Plan/Ask keep their read-only floor whatever a rule says — they disable the
 * write tools outright, so a rule must not promise what the workflow will
 * refuse. In Build, an unconditional `allow` rule for a family raises the
 * permitted ceiling to that family; anything the rule does not cover is still
 * decided by the guard on the call itself.
 */
export function effectiveCeiling({ agentName, allowed, workflowMode, rules = [] }) {
  if (workflowMode !== "build") return allowed;
  let best = CEILING_RANK[allowed] ?? CEILING_RANK.read;
  let name = allowed;
  for (const [family, ceiling] of Object.entries(FAMILY_CEILING)) {
    if ((CEILING_RANK[ceiling] ?? 0) <= best) continue;
    if (!rulesAllowFamily(rules, agentName, family)) continue;
    best = CEILING_RANK[ceiling];
    name = ceiling;
  }
  return name;
}

/** A human sentence naming the mode, for refusal and card copy. */
export function modeLabel(accessMode, workflowMode) {
  const access = {
    supervised: "Supervised",
    "auto-accept-edits": "Auto-accept edits",
    "auto-review": "Auto Review",
    "full-access": "Full access",
  }[accessMode] ?? "Supervised";
  const workflow = { plan: "Plan", build: "Build", ask: "Ask" }[workflowMode] ?? "Build";
  return `${workflow} · ${access}`;
}
