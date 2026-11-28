// Pi 1.6.1 clears isStreaming before awaiting the agent_settled hooks.
// Inject into the snapshot object so other get_state patches compose with it.
const anchor = "pendingMessageCount:session.pendingMessageCount};return success(id,\"get_state\",";
const field = "orbitRunPhaseV1:";

export function withRunPhase(text, version) {
  if (version !== "1.6.1" || text.includes(field)) return text;
  if (text.indexOf(anchor) === -1 || text.indexOf(anchor) !== text.lastIndexOf(anchor)) {
    return text;
  }
  const phase = `${field}session._isEmittingAgentSettled===true?"finalizing":` +
    `session._isEmittingAgentSettled===false&&session.isIdle===true&&` +
    `session.retryAttempt===0&&activeCommands===1&&pendingExtensionRequests.size===0` +
    `?"settled":"busy",`;
  return text.replace(anchor, phase + anchor);
}
