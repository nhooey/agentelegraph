import type {
  CachedRegistration,
  OpenCodeClient,
  PluginRuntimeOptions,
  WaitEnvelope,
} from "./types.ts";
import { jsonHeaders, parseJsonSafe, readEnv, resolveBrokerBaseUrl } from "./env.ts";
import { extractWaitEnvelope } from "./envelopes.ts";
import { renderInboundForToast } from "./format.ts";

export interface ListenerControllerDeps {
  readonly client: OpenCodeClient;
  readonly directory?: string;
  readonly options: Required<PluginRuntimeOptions>;
  readonly activeListeners: Map<string, AbortController>;
  saveRegistration(openCodeSessionId: string, reg: CachedRegistration): void;
  showInboundToast(envelope: WaitEnvelope): Promise<void>;
}

export interface ListenerController {
  startListener(openCodeSessionId: string, reg: CachedRegistration): void;
  stopListener(openCodeSessionId: string): void;
}

const TERMINAL_HTTP_STATUSES = new Set([401, 403, 404]);

export function isTerminalWaitStatus(status: number): boolean {
  return TERMINAL_HTTP_STATUSES.has(status);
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

export async function cancelWaiterBestEffort(
  reg: CachedRegistration,
  cleanExit: boolean,
  timeoutMs: number,
): Promise<void> {
  try {
    await fetch(`${resolveBrokerBaseUrl()}/waiters/cancel`, {
      method: "POST",
      headers: jsonHeaders(),
      body: JSON.stringify({
        session_id: reg.session_id,
        session_secret: reg.session_secret,
        clean_exit: cleanExit,
      }),
      signal: AbortSignal.timeout(timeoutMs),
    });
  } catch {
    // Best-effort waiter cancellation.
  }
}

export function createListenerController(deps: ListenerControllerDeps): ListenerController {
  const { client, directory, options, activeListeners, saveRegistration, showInboundToast } = deps;

  const stopListener = (openCodeSessionId: string): void => {
    const existing = activeListeners.get(openCodeSessionId);
    if (existing) {
      existing.abort();
      activeListeners.delete(openCodeSessionId);
    }
  };

  const startListener = (openCodeSessionId: string, initialReg: CachedRegistration): void => {
    stopListener(openCodeSessionId);
    const controller = new AbortController();
    activeListeners.set(openCodeSessionId, controller);
    const { signal } = controller;
    const reg: CachedRegistration = { ...initialReg };

    void (async () => {
      let retryDelayMs = options.initialRetryDelayMs;
      const backoffOnce = async () => {
        await sleepWithAbort(retryDelayMs, signal);
        retryDelayMs = Math.min(retryDelayMs * 2, options.maxRetryDelayMs);
      };

      try {
        while (!signal.aborted) {
          const waitUrl = `${resolveBrokerBaseUrl()}/messages/wait`;
          const waitPayload: Record<string, unknown> = {
            session_id: reg.session_id,
            session_secret: reg.session_secret,
            timeout_seconds: options.pollTimeoutSeconds,
            vendor: "opencode",
            mode: reg.mode,
          };
          const workspace = directory?.trim() || readEnv("PWD") || "";
          if (workspace.length > 0) {
            waitPayload.workspace = workspace;
          }

          let res: Response;
          const timeoutSignal = AbortSignal.timeout(options.waitFetchTimeoutMs);
          const waitSignal = AbortSignal.any([signal, timeoutSignal]);
          try {
            res = await fetch(waitUrl, {
              method: "POST",
              headers: jsonHeaders(),
              body: JSON.stringify(waitPayload),
              signal: waitSignal,
            });
          } catch {
            if (signal.aborted) {
              break;
            }
            await backoffOnce();
            continue;
          }

          if (!res.ok) {
            await res.text().catch(() => undefined);
            if (isTerminalWaitStatus(res.status)) {
              break;
            }
            await backoffOnce();
            continue;
          }

          const envelope = extractWaitEnvelope(parseJsonSafe(await res.text().catch(() => "")));
          if (!envelope) {
            await backoffOnce();
            continue;
          }

          if (envelope.session_secret && envelope.session_secret !== reg.session_secret) {
            reg.session_secret = envelope.session_secret;
            saveRegistration(openCodeSessionId, { ...reg });
          }

          if (envelope.broker_restarting) {
            await backoffOnce();
            continue;
          }
          if (signal.aborted || envelope.cancelled) {
            break;
          }

          retryDelayMs = options.initialRetryDelayMs;
          if (envelope.messages.length > 0) {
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
        }
      } finally {
        if (activeListeners.get(openCodeSessionId) === controller) {
          activeListeners.delete(openCodeSessionId);
        }
      }
    })();
  };

  return { startListener, stopListener };
}
