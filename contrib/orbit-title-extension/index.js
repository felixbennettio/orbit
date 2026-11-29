/**
 * Orbit titles unnamed local Pi sessions from their first exchange. It can
 * refresh titles it owns after a substantial change of topic. The detached
 * settle hook uses the selected title model or the session's active model.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { randomUUID } from "node:crypto";

import {
  CONFIG_FILE,
  buildRefreshPrompt,
  buildTitlePrompt,
  firstExchange,
  isStaleContext,
  isSubstantial,
  isTitleable,
  parseConfig,
  recentExchanges,
  resolveModel,
  titleFromResponse,
} from "./title.js";

// Reasoning models spend this budget on thinking as well as the short title.
const MAX_TITLE_TOKENS = 1024;
const MAX_ASK_ATTEMPTS = 3;
const TITLE_STATE = "orbit:auto-title";

/** In-flight automatic request; Orbit's tests await it to stay deterministic. */
let inflight = Promise.resolve();

export function pendingTitle() {
  return inflight;
}

function readConfig() {
  const configPath = path.join(os.homedir(), ".orbit-pi", CONFIG_FILE);
  try {
    return parseConfig(fs.readFileSync(configPath, "utf8"));
  } catch {
    return parseConfig(null);
  }
}

function snapshot(pi, ctx) {
  const manager = ctx.sessionManager;
  const sessionId = manager.getSessionId();
  const entries = manager.getEntries();
  const branch = manager.getBranch();
  const nameId = entries.findLast((entry) => entry.type === "session_info")?.id ?? null;
  const state = entries.findLast((entry) => entry.type === "custom" && entry.customType === TITLE_STATE)?.data;
  return {
    sessionId, entries, branch, nameId,
    name: pi.getSessionName() || "",
    tailId: branch.findLast((entry) => entry.type === "message")?.id ?? null,
    // Pi looks up the name in file order, irrespective of the branch. Every
    // rename gets a fresh session_info ID, even if its text is unchanged.
    checkpoint: state?.sessionId === sessionId && state.nameId === nameId ? state : null,
  };
}

function titleRequest(session, manual) {
  const { name, nameId, branch, entries, checkpoint } = session;
  if (!manual && nameId !== null && !checkpoint) return;
  if (!name) {
    const { user, assistant, cursor } = firstExchange(branch);
    if (!isTitleable(user, assistant)) return;
    if (!manual && checkpoint) {
      // A checkpoint at or after the first exchange also covers older records
      // that saved the branch tail when the title model returned no text.
      const end = branch.findIndex((entry) => entry.id === cursor);
      const previous = branch.findIndex((entry) => entry.id === checkpoint.cursor);
      if (checkpoint.cursor === cursor || (end >= 0 && previous >= end)) return;
    }
    return { prompt: buildTitlePrompt(user, assistant), cursor };
  }

  const exchanges = recentExchanges(branch, { skipIncompleteLatest: manual });
  if (!exchanges.length) return;
  if (!manual) {
    if (!checkpoint || !isSubstantial(exchanges)) return;
    // File order also avoids revisiting older exchanges after a tree rewind.
    const previous = entries.findLastIndex((entry) => entry.id === checkpoint.cursor);
    const latest = entries.findLastIndex((entry) => entry.id === exchanges[0].id);
    if (latest <= previous) return;
  }
  return { prompt: buildRefreshPrompt(name, exchanges, manual), cursor: session.tailId };
}

