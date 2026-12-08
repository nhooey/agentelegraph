/**
 * OpenCode plugin for `agentelegraph`.
 *
 * 1. `tool.execute.before`: enforces session-name parity before `register`, derives a
 *    default session title when unset, and auto-populates `vendor`, `workspace`, `mode`,
 *    and cached `session_secret`.
 * 2. `tool.execute.after`: caches registration credentials, runs a background secondary
 *    MCP `wait_for_message` listener in `listen` mode, and displays inbound messages
 *    programmatically via an OpenCode TUI toast (preferring broker `rendered_plain`).
 * 3. `event`: cleans up background listeners when an OpenCode session is deleted.
 */

interface ToolExecuteBeforeInput {
  tool: string;
  sessionID: string;
  callID: string;
}

interface ToolExecuteBeforeOutput {
  args: Record<string, unknown>;
}

interface ToolExecuteAfterInput {
  tool: string;
  sessionID: string;
  callID: string;
}

interface ToolExecuteAfterOutput {
  title?: string;
  output?: unknown;
  metadata?: unknown;
}

interface PluginEvent {
  type?: string;
  properties?: {
    sessionID?: string;
    info?: { id?: string };
  };
}

interface OpenCodeSession {
  id: string;
  title?: string;
}

interface OpenCodeTuiClient {
  showToast?(params: {
    body: {
      title?: string;
      message: string;
      variant?: "info" | "success" | "warning" | "error";
    };
  }): Promise<unknown>;
}

interface OpenCodeClient {
  session: {
    get(params: { path: { id: string } }): Promise<{ data?: OpenCodeSession }>;
    update(params: {
      path: { id: string };
      body: { title: string };
    }): Promise<unknown>;
    promptAsync?(params: {
      path: { id: string };
      body: {
        parts: Array<{ type: "text"; text: string }>;
      };
    }): Promise<unknown>;
  };
  tui?: OpenCodeTuiClient;
}

interface PluginContext {
  client: OpenCodeClient;
  directory?: string;
}

interface InboundMessage {
  id: number;
  from_session: string;
  thread_id?: string | null;
  body: string;
}

type RegisterMode = "listen" | "on-demand" | "send-only";

interface CachedRegistration {
  session_id: string;
  session_secret: string;
  mode: RegisterMode;
}

interface WaitEnvelope {
  messages: InboundMessage[];
  rendered_plain?: string;
  rendered?: string;
  timed_out?: boolean;
  cancelled?: boolean;
  broker_restarting?: boolean;
  session_secret?: string;
}

const DEFAULT_BROKER_URL = "http://127.0.0.1:7337/mcp";
const LISTENER_POLL_TIMEOUT_SECONDS = 60;
const LISTENER_INITIAL_RETRY_DELAY_MS = 500;
const LISTENER_MAX_RETRY_DELAY_MS = 15_000;
const LISTENER_MAX_CONSECUTIVE_FAILURES = 20;

function readEnv(key: string): string | undefined {
  try {
    const env = (globalThis as { process?: { env?: Record<string, string | undefined> } })
      .process?.env;
    const raw = env?.[key]?.trim();
    return raw && raw.length > 0 ? raw : undefined;
  } catch {
    return undefined;
  }
}

function parseEnvBool(key: string, defaultValue: boolean): boolean {
  const raw = readEnv(key)?.toLowerCase();
  if (raw === "false" || raw === "0" || raw === "no" || raw === "off") {
    return false;
  }
  if (raw === "true" || raw === "1" || raw === "yes" || raw === "on") {
    return true;
  }
  return defaultValue;
}

async function runBestEffortCommand(program: string, args: string[]): Promise<void> {
  try {
    const bun = (
      globalThis as {
        Bun?: {
          spawn?: (
            cmd: string[],
            opts?: { stdin?: string; stdout?: string; stderr?: string },
          ) => { exited?: Promise<unknown> };
        };
      }
    ).Bun;
    if (bun?.spawn) {
      const proc = bun.spawn([program, ...args], {
        stdin: "ignore",
        stdout: "ignore",
        stderr: "ignore",
      });
      await proc.exited?.catch(() => undefined);
      return;
    }
    const { execFile } = await import("node:child_process");
    await new Promise<void>((resolve) => {
      try {
        execFile(program, args, () => resolve());
      } catch {
        resolve();
      }
    });
  } catch {
    // Strictly best-effort: missing binaries or IPC failures never break tool execution.
  }
}

