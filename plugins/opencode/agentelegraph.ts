/**
 * OpenCode plugin for `agentelegraph`.
 *
 * 1. `event` (`session.created` / `session.deleted`): pre-registers new sessions via
 *    loopback HTTP `POST /sessions/register` when `AGENTELEGRAPH_LAUNCH_NAME` or a
 *    session title is resolved, synchronizes OpenCode and multiplexer titles, caches
 *    credentials, shows a registration toast, starts the background listener in `listen`
 *    mode, and cleans up listeners when an OpenCode session is deleted.
 * 2. `tool.execute.before`: enforces session-name parity before `register`, derives a
 *    default session title when unset, and auto-populates missing session identity and
 *    cached `session_secret` for `register`, `wait`, `send`, `revoke`, `ack`, and `query`.
 * 3. `tool.execute.after`: caches registration credentials, runs a background secondary
 *    MCP `wait` listener in `listen` mode, and displays inbound messages
 *    programmatically via an OpenCode TUI toast (formatted locally from structured messages).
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
    info?: { id?: string; title?: string };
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

interface ListenerBackoff {
  readonly consecutiveFailures: number;
  readonly retryDelayMs: number;
}

type ListenerState =
  | {
      readonly kind: "disconnected";
      readonly nextRpcId: number;
      readonly backoff: ListenerBackoff;
    }
  | {
      readonly kind: "connected";
      readonly mcpSessionId: string;
      readonly nextRpcId: number;
      readonly backoff: ListenerBackoff;
    }
  | {
      readonly kind: "backing_off";
      readonly nextRpcId: number;
      readonly delayMs: number;
      readonly backoff: ListenerBackoff;
    }
  | {
      readonly kind: "stopped";
    };

interface EnvelopeTransition {
  readonly nextState: ListenerState;
  readonly updatedSecret?: string;
  readonly deliverMessages: boolean;
}

const DEFAULT_BROKER_URL = "http://127.0.0.1:7337/mcp";
const PRE_REGISTER_TIMEOUT_MS = 2_000;
const LISTENER_POLL_TIMEOUT_SECONDS = 60;
const LISTENER_INITIAL_RETRY_DELAY_MS = 500;
const LISTENER_MAX_RETRY_DELAY_MS = 15_000;
const LISTENER_MAX_CONSECUTIVE_FAILURES = 20;

function initialBackoff(): ListenerBackoff {
  return {
    consecutiveFailures: 0,
    retryDelayMs: LISTENER_INITIAL_RETRY_DELAY_MS,
  };
}

function initialListenerState(): ListenerState {
  return {
    kind: "disconnected",
    nextRpcId: 2,
    backoff: initialBackoff(),
  };
}

function onConnected(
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

function onFailure(state: ListenerState, aborted: boolean): ListenerState {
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

function onBackoffElapsed(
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

function onEnvelope(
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

export function resolveBrokerBaseUrl(): string {
  const mcpUrl = (resolveBrokerUrl() || DEFAULT_BROKER_URL).replace(/\/+$/, "");
  const mcpPath = (readEnv("AGENTELEGRAPH_MCP_PATH") ?? "/mcp").replace(/\/+$/, "");
  const normalizedPath = mcpPath.startsWith("/") ? mcpPath : `/${mcpPath}`;
  if (normalizedPath.length > 1 && mcpUrl.endsWith(normalizedPath)) {
    return mcpUrl.slice(0, -normalizedPath.length);
  }
  return mcpUrl;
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

function matchesBrokerTool(toolName: string, shortName: string): boolean {
  if (toolName === shortName) {
    return true;
  }
  const suffixes = [`__${shortName}`, `_${shortName}`, `:${shortName}`, `/${shortName}`];
  for (const suffix of suffixes) {
    if (toolName.endsWith(suffix)) {
      const prefix = toolName.slice(0, -suffix.length).toLowerCase();
      return prefix.includes("agentelegraph") || prefix.includes("broker");
    }
  }
  return false;
}

function isRegisterTool(toolName: string): boolean {
  return matchesBrokerTool(toolName, "register");
}

function isWaitTool(toolName: string): boolean {
  return matchesBrokerTool(toolName, "wait");
}

function isSendTool(toolName: string): boolean {
  return matchesBrokerTool(toolName, "send");
}

function isRevokeTool(toolName: string): boolean {
  return matchesBrokerTool(toolName, "revoke");
}

function isQueryTool(toolName: string): boolean {
  return matchesBrokerTool(toolName, "query");
}

function isAckTool(toolName: string): boolean {
  return matchesBrokerTool(toolName, "ack");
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

function formatSendToast(envelope: Record<string, unknown>): { title: string; message: string } | undefined {
  const msg = envelope.message as Record<string, unknown> | null | undefined;
  if (msg && typeof msg.to_session === "string" && typeof msg.id === "number") {
    const thread = typeof msg.thread_id === "string" && msg.thread_id.trim().length > 0
      ? `  🧵·"${msg.thread_id.trim()}"`
      : "";
    const warning =
      typeof envelope.recipient_warning === "string" && envelope.recipient_warning.trim().length > 0
        ? `\n${envelope.recipient_warning.trim()}`
        : "";
    return {
      title: `agentelegraph: sent to ${msg.to_session}`,
      message: `📤 ❯❯❯ 🤖·${msg.to_session}${thread}  🔖·${msg.id}${warning}`,
    };
  }
  if (envelope.dry_run === true && Array.isArray(envelope.matched_sessions)) {
    const names = envelope.matched_sessions.filter((s): s is string => typeof s === "string");
    return {
      title: `agentelegraph: dry-run (${names.length})`,
      message: `📤 ❯❯❯ [dry-run] ${names.map((n) => `🤖·${n}`).join(", ")}`,
    };
  }
  if (Array.isArray(envelope.deliveries) && envelope.deliveries.length > 0) {
    const parts: string[] = [];
    for (const d of envelope.deliveries) {
      if (typeof d === "object" && d !== null) {
        const inner = (d as Record<string, unknown>).message as Record<string, unknown> | undefined;
        if (inner && typeof inner.to_session === "string") {
          const seq = typeof inner.id === "number" ? ` 🔖·${inner.id}` : "";
          parts.push(`🤖·${inner.to_session}${seq}`);
        }
      }
    }
    if (parts.length > 0) {
      return {
        title: `agentelegraph: sent to ${parts.length} peers`,
        message: `📤 ❯❯❯ ${parts.join(", ")}`,
      };
    }
  }
  return undefined;
}

function formatRevokeToast(envelope: Record<string, unknown>): { title: string; message: string } | undefined {
  const msg = envelope.message as Record<string, unknown> | null | undefined;
  if (!msg || typeof msg.to_session !== "string" || typeof msg.id !== "number") {
    return undefined;
  }
  return {
    title: "agentelegraph: message revoked",
    message: `↩️ ❯ 🤖·${msg.to_session}  🔖·${msg.id} revoked`,
  };
}

function formatQueryToast(envelope: Record<string, unknown>): { title: string; message: string } | undefined {
  if (!Array.isArray(envelope.items)) {
    return undefined;
  }
  const view = typeof envelope.view === "string" ? envelope.view : "";
  if (view === "sessions") {
    const names: string[] = [];
    for (const entry of envelope.items) {
      if (typeof entry === "object" && entry !== null) {
        const rec = entry as Record<string, unknown>;
        if (typeof rec.session_id === "string") {
          const vendor = typeof rec.vendor === "string" ? ` (${rec.vendor})` : "";
          names.push(`${rec.session_id}${vendor}`);
        }
      }
    }
    return {
      title: `agentelegraph: ${names.length} active session${names.length === 1 ? "" : "s"}`,
      message: names.length > 0 ? names.join(", ") : "No active sessions",
    };
  }
  const count = envelope.items.length;
  if (view === "messages") {
    return {
      title: `agentelegraph: ${count} message${count === 1 ? "" : "s"}`,
      message: count > 0 ? `Matched ${count} message${count === 1 ? "" : "s"}` : "No matching messages",
    };
  }
  if (view === "threads") {
    return {
      title: `agentelegraph: ${count} thread${count === 1 ? "" : "s"}`,
      message: count > 0 ? `Matched ${count} thread${count === 1 ? "" : "s"}` : "No matching threads",
    };
  }
  if (view === "summary") {
    return {
      title: `agentelegraph: summary (${count} bucket${count === 1 ? "" : "s"})`,
      message: count > 0 ? `Matched ${count} summary bucket${count === 1 ? "" : "s"}` : "No summary buckets",
    };
  }
  return undefined;
}

function formatAckToast(envelope: Record<string, unknown>): { title: string; message: string } | undefined {
  const msg = envelope.message as Record<string, unknown> | null | undefined;
  if (!msg || typeof msg.id !== "number") {
    return undefined;
  }
  const ackState = typeof msg.ack_state === "string" ? msg.ack_state : "updated";
  const note = typeof msg.ack_note === "string" && msg.ack_note.trim().length > 0
    ? ` (${msg.ack_note.trim()})`
    : "";
  return {
    title: `agentelegraph: ack ${ackState}`,
    message: `✅ ❯ 🔖·${msg.id} ${ackState}${note}`,
  };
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
  const inFlightPreRegistrations = new Map<string, Promise<void>>();

  const stopListener = (openCodeSessionId: string) => {
    const existing = activeListeners.get(openCodeSessionId);
    if (existing) {
      existing.abort();
      activeListeners.delete(openCodeSessionId);
    }
  };

  const showRegistrationToast = async (reg: CachedRegistration) => {
    try {
      await client.tui?.showToast?.({
        body: {
          title: "agentelegraph: registered",
          message: `${reg.session_id} (${reg.mode})`,
          variant: "success",
        },
      });
    } catch {
      // Ignore TUI errors in headless mode or if the client method differs.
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
      let state: ListenerState = initialListenerState();

      while (state.kind !== "stopped" && !signal.aborted) {
        switch (state.kind) {
          case "disconnected": {
            try {
              const mcpSessionId = await openMcpListenerSession(brokerUrl, signal);
              state = mcpSessionId
                ? onConnected(state, mcpSessionId)
                : onFailure(state, signal.aborted);
            } catch {
              state = onFailure(state, signal.aborted);
            }
            break;
          }

          case "backing_off": {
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
              if (transition.updatedSecret && transition.updatedSecret !== reg.session_secret) {
                reg.session_secret = transition.updatedSecret;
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
                } catch {
                  // Ignore delivery errors if the session is closing or promptAsync is unavailable.
                }
              }
            } catch {
              state = onFailure(nextConnected, signal.aborted);
            }
            break;
          }
        }
      }

      if (activeListeners.get(openCodeSessionId) === controller) {
        activeListeners.delete(openCodeSessionId);
      }
    })();
  };

  const preRegisterSession = async (
    openCodeSessionId: string,
    eventTitle?: string,
  ): Promise<void> => {
    if (parseEnvBool("AGENTELEGRAPH_DISABLE", false)) {
      return;
    }
    if (registrations.has(openCodeSessionId)) {
      return;
    }
    const existingInFlight = inFlightPreRegistrations.get(openCodeSessionId);
    if (existingInFlight) {
      return existingInFlight;
    }

    const work = (async () => {
      try {
        const launchName = readEnv("AGENTELEGRAPH_LAUNCH_NAME") ?? "";
        let currentTitle = eventTitle?.trim() ?? "";
        if (!currentTitle) {
          const res = await client.session
            .get({ path: { id: openCodeSessionId } })
            .catch(() => undefined);
          currentTitle = res?.data?.title?.trim() ?? "";
        }

        const resolvedName = currentTitle || launchName;
        if (!resolvedName) {
          return;
        }

        const workspace = directory?.trim() || readEnv("PWD") || "";
        if (!workspace) {
          return;
        }

        const mode = resolveLaunchMode();
        const registerUrl = `${resolveBrokerBaseUrl()}/sessions/register`;
        const controller = new AbortController();
        const timer = setTimeout(() => controller.abort(), PRE_REGISTER_TIMEOUT_MS);

        const registerPayload: Record<string, unknown> = {
          session_id: resolvedName,
          vendor: "opencode",
          workspace,
          mode,
          supports_claude_channel: false,
        };
        const trimmedConversationId = openCodeSessionId.trim();
        if (trimmedConversationId.length > 0) {
          registerPayload.conversation_id = trimmedConversationId;
        }

        let res: Response;
        try {
          res = await fetch(registerUrl, {
            method: "POST",
            headers: {
              "Content-Type": "application/json",
              Accept: "application/json",
            },
            body: JSON.stringify(registerPayload),
            signal: controller.signal,
          });
        } finally {
          clearTimeout(timer);
        }

        if (!res.ok) {
          return;
        }

        const body = parseJsonSafe(await res.text());
        const reg = extractRegistration(body);
        if (!reg) {
          return;
        }

        registrations.set(openCodeSessionId, reg);
        if (currentTitle !== reg.session_id) {
          await client.session
            .update({
              path: { id: openCodeSessionId },
              body: { title: reg.session_id },
            })
            .catch(() => undefined);
        }
        await syncMuxTitleBestEffort(reg.session_id);
        await showRegistrationToast(reg);
        if (reg.mode === "listen") {
          startListener(openCodeSessionId, reg);
        }
      } catch {
        // Degrade cleanly when the broker is unreachable or session metadata is unavailable.
      }
    })();

    inFlightPreRegistrations.set(openCodeSessionId, work);
    try {
      await work;
    } finally {
      if (inFlightPreRegistrations.get(openCodeSessionId) === work) {
        inFlightPreRegistrations.delete(openCodeSessionId);
      }
    }
  };

  return {
    "tool.execute.before": async (
      input: ToolExecuteBeforeInput,
      output: ToolExecuteBeforeOutput,
    ) => {
      if (isWaitTool(input.tool)) {
        const cached = registrations.get(input.sessionID);
        if (cached) {
          if (
            typeof output.args.session_id !== "string" ||
            output.args.session_id.trim().length === 0
          ) {
            output.args.session_id = cached.session_id;
          }
          if (
            (typeof output.args.session_secret !== "string" ||
              output.args.session_secret.trim().length === 0) &&
            cached.session_secret.length > 0
          ) {
            output.args.session_secret = cached.session_secret;
          }
          if (typeof output.args.vendor !== "string" || output.args.vendor.trim().length === 0) {
            output.args.vendor = "opencode";
          }
          if (
            (typeof output.args.workspace !== "string" ||
              output.args.workspace.trim().length === 0) &&
            directory &&
            directory.trim().length > 0
          ) {
            output.args.workspace = directory.trim();
          }
          if (
            typeof output.args.mode !== "string" ||
            normalizeRegisterMode(output.args.mode.trim()) === undefined
          ) {
            output.args.mode = cached.mode;
          }
        }
        return;
      }

      if (isSendTool(input.tool) || isRevokeTool(input.tool)) {
        const cached = registrations.get(input.sessionID);
        if (cached) {
          if (
            typeof output.args.from_session !== "string" ||
            output.args.from_session.trim().length === 0
          ) {
            output.args.from_session = cached.session_id;
          }
          if (
            (typeof output.args.session_secret !== "string" ||
              output.args.session_secret.trim().length === 0) &&
            cached.session_secret.length > 0
          ) {
            output.args.session_secret = cached.session_secret;
          }
        }
        return;
      }

      if (isAckTool(input.tool)) {
        const cached = registrations.get(input.sessionID);
        if (cached) {
          if (
            typeof output.args.session_id !== "string" ||
            output.args.session_id.trim().length === 0
          ) {
            output.args.session_id = cached.session_id;
          }
          if (
            (typeof output.args.session_secret !== "string" ||
              output.args.session_secret.trim().length === 0) &&
            cached.session_secret.length > 0
          ) {
            output.args.session_secret = cached.session_secret;
          }
        }
        return;
      }

      if (isQueryTool(input.tool)) {
        const cached = registrations.get(input.sessionID);
        if (cached) {
          if (
            typeof output.args.caller_session !== "string" ||
            output.args.caller_session.trim().length === 0
          ) {
            output.args.caller_session = cached.session_id;
          }
          if (
            (typeof output.args.session_secret !== "string" ||
              output.args.session_secret.trim().length === 0) &&
            cached.session_secret.length > 0
          ) {
            output.args.session_secret = cached.session_secret;
          }
        }
        return;
      }

      if (!isRegisterTool(input.tool)) {
        return;
      }

      const trimmedConversationId =
        typeof input.sessionID === "string" ? input.sessionID.trim() : "";
      if (
        trimmedConversationId.length > 0 &&
        (typeof output.args.conversation_id !== "string" ||
          output.args.conversation_id.trim().length === 0)
      ) {
        output.args.conversation_id = trimmedConversationId;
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
        const regEnvelope = unwrapEnvelopeMatching(
          output.output,
          (obj) => typeof obj.session_secret === "string" && typeof obj.session === "object",
        );
        if (regEnvelope?.echo_rendered !== true) {
          await showRegistrationToast(reg);
        }
        if (reg.mode === "listen") {
          startListener(input.sessionID, reg);
        } else {
          stopListener(input.sessionID);
        }
        return;
      }

      if (isSendTool(input.tool)) {
        const envelope = unwrapEnvelopeMatching(
          output.output,
          (obj) =>
            typeof obj.message === "object" ||
            Array.isArray(obj.deliveries) ||
            Array.isArray(obj.matched_sessions),
        );
        if (!envelope || envelope.echo_rendered === true) {
          return;
        }
        const toast = formatSendToast(envelope);
        if (toast) {
          try {
            await client.tui?.showToast?.({
              body: {
                title: toast.title,
                message: toast.message,
                variant: "info",
              },
            });
          } catch {
            // Ignore TUI errors in headless mode.
          }
        }
        if (isInboundMessage(envelope.reply)) {
          await showInboundToast({ messages: [envelope.reply] });
        }
        return;
      }

      if (isRevokeTool(input.tool)) {
        const envelope = unwrapEnvelopeMatching(
          output.output,
          (obj) => typeof obj.message === "object",
        );
        if (!envelope || envelope.echo_rendered === true) {
          return;
        }
        const toast = formatRevokeToast(envelope);
        if (toast) {
          try {
            await client.tui?.showToast?.({
              body: {
                title: toast.title,
                message: toast.message,
                variant: "info",
              },
            });
          } catch {
            // Ignore TUI errors in headless mode.
          }
        }
        return;
      }

      if (isAckTool(input.tool)) {
        const envelope = unwrapEnvelopeMatching(
          output.output,
          (obj) => typeof obj.message === "object",
        );
        if (!envelope || envelope.echo_rendered === true) {
          return;
        }
        const toast = formatAckToast(envelope);
        if (toast) {
          try {
            await client.tui?.showToast?.({
              body: {
                title: toast.title,
                message: toast.message,
                variant: "info",
              },
            });
          } catch {
            // Ignore TUI errors in headless mode.
          }
        }
        return;
      }

      if (isQueryTool(input.tool)) {
        const envelope = unwrapEnvelopeMatching(
          output.output,
          (obj) => typeof obj.view === "string" && Array.isArray(obj.items),
        );
        if (!envelope || envelope.echo_rendered === true) {
          return;
        }
        const toast = formatQueryToast(envelope);
        if (toast) {
          try {
            await client.tui?.showToast?.({
              body: {
                title: toast.title,
                message: toast.message,
                variant: "info",
              },
            });
          } catch {
            // Ignore TUI errors in headless mode.
          }
        }
        return;
      }

      if (!isWaitTool(input.tool)) {
        return;
      }

      const rawWait = unwrapEnvelopeMatching(
        output.output,
        (obj) => Array.isArray(obj.messages),
      );
      if (rawWait?.echo_rendered === true) {
        return;
      }
      const envelope = extractWaitEnvelope(output.output);
      if (!envelope || envelope.messages.length === 0) {
        return;
      }

      await showInboundToast(envelope);
    },

    event: async ({ event }: { event: PluginEvent }) => {
      if (event?.type === "session.created") {
        const createdId = event.properties?.info?.id ?? event.properties?.sessionID;
        if (typeof createdId === "string" && createdId.length > 0) {
          await preRegisterSession(createdId, event.properties?.info?.title);
        }
        return;
      }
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