/** Manual Generate title explicitly adopts the title, even with Auto off. */
async function generate(pi, ctx, manual, isCurrent, canAsk) {
  try {
    const config = readConfig();
    const wasIdle = ctx.isIdle?.();
    if (!manual && (!config.enabled || wasIdle === false)) return;
    const model = resolveModel(ctx, config);
    if (!manual && !canAsk(config.model, model)) return;
    const session = snapshot(pi, ctx);
    const request = titleRequest(session, manual);
    if (!request) return;
    if (!model) return "retry";
    const response = await ctx.modelRegistry.complete(
      model,
      { messages: [{ role: "user", content: [{ type: "text", text: request.prompt }], timestamp: Date.now() }] },
      { maxTokens: MAX_TITLE_TOKENS, cacheRetention: "none", sessionId: randomUUID() },
    );
    if (!isCurrent() || (wasIdle === true && ctx.isIdle?.() === false)) return;
    if (!manual) {
      const current = readConfig();
      if (!current.enabled || current.revision !== config.revision || ctx.isIdle?.() === false
        || current.model?.provider !== config.model?.provider || current.model?.id !== config.model?.id) return;
    }
    const current = snapshot(pi, ctx);
    if (current.sessionId !== session.sessionId || current.nameId !== session.nameId
      || current.name !== session.name || current.tailId !== session.tailId) return;
    if (response?.stopReason === "error" || response?.stopReason === "aborted") return "retry";

    const title = titleFromResponse(response);
    let nameId = current.nameId;
    if (title && title.toUpperCase() !== "KEEP" && (manual || title !== session.name)) {
      pi.setSessionName(title);
      const names = ctx.sessionManager.getEntries().slice(current.entries.length)
        .filter((entry) => entry.type === "session_info");
      if (names.length !== 1 || names[0].name !== title) return;
      nameId = names[0].id;
    } else if (manual) {
      return;
    }
    // Pi persists this outside model context. If the name write succeeded but
    // the checkpoint write fails, the new name is conservatively left alone.
    // A newly named session starts reassessment on the next exchange. If the
    // first title ask came back empty, record the exchange that was actually sent.
    const cursor = !session.name && nameId !== current.nameId ? session.tailId : request.cursor;
    pi.appendEntry(TITLE_STATE, { sessionId: session.sessionId, nameId, cursor });
    return "answered";
  } catch (error) {
    // Titling failures are quiet. Session replacement invalidates old contexts.
    if (!isStaleContext(error) && isCurrent()) return "retry";
  }
}

export default function activate(pi) {
  let turn = 0;
  let manualVersion = 0;
  let manualPending = false;
  let attempts = 0;
  let modelSelection;
  let asking = false;
  let nextSettle;

  function canAsk(configured, resolved) {
    const selection = JSON.stringify([configured?.provider, configured?.id, resolved?.provider, resolved?.id]);
    if (selection !== modelSelection) {
      modelSelection = selection;
      attempts = 0;
    }
    return attempts < MAX_ASK_ATTEMPTS;
  }

  pi.on("agent_start", () => { turn += 1; });

  pi.registerCommand("generate-title", {
    description: "Generate a title for this session",
    handler: async (_args, ctx) => {
      const version = ++manualVersion;
      const requestTurn = turn;
      manualPending = true;
      try {
        const outcome = await generate(pi, ctx, true, () => version === manualVersion && requestTurn === turn);
        if (outcome === "answered") attempts = 0;
      } finally {
        if (version === manualVersion) manualPending = false;
      }
    },
  });

  async function refresh(ctx) {
    asking = true;
    try {
      const requestTurn = turn;
      const version = manualVersion;
      const isCurrent = () => requestTurn === turn && version === manualVersion;
      const outcome = await generate(pi, ctx, false, isCurrent, canAsk);
      if (outcome === "retry") attempts += 1;
      if (outcome === "answered") attempts = 0;
    } finally {
      asking = false;
      const next = nextSettle;
      nextSettle = undefined;
      if (next?.turn === turn && !manualPending) {
        await refresh(next.ctx);
      }
    }
  }

  pi.on("agent_settled", (_event, ctx) => {
    if (manualPending) return;
    if (asking) {
      nextSettle = { ctx, turn };
      return;
    }
    // Do not return a promise to Pi. Keep at most one newer settle queued
    // while the title model is busy, so a slow reply cannot hide a new topic.
    inflight = refresh(ctx);
  });
}