async function syncMuxTitleBestEffort(title: string): Promise<void> {
  const trimmed = title.trim();
  if (!trimmed || !parseEnvBool("AGENTELEGRAPH_LAUNCH_SYNC_MUX_TITLE", true)) {
    return;
  }
  const cmuxSurfaceId = readEnv("CMUX_SURFACE_ID");
  if (cmuxSurfaceId) {
    await runBestEffortCommand("cmux", ["rename-tab", "--surface", cmuxSurfaceId, trimmed]);
    if (parseEnvBool("AGENTELEGRAPH_LAUNCH_SYNC_CMUX_WORKSPACE", false)) {
      await runBestEffortCommand("cmux", ["rename-workspace", trimmed]);
    }
    return;
  }
  if (readEnv("TMUX")) {
    await runBestEffortCommand("tmux", ["rename-window", trimmed]);
  }
}

function normalizeRegisterMode(raw: unknown): RegisterMode | undefined {
  if (raw === "listen" || raw === "on-demand" || raw === "send-only") {
    return raw;
  }
  return undefined;
}

function resolveLaunchMode(): RegisterMode {
  return normalizeRegisterMode(readEnv("AGENTELEGRAPH_LAUNCH_MODE")) ?? "listen";
}

function resolveBrokerUrl(): string {
  const explicit = readEnv("AGENTELEGRAPH_URL");
  if (explicit) {
    return explicit;
  }
  const host = readEnv("AGENTELEGRAPH_HOST") ?? "127.0.0.1";
  const port = readEnv("AGENTELEGRAPH_PORT") ?? "7337";
  const path = readEnv("AGENTELEGRAPH_MCP_PATH") ?? "/mcp";
  const normalizedPath = path.startsWith("/") ? path : `/${path}`;
  return `http://${host}:${port}${normalizedPath}`;
}

function pathBasename(dirPath: string | undefined): string {
  if (!dirPath) {
    return "";
  }
  const trimmed = dirPath.trim().replace(/[\\/]+$/, "");
  if (!trimmed) {
    return "";
  }
  const idx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  return idx >= 0 ? trimmed.slice(idx + 1) : trimmed;
}

function isRegisterTool(toolName: string): boolean {
  return (
    toolName === "register" ||
    toolName.endsWith("__register") ||
    toolName.endsWith("_register") ||
    toolName.endsWith(":register") ||
    toolName.endsWith("/register")
  );
}

function isWaitForMessageTool(toolName: string): boolean {
  return (
    toolName === "wait_for_message" ||
    toolName.endsWith("__wait_for_message") ||
    toolName.endsWith("_wait_for_message") ||
    toolName.endsWith(":wait_for_message") ||
    toolName.endsWith("/wait_for_message")
  );
}

function parseJsonSafe(raw: string): unknown {
  try {
    return JSON.parse(raw);
  } catch {
    return undefined;
  }
}

function isInboundMessage(value: unknown): value is InboundMessage {
  if (typeof value !== "object" || value === null) {
    return false;
  }
  const record = value as Record<string, unknown>;
  return (
    typeof record.id === "number" &&
    typeof record.from_session === "string" &&
    typeof record.body === "string"
  );
}

function unwrapEnvelopeMatching(
  raw: unknown,
  predicate: (obj: Record<string, unknown>) => boolean,
): Record<string, unknown> | undefined {
  if (typeof raw === "string") {
    const parsed = parseJsonSafe(raw);
    return parsed !== undefined ? unwrapEnvelopeMatching(parsed, predicate) : undefined;
  }
  if (Array.isArray(raw)) {
    for (const block of raw) {
      if (typeof block === "object" && block !== null) {
        const text = (block as Record<string, unknown>).text;
        if (typeof text === "string") {
          const inner = unwrapEnvelopeMatching(text, predicate);
          if (inner) {
            return inner;
          }
        }
      }
    }
    return undefined;
  }
  if (typeof raw === "object" && raw !== null) {
    const obj = raw as Record<string, unknown>;
    if (predicate(obj)) {
      return obj;
    }
    if (Array.isArray(obj.content)) {
      return unwrapEnvelopeMatching(obj.content, predicate);
    }
    if (typeof obj.result === "object" && obj.result !== null) {
      return unwrapEnvelopeMatching(obj.result, predicate);
    }
  }
  return undefined;
}

