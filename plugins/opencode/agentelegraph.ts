/**
 * OpenCode plugin for `agentelegraph`.
 *
 * 1. `event` (`session.created` / `session.deleted`): pre-registers new sessions via
 *    loopback HTTP `POST /sessions/register` when `AGENTELEGRAPH_LAUNCH_NAME` or a
 *    non-default session title is resolved, synchronizes OpenCode and multiplexer titles,
 *    persists credentials atomically (`0o600`), shows a registration toast, starts the
 *    background listener in `listen` mode, and cleans up listeners and disk state when an
 *    OpenCode session is deleted.
 * 2. `tool.execute.before`: awaits in-flight pre-registration, enforces session-name parity
 *    before `register`, derives a default session title when unset or auto-generated,
 *    preserves cached `mode`, attaches allowlisted mux metadata (`tmux_pane`),
 *    and injects cached `session_secret` across all six
 *    broker tools strictly when the caller omits or matches the cached `session_id`.
 * 3. `tool.execute.after`: caches registration and `wait` credentials, runs a background
 *    secondary MCP `wait` listener in `listen` mode with `DELETE /mcp` teardown, and
 *    displays inbound messages, synthetic broker alerts, and `caller_awareness` summaries.
 */

import type {
  CachedRegistration,
  CallerAwareness,
  PendingWaitContext,
  PluginContext,
  PluginRuntime,
  WaitEnvelope,
} from "./agentelegraph/types.ts";
import {
  loadRegistrationFromDisk,
  persistRegistrationToDisk,
} from "./agentelegraph/state.ts";
import {
  appendAwarenessFooter,
  renderInboundForToast,
  toastTitleForMessages,
} from "./agentelegraph/format.ts";
import { createListenerController } from "./agentelegraph/listener.ts";
import {
  createEventHook,
  createPreRegisterSession,
  createToolExecuteAfterHook,
  createToolExecuteBeforeHook,
} from "./agentelegraph/hooks.ts";

export type {
  CallerAwareness,
  InboundMessage,
  PendingOutboundSummary,
  PlannedMuxCommand,
  WaitEnvelope,
} from "./agentelegraph/types.ts";

export {
  planMuxTitleCommands,
  resolveBrokerBaseUrl,
  resolveBrokerUrl,
} from "./agentelegraph/env.ts";

export { resolveStateFilePath } from "./agentelegraph/state.ts";

export { extractWaitEnvelope } from "./agentelegraph/envelopes.ts";

export {
  formatCallerAwarenessFooter,
  formatDurationSeconds,
  renderInboundForToast,
} from "./agentelegraph/format.ts";

export const AgentelegraphPlugin = async ({ client, directory }: PluginContext) => {
  const registrations = new Map<string, CachedRegistration>();
  const activeListeners = new Map<string, AbortController>();
  const inFlightPreRegistrations = new Map<string, Promise<void>>();
  const pendingWaitContext = new Map<string, PendingWaitContext>();

  const getCachedRegistration = (
    openCodeSessionId: string,
  ): CachedRegistration | undefined => {
    const inMem = registrations.get(openCodeSessionId);
    if (inMem) {
      return inMem;
    }
    const onDisk = loadRegistrationFromDisk(openCodeSessionId);
    if (onDisk) {
      registrations.set(openCodeSessionId, onDisk);
    }
    return onDisk;
  };

  const saveRegistration = (
    openCodeSessionId: string,
    reg: CachedRegistration,
  ): void => {
    registrations.set(openCodeSessionId, reg);
    persistRegistrationToDisk(openCodeSessionId, reg);
  };

  const showRegistrationToast = async (
    reg: CachedRegistration,
    awareness?: CallerAwareness,
  ): Promise<void> => {
    try {
      await client.tui?.showToast?.({
        body: {
          title: "agentelegraph: registered",
          message: appendAwarenessFooter(`${reg.session_id} (${reg.mode})`, awareness),
          variant: "success",
        },
      });
    } catch {
      // Ignore TUI errors in headless mode or if the client method differs.
    }
  };

  const showInboundToast = async (envelope: WaitEnvelope): Promise<void> => {
    if (envelope.messages.length === 0) {
      return;
    }
    try {
      await client.tui?.showToast?.({
        body: {
          title: toastTitleForMessages(envelope.messages),
          message: renderInboundForToast(envelope),
          variant: "info",
        },
      });
    } catch {
      // Ignore TUI errors in headless mode or if the client method differs.
    }
  };

  const { startListener, stopListener } = createListenerController({
    client,
    directory,
    activeListeners,
    saveRegistration,
    showInboundToast,
  });

  const runtime: PluginRuntime = {
    client,
    directory,
    registrations,
    activeListeners,
    inFlightPreRegistrations,
    pendingWaitContext,
    getCachedRegistration,
    saveRegistration,
    showRegistrationToast,
    showInboundToast,
    startListener,
    stopListener,
  };

  const preRegisterSession = createPreRegisterSession(runtime);

  return {
    "tool.execute.before": createToolExecuteBeforeHook(runtime),
    "tool.execute.after": createToolExecuteAfterHook(runtime),
    event: createEventHook(runtime, preRegisterSession),
  };
};

export default AgentelegraphPlugin;
