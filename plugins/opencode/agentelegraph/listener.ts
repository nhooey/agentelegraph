import type {
  CachedRegistration,
  EnvelopeTransition,
  ListenerBackoff,
  ListenerState,
  OpenCodeClient,
  WaitEnvelope,
} from "./types.ts";
import {
  DEFAULT_BROKER_URL,
  LISTENER_INITIAL_RETRY_DELAY_MS,
  LISTENER_MAX_CONSECUTIVE_FAILURES,
  LISTENER_MAX_RETRY_DELAY_MS,
  LISTENER_POLL_TIMEOUT_SECONDS,
  MCP_TEARDOWN_TIMEOUT_MS,
} from "./types.ts";
import { parseJsonSafe, resolveBrokerUrl } from "./env.ts";
import { extractWaitEnvelope } from "./envelopes.ts";
import { renderInboundForToast } from "./format.ts";

export interface ListenerControllerDeps {
  readonly client: OpenCodeClient;
  readonly directory?: string;
  readonly activeListeners: Map<string, AbortController>;
  saveRegistration(openCodeSessionId: string, reg: CachedRegistration): void;
  showInboundToast(envelope: WaitEnvelope): Promise<void>;
}

export interface ListenerController {
  startListener(openCodeSessionId: string, reg: CachedRegistration): void;
  stopListener(openCodeSessionId: string): void;
}

export function initialBackoff(): ListenerBackoff {
  return {
    consecutiveFailures: 0,
    retryDelayMs: LISTENER_INITIAL_RETRY_DELAY_MS,
  };
}

export function initialListenerState(): ListenerState {
  return {
    kind: "disconnected",
    nextRpcId: 2,
    backoff: initialBackoff(),
  };
}

export function onConnected(
  state: Extract<ListenerState, { kind: "disconnected" }>,
  mcpSessionId: string,
): ListenerState {
  return {
    kind: "connected",
    mcpSessionId,
    nextRpcId: state.nextRpcId,
    backoff: state.backoff,
  };
}

export function onFailure(state: ListenerState, aborted: boolean): ListenerState {
  if (aborted || state.kind === "stopped") {
    return { kind: "stopped" };
  }
  const nextFailures = state.backoff.consecutiveFailures + 1;
  if (nextFailures > LISTENER_MAX_CONSECUTIVE_FAILURES) {
    return { kind: "stopped" };
  }
  const delayMs = state.backoff.retryDelayMs;
  const nextRetryDelayMs = Math.min(delayMs * 2, LISTENER_MAX_RETRY_DELAY_MS);
  return {
    kind: "backing_off",
    nextRpcId: state.nextRpcId,
    delayMs,
    backoff: {
      consecutiveFailures: nextFailures,
      retryDelayMs: nextRetryDelayMs,
    },
  };
}

export function onBackoffElapsed(
  state: Extract<ListenerState, { kind: "backing_off" }>,
  aborted: boolean,
): ListenerState {
  if (aborted) {
    return { kind: "stopped" };
  }
  return {
    kind: "disconnected",
    nextRpcId: state.nextRpcId,
    backoff: state.backoff,
  };
}

export function onEnvelope(
  state: Extract<ListenerState, { kind: "connected" }>,
  envelope: WaitEnvelope,
  aborted: boolean,
): EnvelopeTransition {
  const updatedSecret = envelope.session_secret;
  if (envelope.broker_restarting) {
    return {
      nextState: onFailure(state, aborted),
      updatedSecret,
      deliverMessages: false,
    };
  }
  if (aborted || envelope.cancelled) {
    return {
      nextState: { kind: "stopped" },
      updatedSecret,
      deliverMessages: false,
    };
  }
  return {
    nextState: {
      kind: "connected",
      mcpSessionId: state.mcpSessionId,
      nextRpcId: state.nextRpcId,
      backoff: initialBackoff(),
    },
    updatedSecret,
    deliverMessages: envelope.messages.length > 0,
  };
}

export async function parseMcpResponseBody(res: Response): Promise<unknown> {
  const text = await res.text();
  const contentType = res.headers.get("content-type") ?? "";
  if (contentType.includes("text/event-stream")) {
    let lastParsed: unknown;
    for (const line of text.split(/\r?\n/)) {
      if (line.startsWith("data:")) {
        const data = line.slice(5).trim();
        if (data.length > 0) {
          const parsed = parseJsonSafe(data);
          if (parsed !== undefined) {
            lastParsed = parsed;
          }
        }
      }
    }
    return lastParsed;
  }
  return parseJsonSafe(text);
}

export async function sleepWithAbort(ms: number, signal: AbortSignal): Promise<void> {
  if (signal.aborted) {
    return;
  }
  await new Promise<void>((resolve) => {
    const timer = setTimeout(() => {
      signal.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    const onAbort = () => {
      clearTimeout(timer);
      resolve();
    };
    signal.addEventListener("abort", onAbort, { once: true });
  });
}

export async function openMcpListenerSession(
  brokerUrl: string,
  signal: AbortSignal,
): Promise<string | undefined> {
  const initRes = await fetch(brokerUrl, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      Accept: "application/json, text/event-stream",
    },
    body: JSON.stringify({
      jsonrpc: "2.0",
      id: 1,
      method: "initialize",
      params: {
        protocolVersion: "2025-03-26",
        capabilities: {},
        clientInfo: { name: "agentelegraph-opencode-plugin", version: "0.1.0" },
      },
    }),
    signal,
  });
  if (!initRes.ok) {
    return undefined;
  }
  const mcpSessionId = initRes.headers.get("mcp-session-id") ?? undefined;
  await initRes.text().catch(() => undefined);

  const headers: Record<string, string> = {
    "Content-Type": "application/json",
    Accept: "application/json, text/event-stream",
  };
  if (mcpSessionId) {
    headers["mcp-session-id"] = mcpSessionId;
  }
  await fetch(brokerUrl, {
    method: "POST",
    headers,
    body: JSON.stringify({
      jsonrpc: "2.0",
      method: "notifications/initialized",
    }),
    signal,
  }).catch(() => undefined);

  return mcpSessionId;
}