function extractWaitEnvelope(rawOutput: unknown): WaitEnvelope | undefined {
  const envelope = unwrapEnvelopeMatching(rawOutput, (obj) => Array.isArray(obj.messages));
  if (!envelope || !Array.isArray(envelope.messages)) {
    return undefined;
  }
  const messages = envelope.messages.filter(isInboundMessage);
  const rendered_plain =
    typeof envelope.rendered_plain === "string" && envelope.rendered_plain.trim().length > 0
      ? envelope.rendered_plain
      : undefined;
  const rendered =
    typeof envelope.rendered === "string" && envelope.rendered.trim().length > 0
      ? envelope.rendered
      : undefined;
  const session_secret =
    typeof envelope.session_secret === "string" && envelope.session_secret.trim().length > 0
      ? envelope.session_secret.trim()
      : undefined;
  return {
    messages,
    rendered_plain,
    rendered,
    timed_out: envelope.timed_out === true,
    cancelled: envelope.cancelled === true,
    broker_restarting: envelope.broker_restarting === true,
    session_secret,
  };
}

function extractRegistration(rawOutput: unknown): CachedRegistration | undefined {
  const envelope = unwrapEnvelopeMatching(
    rawOutput,
    (obj) => typeof obj.session_secret === "string" && typeof obj.session === "object",
  );
  if (!envelope) {
    return undefined;
  }
  const session = envelope.session as Record<string, unknown> | null | undefined;
  const sessionId =
    typeof session?.session_id === "string" ? session.session_id.trim() : "";
  const sessionSecret =
    typeof envelope.session_secret === "string" ? envelope.session_secret.trim() : "";
  if (!sessionId || !sessionSecret) {
    return undefined;
  }
  const mode = normalizeRegisterMode(envelope.mode) ?? "listen";
  return {
    session_id: sessionId,
    session_secret: sessionSecret,
    mode,
  };
}

function formatInboundPlain(msg: InboundMessage): string {
  const thread = typeof msg.thread_id === "string" ? msg.thread_id.trim() : "";
  if (thread) {
    return `📩 ❮❮❮ 🤖·${msg.from_session}  🧵·"${thread}"  🔖·${msg.id}\n${msg.body}`;
  }
  return `📩 ❮❮❮ 🤖·${msg.from_session}  🔖·${msg.id}\n${msg.body}`;
}

function renderInboundForToast(envelope: WaitEnvelope): string {
  return envelope.rendered_plain ?? envelope.messages.map(formatInboundPlain).join("\n");
}

function toastTitleForMessages(messages: InboundMessage[]): string {
  return messages.length === 1
    ? `agentelegraph: message from ${messages[0].from_session}`
    : `agentelegraph: ${messages.length} messages`;
}

