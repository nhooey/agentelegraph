/**
 * OpenCode V2 plugin for `agentelegraph` (`{ id, setup }`, with V1 `AgentelegraphPlugin`
 * factory retained for compatibility).
 *
 * 1. `ctx.event.subscribe` (`session.created` / `session.deleted`): pre-registers new
 *    sessions via loopback HTTP `POST /sessions/register` when `AGENTELEGRAPH_LAUNCH_NAME`
 *    or a non-default session title is resolved, synchronizes OpenCode and multiplexer
 *    titles, persists credentials atomically (`0o600`), shows a registration toast, starts
 *    the background listener in `listen` mode, and cleans up listeners and disk state when
 *    an OpenCode session is deleted.
 * 2. `ctx.tool.hook("execute.before")`: awaits in-flight pre-registration, enforces
 *    session-name parity before `register`, derives a default session title when unset or
 *    auto-generated, preserves cached `mode`, attaches allowlisted mux metadata (`tmux_pane`),
 *    and injects cached `session_secret` across all six broker tools strictly when the
 *    caller omits or matches the cached `session_id`.
 * 3. `ctx.tool.hook("execute.after")`: caches registration and `wait` credentials, runs a
 *    background secondary MCP `wait` listener in `listen` mode with `DELETE /mcp` teardown,
 *    and displays inbound messages, synthetic broker alerts, and `caller_awareness`
 *    summaries.
 */

import type {
  CachedRegistration,
  CallerAwareness,
  OpenCodeClient,
  OpenCodeSession,
  OpenCodeV2PluginContext,
  OpenCodeV2PluginDefinition,
  PendingWaitContext,
  PluginContext,
  PluginEvent,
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
  OpenCodeV2PluginContext,
  OpenCodeV2PluginDefinition,
  OpenCodeV2ToolAfterEvent,
  OpenCodeV2ToolBeforeEvent,
  PendingOutboundSummary,
  PlannedMuxCommand,
  WaitEnvelope,
} from "./agentelegraph/types.ts";

import {
  classifyBrokerTool,
  hasControlCharacter,
  normalizeSafeMetadataValue,
  planMuxTitleCommands,
  resolveBrokerBaseUrl,
  resolveBrokerUrl,
} from "./agentelegraph/env.ts";

export {
  hasControlCharacter,
  normalizeSafeMetadataValue,
  planMuxTitleCommands,
  resolveBrokerBaseUrl,
  resolveBrokerUrl,
};

export { resolveStateFilePath } from "./agentelegraph/state.ts";

export { extractWaitEnvelope } from "./agentelegraph/envelopes.ts";

export {
  formatCallerAwarenessFooter,
  formatDurationSeconds,
  renderInboundForToast,
} from "./agentelegraph/format.ts";

function buildPluginRuntime({ client, directory }: PluginContext): PluginRuntime {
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

  return {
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
}

function normalizeV2Session(
  raw: OpenCodeSession | { data?: OpenCodeSession } | undefined,
): OpenCodeSession | undefined {
  if (!raw || typeof raw !== "object") {
    return undefined;
  }
  if ("data" in raw && raw.data && typeof raw.data === "object") {
    return raw.data;
  }
  if ("id" in raw && typeof raw.id === "string") {
    return raw;
  }
  return undefined;
}

function createV2ClientAdapter(ctx: OpenCodeV2PluginContext): OpenCodeClient {
  return {
    session: {
      async get({ path }) {
        const res = await ctx.session.get({ sessionID: path.id });
        return { data: normalizeV2Session(res) };
      },
      async update({ path, body }) {
        await ctx.session.update({ sessionID: path.id, title: body.title });
      },
      async promptAsync({ path, body }) {
        const text = body.parts.map((part) => part.text).join("\n");
        if (typeof ctx.session.prompt === "function") {
          await ctx.session.prompt({ sessionID: path.id, text });
          return;
        }
        if (typeof ctx.session.synthetic === "function") {
          await ctx.session.synthetic({ sessionID: path.id, text });
          return;
        }
        throw new Error(
          "OpenCode V2 session domain lacks prompt and synthetic delivery methods",
        );
      },
    },
    tui: ctx.tui,
  };
}

export const AgentelegraphPlugin = async (context: PluginContext) => {
  const runtime = buildPluginRuntime(context);
  const preRegisterSession = createPreRegisterSession(runtime);

  return {
    "tool.execute.before": createToolExecuteBeforeHook(runtime),
    "tool.execute.after": createToolExecuteAfterHook(runtime),
    event: createEventHook(runtime, preRegisterSession),
  };
};

export const AgentelegraphV2Plugin: OpenCodeV2PluginDefinition = {
  id: "agentelegraph",
  async setup(ctx: OpenCodeV2PluginContext) {
    let closed = false;
    const baseRuntime = buildPluginRuntime({
      client: createV2ClientAdapter(ctx),
      directory: ctx.location?.directory,
    });
    const runtime: PluginRuntime = {
      ...baseRuntime,
      startListener(openCodeSessionId, reg) {
        if (closed) {
          return;
        }
        baseRuntime.startListener(openCodeSessionId, reg);
      },
    };
    const preRegisterSession = createPreRegisterSession(runtime);
    const toolBefore = createToolExecuteBeforeHook(runtime);
    const toolAfter = createToolExecuteAfterHook(runtime);
    const onEvent = createEventHook(runtime, preRegisterSession);

    await ctx.tool.hook("execute.before", async (event) => {
      if (!classifyBrokerTool(event.tool)) {
        return;
      }
      const args =
        event.input && typeof event.input === "object" && !Array.isArray(event.input)
          ? { ...event.input }
          : {};
      const output = { args };
      await toolBefore(
        {
          tool: event.tool,
          sessionID: event.sessionID,
          callID: event.id,
        },
        output,
      );
      event.input = output.args;
    });

    await ctx.tool.hook("execute.after", async (event) => {
      if (!classifyBrokerTool(event.tool)) {
        return;
      }
      if (event.status === "error") {
        runtime.pendingWaitContext.delete(event.id);
        return;
      }
      await toolAfter(
        {
          tool: event.tool,
          sessionID: event.sessionID,
          callID: event.id,
        },
        { output: event.result },
      );
    });

    let activeIterator: AsyncIterator<PluginEvent> | undefined;

    if (typeof ctx.event?.subscribe === "function") {
      void (async () => {
        let iterator: AsyncIterator<PluginEvent> | undefined;
        try {
          const stream = await ctx.event?.subscribe({
            types: ["session.created", "session.deleted"],
          });
          if (!stream) {
            return;
          }
          iterator = stream[Symbol.asyncIterator]();
          if (closed) {
            return;
          }
          activeIterator = iterator;
          while (!closed) {
            const next = await iterator.next();
            if (next.done || closed) {
              break;
            }
            try {
              await onEvent({ event: next.value });
            } catch {
              // Isolate single-event errors so the subscription stays active.
            }
          }
        } catch {
          // Ignore stream closure errors during plugin reload or shutdown.
        } finally {
          if (activeIterator === iterator) {
            activeIterator = undefined;
          }
          try {
            await iterator?.return?.();
          } catch {
            // Best-effort iterator teardown.
          }
        }
      })();
    }

    return () => {
      closed = true;
      for (const sessionId of runtime.activeListeners.keys()) {
        runtime.stopListener(sessionId);
      }
      runtime.pendingWaitContext.clear();
      void activeIterator?.return?.()?.catch(() => undefined);
    };
  },
};

export default AgentelegraphV2Plugin;