export async function closeMcpListenerSession(
  brokerUrl: string,
  mcpSessionId: string,
): Promise<void> {
  try {
    await fetch(brokerUrl, {
      method: "DELETE",
      headers: {
        "mcp-session-id": mcpSessionId,
      },
      signal: AbortSignal.timeout(MCP_TEARDOWN_TIMEOUT_MS),
    });
  } catch {
    // Best-effort MCP session teardown.
  }
}

export function createListenerController(deps: ListenerControllerDeps): ListenerController {
  const { client, directory, activeListeners, saveRegistration, showInboundToast } = deps;

  const stopListener = (openCodeSessionId: string): void => {
    const existing = activeListeners.get(openCodeSessionId);
    if (existing) {
      existing.abort();
      activeListeners.delete(openCodeSessionId);
    }
  };

  const startListener = (openCodeSessionId: string, reg: CachedRegistration): void => {
    stopListener(openCodeSessionId);
    const controller = new AbortController();
    activeListeners.set(openCodeSessionId, controller);
    const { signal } = controller;
    const brokerUrl = resolveBrokerUrl() || DEFAULT_BROKER_URL;

    void (async () => {
      let state: ListenerState = initialListenerState();
      let openMcpSessionId: string | undefined;

      const teardownOpenSession = async () => {
        const toClose = openMcpSessionId;
        openMcpSessionId = undefined;
        if (toClose) {
          await closeMcpListenerSession(brokerUrl, toClose);
        }
      };

      try {
        while (state.kind !== "stopped" && !signal.aborted) {
          switch (state.kind) {
            case "disconnected": {
              await teardownOpenSession();
              try {
                const mcpSessionId = await openMcpListenerSession(brokerUrl, signal);
                if (mcpSessionId) {
                  openMcpSessionId = mcpSessionId;
                  state = onConnected(state, mcpSessionId);
                } else {
                  state = onFailure(state, signal.aborted);
                }
              } catch {
                state = onFailure(state, signal.aborted);
              }
              break;
            }

            case "backing_off": {
              await teardownOpenSession();
              await sleepWithAbort(state.delayMs, signal);
              state = onBackoffElapsed(state, signal.aborted);
              break;
            }

            case "connected": {
              const rpcId = state.nextRpcId;
              const nextConnected: Extract<ListenerState, { kind: "connected" }> = {
                ...state,
                nextRpcId: rpcId + 1,
              };
              try {
                const waitArgs: Record<string, unknown> = {
                  session_id: reg.session_id,
                  session_secret: reg.session_secret,
                  timeout_seconds: LISTENER_POLL_TIMEOUT_SECONDS,
                  vendor: "opencode",
                  mode: reg.mode,
                };
                if (directory && directory.trim().length > 0) {
                  waitArgs.workspace = directory.trim();
                }

                const res = await fetch(brokerUrl, {
                  method: "POST",
                  headers: {
                    "Content-Type": "application/json",
                    Accept: "application/json, text/event-stream",
                    "mcp-session-id": state.mcpSessionId,
                  },
                  body: JSON.stringify({
                    jsonrpc: "2.0",
                    id: rpcId,
                    method: "tools/call",
                    params: {
                      name: "wait",
                      arguments: waitArgs,
                    },
                  }),
                  signal,
                });

                if (!res.ok) {
                  state = onFailure(nextConnected, signal.aborted);
                  break;
                }

                const body = await parseMcpResponseBody(res);
                const envelope = extractWaitEnvelope(body);
                if (!envelope) {
                  state = onFailure(nextConnected, signal.aborted);
                  break;
                }

                const transition = onEnvelope(nextConnected, envelope, signal.aborted);
                if (
                  transition.updatedSecret &&
                  transition.updatedSecret !== reg.session_secret
                ) {
                  reg.session_secret = transition.updatedSecret;
                  saveRegistration(openCodeSessionId, { ...reg });
                }
                state = transition.nextState;

                if (transition.deliverMessages) {
                  await showInboundToast(envelope);
                  const promptText = renderInboundForToast(envelope);
                  try {
                    await client.session?.promptAsync?.({
                      path: { id: openCodeSessionId },
                      body: {
                        parts: [
                          {
                            type: "text",
                            text: `Inbound agentelegraph message(s):\n\n${promptText}`,
                          },
                        ],
                      },
                    });
                  } catch (err) {
                    const detail = err instanceof Error ? err.message : String(err);
                    console.error(
                      `[agentelegraph] promptAsync delivery failed for session ${openCodeSessionId}: ${detail}`,
                    );
                    try {
                      await client.tui?.showToast?.({
                        body: {
                          title: "agentelegraph: delivery failed",
                          message: `Failed to deliver inbound message (${detail}):\n${promptText}`,
                          variant: "error",
                        },
                      });
                    } catch {
                      // Best-effort TUI fallback when promptAsync fails.
                    }
                  }
                }
              } catch {
                state = onFailure(nextConnected, signal.aborted);
              }
              break;
            }
          }
        }
      } finally {
        await teardownOpenSession();
        if (activeListeners.get(openCodeSessionId) === controller) {
          activeListeners.delete(openCodeSessionId);
        }
      }
    })();
  };

  return { startListener, stopListener };
}