async function parseMcpResponseBody(res: Response): Promise<unknown> {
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

async function sleepWithAbort(ms: number, signal: AbortSignal): Promise<void> {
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

async function openMcpListenerSession(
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

export const AgentelegraphPlugin = async ({ client, directory }: PluginContext) => {
  const registrations = new Map<string, CachedRegistration>();
  const activeListeners = new Map<string, AbortController>();

  const stopListener = (openCodeSessionId: string) => {
    const existing = activeListeners.get(openCodeSessionId);
    if (existing) {
      existing.abort();
      activeListeners.delete(openCodeSessionId);
    }
  };

  const showInboundToast = async (envelope: WaitEnvelope) => {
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

  const startListener = (openCodeSessionId: string, reg: CachedRegistration) => {
    stopListener(openCodeSessionId);
    const controller = new AbortController();
    activeListeners.set(openCodeSessionId, controller);
    const { signal } = controller;
    const brokerUrl = resolveBrokerUrl() || DEFAULT_BROKER_URL;

    void (async () => {
      let mcpSessionId: string | undefined;
      let nextRpcId = 2;
      let retryDelayMs = LISTENER_INITIAL_RETRY_DELAY_MS;
      let consecutiveFailures = 0;

      const waitBeforeRetry = async (): Promise<boolean> => {
        consecutiveFailures += 1;
        if (consecutiveFailures > LISTENER_MAX_CONSECUTIVE_FAILURES) {
          return false;
        }
        await sleepWithAbort(retryDelayMs, signal);
        retryDelayMs = Math.min(retryDelayMs * 2, LISTENER_MAX_RETRY_DELAY_MS);
        return !signal.aborted;
      };

      while (!signal.aborted) {
        try {
          if (!mcpSessionId) {
            mcpSessionId = await openMcpListenerSession(brokerUrl, signal);
            if (!mcpSessionId) {
              if (!(await waitBeforeRetry())) {
                break;
              }
              continue;
            }
          }

          const rpcId = nextRpcId++;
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
              "mcp-session-id": mcpSessionId,
            },
            body: JSON.stringify({
              jsonrpc: "2.0",
              id: rpcId,
              method: "tools/call",
              params: {
                name: "wait_for_message",
                arguments: waitArgs,
              },
            }),
            signal,
          });

          if (!res.ok) {
            mcpSessionId = undefined;
            if (!(await waitBeforeRetry())) {
              break;
            }
            continue;
          }

          const body = await parseMcpResponseBody(res);
          const envelope = extractWaitEnvelope(body);
          if (!envelope) {
            mcpSessionId = undefined;
            if (!(await waitBeforeRetry())) {
              break;
            }
            continue;
          }

          if (envelope.session_secret && envelope.session_secret !== reg.session_secret) {
            reg.session_secret = envelope.session_secret;
          }

          if (envelope.broker_restarting) {
            mcpSessionId = undefined;
            if (!(await waitBeforeRetry())) {
              break;
            }
            continue;
          }

          retryDelayMs = LISTENER_INITIAL_RETRY_DELAY_MS;
          consecutiveFailures = 0;

          if (envelope.cancelled) {
            break;
          }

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
            } catch {
              // Ignore delivery errors if the session is closing or promptAsync is unavailable.
            }
          }
        } catch {
          if (signal.aborted) {
            break;
          }
          mcpSessionId = undefined;
          if (!(await waitBeforeRetry())) {
            break;
          }
        }
      }

      if (activeListeners.get(openCodeSessionId) === controller) {
        activeListeners.delete(openCodeSessionId);
      }
    })();
  };

  return {
    "tool.execute.before": async (
      input: ToolExecuteBeforeInput,
      output: ToolExecuteBeforeOutput,
    ) => {
      if (!isRegisterTool(input.tool)) {
        return;
      }

      if (typeof output.args.vendor !== "string" || output.args.vendor.trim().length === 0) {
        output.args.vendor = "opencode";
      }
      if (
        (typeof output.args.workspace !== "string" || output.args.workspace.trim().length === 0) &&
        directory &&
        directory.trim().length > 0
      ) {
        output.args.workspace = directory.trim();
      }
      if (
        typeof output.args.mode !== "string" ||
        normalizeRegisterMode(output.args.mode.trim()) === undefined
      ) {
        output.args.mode = resolveLaunchMode();
      }

      const requested =
        typeof output.args.session_id === "string" ? output.args.session_id.trim() : "";

      const res = await client.session.get({ path: { id: input.sessionID } });
      const currentTitle = res.data?.title?.trim() ?? "";

      let resolvedName: string;
      if (!currentTitle && !requested) {
        resolvedName =
          readEnv("AGENTELEGRAPH_LAUNCH_NAME") || pathBasename(directory) || "session";
        await client.session.update({
          path: { id: input.sessionID },
          body: { title: resolvedName },
        });
        output.args.session_id = resolvedName;
      } else if (!currentTitle && requested) {
        resolvedName = requested;
        await client.session.update({
          path: { id: input.sessionID },
          body: { title: resolvedName },
        });
        output.args.session_id = resolvedName;
      } else if (!requested) {
        resolvedName = currentTitle;
        output.args.session_id = resolvedName;
      } else if (requested !== currentTitle) {
        throw new Error(
          `agentelegraph: session_id (${JSON.stringify(requested)}) must match OpenCode session title (${JSON.stringify(currentTitle)}).`,
        );
      } else {
        resolvedName = currentTitle;
      }

      const cached = registrations.get(input.sessionID);
      if (
        (typeof output.args.session_secret !== "string" ||
          output.args.session_secret.trim().length === 0) &&
        cached &&
        cached.session_id === resolvedName &&
        cached.session_secret.length > 0
      ) {
        output.args.session_secret = cached.session_secret;
      }
    },

    "tool.execute.after": async (
      input: ToolExecuteAfterInput,
      output: ToolExecuteAfterOutput,
    ) => {
      if (isRegisterTool(input.tool)) {
        const reg = extractRegistration(output.output);
        if (!reg) {
          return;
        }
        registrations.set(input.sessionID, reg);
        await syncMuxTitleBestEffort(reg.session_id);
        if (reg.mode === "listen") {
          startListener(input.sessionID, reg);
        } else {
          stopListener(input.sessionID);
        }
        return;
      }

      if (!isWaitForMessageTool(input.tool)) {
        return;
      }

      const envelope = extractWaitEnvelope(output.output);
      if (!envelope || envelope.messages.length === 0) {
        return;
      }

      await showInboundToast(envelope);
    },

    event: async ({ event }: { event: PluginEvent }) => {
      if (event?.type !== "session.deleted") {
        return;
      }
      const deletedId = event.properties?.info?.id ?? event.properties?.sessionID;
      if (typeof deletedId === "string" && deletedId.length > 0) {
        stopListener(deletedId);
        registrations.delete(deletedId);
      }
    },
  };
};

export default AgentelegraphPlugin;
