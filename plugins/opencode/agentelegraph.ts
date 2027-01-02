/**
 * OpenCode V2 plugin for `agentelegraph` (`{ id, setup }`, with V1 `AgentelegraphPlugin`
 * factory retained for compatibility).
 *
 * 1. `ctx.event.subscribe` (`session.created` / `session.deleted`): pre-registers new
 *    sessions via loopback HTTP `POST /sessions/register` when `AGENTELEGRAPH_LAUNCH_NAME`
 *    or a non-default session title is resolved, synchronizes OpenCode and
 *    multiplexer/OSC 2 titles, persists Go-parity `0o600` credentials, shows a
 *    registration toast, starts the stateless `POST /messages/wait` listener in `listen`
 *    mode, and cancels waiters and cleans up disk state on session deletion.
 * 2. `ctx.tool.hook("execute.before")`: honors `AGENTELEGRAPH_DISABLE`, awaits in-flight
 *    pre-registration, enforces session-name parity before `register`, derives a default
 *    session title when unset or auto-generated, preserves cached `mode`, attaches
 *    allowlisted mux metadata (`tmux_pane`), and injects cached `session_secret` across
 *    all six broker tools strictly when the caller omits or matches the cached
 *    `session_id`.
 * 3. `ctx.tool.hook("execute.after")`: honors `AGENTELEGRAPH_DISABLE`, caches registration
 *    and `wait` credentials (starting listener and title sync on auto-registering `wait`),
 *    cleans up `pendingWaitContext` on completion or error, and displays TUI toasts when
 *    `display.programmatic_render` is not `never`.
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
  PluginRuntimeOptions,
  WaitEnvelope,
} from "./agentelegraph/types.ts";
import {
  CANCEL_WAITERS_TIMEOUT_MS,
  LISTENER_INITIAL_RETRY_DELAY_MS,
  LISTENER_MAX_RETRY_DELAY_MS,
  LISTENER_POLL_TIMEOUT_SECONDS,
  LISTENER_WAIT_FETCH_GRACE_MS,
  MAX_PENDING_WAIT_CONTEXT,
  PENDING_WAIT_CONTEXT_TTL_MS,
  PLUGIN_VERSION,
} from "./agentelegraph/types.ts";
import {
  classifyBrokerTool,
  formatOsc2Sequence,
  hasControlCharacter,
  isPluginDisabled,
  loadPluginConfig,
  normalizeSafeMetadataValue,
  parseConfigYaml,
  planMuxTitleCommands,
  planTitleSync,
  resolveBrokerBaseUrl,
  resolveBrokerUrl,
  syncTerminalTitleBestEffort,
} from "./agentelegraph/env.ts";
import {
  fnv1a64Hex,
  loadRegistrationFromDisk,
  persistRegistrationToDisk,
  resolveStateFilePath,
  sanitizeStateSessionFilename,
} from "./agentelegraph/state.ts";
import {
  appendAwarenessFooter,
  formatCallerAwarenessFooter,
  formatDurationSeconds,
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
  PluginConfig,
  PluginRuntimeOptions,
  TitleSyncPlan,
  WaitEnvelope,
} from "./agentelegraph/types.ts";

export {
  PLUGIN_VERSION,
  formatOsc2Sequence,
  hasControlCharacter,
  loadPluginConfig,
  normalizeSafeMetadataValue,
  parseConfigYaml,
  planMuxTitleCommands,
  planTitleSync,
  resolveBrokerBaseUrl,
  resolveBrokerUrl,
  syncTerminalTitleBestEffort,
  fnv1a64Hex,
  resolveStateFilePath,
  sanitizeStateSessionFilename,
  formatCallerAwarenessFooter,
  formatDurationSeconds,
  renderInboundForToast,
};

export { extractWaitEnvelope } from "./agentelegraph/envelopes.ts";

function resolveRuntimeOptions(options?: PluginRuntimeOptions): Required<PluginRuntimeOptions> {
  const pollTimeoutSeconds = options?.pollTimeoutSeconds ?? LISTENER_POLL_TIMEOUT_SECONDS;
  return {
    pollTimeoutSeconds,
    waitFetchTimeoutMs:
      options?.waitFetchTimeoutMs ?? pollTimeoutSeconds * 1000 + LISTENER_WAIT_FETCH_GRACE_MS,
    fastFetchTimeoutMs: options?.fastFetchTimeoutMs ?? CANCEL_WAITERS_TIMEOUT_MS,
    initialRetryDelayMs: options?.initialRetryDelayMs ?? LISTENER_INITIAL_RETRY_DELAY_MS,
    maxRetryDelayMs: options?.maxRetryDelayMs ?? LISTENER_MAX_RETRY_DELAY_MS,
    ttyPath: options?.ttyPath ?? "/dev/tty",
  };
}

function buildPluginRuntime(
  { client, directory }: PluginContext,
  rawOptions?: PluginRuntimeOptions,
): PluginRuntime {
  const options = resolveRuntimeOptions(rawOptions);
  const registrations = new Map<string, CachedRegistration>();
  const activeListeners = new Map<string, AbortController>();
  const inFlightPreRegistrations = new Map<string, Promise<void>>();
  const preRegisterControllers = new Map<string, AbortController>();
  const pendingWaitContext = new Map<string, PendingWaitContext>();

  const getCachedRegistration = (openCodeSessionId: string): CachedRegistration | undefined => {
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

  const saveRegistration = (openCodeSessionId: string, reg: CachedRegistration): void => {
    registrations.set(openCodeSessionId, reg);
    persistRegistrationToDisk(openCodeSessionId, reg);
  };

  const showRegistrationToast = async (
    reg: CachedRegistration,
    awareness?: CallerAwareness,
    echoRendered = false,
  ): Promise<void> => {
    if (echoRendered || loadPluginConfig().display.programmaticRender === "never") {
      return;
    }
    try {
      await client.tui?.showToast?.({
        body: {
          title: "agentelegraph: registered",
          message: appendAwarenessFooter(`${reg.session_id} (${reg.mode})`, awareness),
          variant: "success",
        },
      });
    } catch {
      // Ignore TUI errors in headless mode.
    }
  };

  const showInboundToast = async (envelope: WaitEnvelope): Promise<void> => {
    if (
      envelope.messages.length === 0 ||
      loadPluginConfig().display.programmaticRender === "never"
    ) {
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
      // Ignore TUI errors in headless mode.
    }
  };

  const recordPendingWait = (
    callId: string,
    ctx: Omit<PendingWaitContext, "createdAtMs">,
  ): void => {
    const now = Date.now();
    for (const [id, entry] of pendingWaitContext.entries()) {
      if (
        now - entry.createdAtMs > PENDING_WAIT_CONTEXT_TTL_MS ||
        pendingWaitContext.size >= MAX_PENDING_WAIT_CONTEXT
      ) {
        pendingWaitContext.delete(id);
      } else {
        break;
      }
    }
    pendingWaitContext.set(callId, { ...ctx, createdAtMs: now });
  };

  const { startListener, stopListener } = createListenerController({
    client,
    directory,
    options,
    activeListeners,
    saveRegistration,
    showInboundToast,
  });

  return {
    client,
    directory,
    options,
    registrations,
    activeListeners,
    inFlightPreRegistrations,
    preRegisterControllers,
    pendingWaitContext,
    getCachedRegistration,
    saveRegistration,
    showRegistrationToast,
    showInboundToast,
    startListener,
    stopListener,
    recordPendingWait,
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
  return "id" in raw && typeof raw.id === "string" ? raw : undefined;
}

function createV2ClientAdapter(ctx: OpenCodeV2PluginContext): OpenCodeClient {
  return {
    session: {
      async get({ path }) {
        return { data: normalizeV2Session(await ctx.session.get({ sessionID: path.id })) };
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

export const AgentelegraphPlugin = async (
  context: PluginContext,
  options?: PluginRuntimeOptions,
) => {
  const runtime = buildPluginRuntime(context, options);
  const preRegisterSession = createPreRegisterSession(runtime);

  return {
    "tool.execute.before": createToolExecuteBeforeHook(runtime),
    "tool.execute.after": createToolExecuteAfterHook(runtime),
    event: createEventHook(runtime, preRegisterSession),
  };
};

export const AgentelegraphV2Plugin: OpenCodeV2PluginDefinition = {
  id: "agentelegraph",
  async setup(ctx: OpenCodeV2PluginContext, options?: PluginRuntimeOptions) {
    let closed = false;
    const baseRuntime = buildPluginRuntime(
      { client: createV2ClientAdapter(ctx), directory: ctx.location?.directory },
      options,
    );
    const runtime: PluginRuntime = {
      ...baseRuntime,
      startListener(openCodeSessionId, reg) {
        if (!closed) {
          baseRuntime.startListener(openCodeSessionId, reg);
        }
      },
    };
    const preRegisterSession = createPreRegisterSession(runtime);
    const toolBefore = createToolExecuteBeforeHook(runtime);
    const toolAfter = createToolExecuteAfterHook(runtime);
    const onEvent = createEventHook(runtime, preRegisterSession);

    await ctx.tool.hook("execute.before", async (event) => {
      if (isPluginDisabled() || !classifyBrokerTool(event.tool)) {
        return;
      }
      const args =
        event.input && typeof event.input === "object" && !Array.isArray(event.input)
          ? { ...event.input }
          : {};
      const output = { args };
      await toolBefore({ tool: event.tool, sessionID: event.sessionID, callID: event.id }, output);
      event.input = output.args;
    });

    await ctx.tool.hook("execute.after", async (event) => {
      if (!classifyBrokerTool(event.tool)) {
        return;
      }
      try {
        if (isPluginDisabled() || (event.status !== undefined && event.status !== "completed")) {
          return;
        }
        await toolAfter(
          { tool: event.tool, sessionID: event.sessionID, callID: event.id },
          { output: event.result, error: event.error },
        );
      } finally {
        runtime.pendingWaitContext.delete(event.id);
      }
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
      for (const controller of runtime.preRegisterControllers.values()) {
        controller.abort();
      }
      runtime.preRegisterControllers.clear();
      for (const sessionId of runtime.activeListeners.keys()) {
        runtime.stopListener(sessionId);
      }
      runtime.pendingWaitContext.clear();
      void activeIterator?.return?.()?.catch(() => undefined);
    };
  },
};

export default AgentelegraphV2Plugin;
