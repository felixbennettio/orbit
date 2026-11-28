// Exercise the installed Pi implementation without provider credentials or a model call.
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";
import test from "node:test";

const modulePath = process.env.ORBIT_PI_AGENT_SESSION_MODULE;
assert.ok(modulePath, "set ORBIT_PI_AGENT_SESSION_MODULE to Pi's dist/core/agent-session.js");
const { AgentSession } = await import(pathToFileURL(modulePath).href);

const images = [
  { type: "image", mimeType: "image/png", data: "YQ==" },
  { type: "image", mimeType: "image/jpeg", data: "Yg==" },
];

for (const text of ["", "Compare these images"]) {
  test(`installed Pi builds user content for ${text ? "a caption" : "an image-only message"}`, async () => {
    const delivered = {};
    const promptOptions = { selectedTools: [] };
    const session = {
      _steeringMessages: [],
      _followUpMessages: [],
      _queuedMessagesWithImages: new Set(),
      _emitQueueUpdate() {},
      agent: {
        steer(message) { delivered.steer = message; },
        followUp(message) { delivered.followUp = message; },
      },
      _baseSystemPromptOptions: promptOptions,
      _extensionRunner: {
        async emitBeforeAgentStart() { return { systemPromptOptions: promptOptions, messages: [] }; },
      },
      _pendingNextTurnMessages: [],
      _findLastAssistantMessage() {},
      getActiveToolNames() { return []; },
      // Image normalization is model-specific and not part of this wire contract.
      _normalizePromptImages(input) { return { hints: [], images: input }; },
      _preparePromptAndToolLoadout() {},
    };
    [delivered.prompt] = await AgentSession.prototype._prepareRun.call(session, {
      messageType: "user", prompt: text, images,
    });
    await AgentSession.prototype._queueSteer.call(session, text, images);
    await AgentSession.prototype._queueFollowUp.call(session, text, images);
    for (const [lane, message] of Object.entries(delivered)) {
      assert.equal(message.role, "user", lane);
      assert.deepEqual(message.content, [{ type: "text", text }, ...images], lane);
    }
  });
}
