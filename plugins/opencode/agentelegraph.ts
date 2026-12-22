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
 *    preserves cached `mode`, attaches allowlisted mux metadata (`cmux_pane`,
 *    `cmux_workspace`, `tmux_pane`), and injects cached `session_secret` across all six
 *    broker tools strictly when the caller omits or matches the cached `session_id`.
 * 3. `tool.execute.after`: caches registration and `wait` credentials, runs a background
 *    secondary MCP `wait` listener in `listen` mode with `DELETE /mcp` teardown, and
 *    displays inbound messages, synthetic broker alerts, and `caller_awareness` summaries.
 */

import {
  chmodSync,
  mkdirSync,
  readFileSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { isAbsolute, join } from "node:path";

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

export interface InboundMessage {
  id: number;
  from_session: string;
  thread_id?: string | null;
  body?: string;
  metadata?: Record<string, string>;
}

export interface PendingOutboundSummary {
  message_id: number;
  to_session: string;
  thread_id?: string | null;
  age_seconds: number;
  recipient_status: string;
  unread_alert_in_seconds?: number | null;
}

export interface CallerAwareness {
  pending_outbound: PendingOutboundSummary[];
  pending_outbound_total: number;
  pending_inbound_count: number;
}

type RegisterMode = "listen" | "on-demand" | "send-only";

type BrokerToolKind = "register" | "wait" | "send" | "revoke" | "ack" | "query";

interface CachedRegistration {
  session_id: string;
  session_secret: string;
  mode: RegisterMode;
}

export interface WaitEnvelope {
  messages: InboundMessage[];
  rendered?: string;
  echo_rendered?: boolean;
  timed_out?: boolean;
  cancelled?: boolean;
  broker_restarting?: boolean;
  session_secret?: string;
  caller_awareness?: CallerAwareness;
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

export interface PlannedMuxCommand {
  readonly program: string;
  readonly args: readonly string[];
}

const DEFAULT_BROKER_URL = "http://127.0.0.1:7337/mcp";
const PRE_REGISTER_TIMEOUT_MS = 2_000;
const MCP_TEARDOWN_TIMEOUT_MS = 1_000;
const MUX_COMMAND_TIMEOUT_MS = 500;
const LISTENER_POLL_TIMEOUT_SECONDS = 60;
const LISTENER_INITIAL_RETRY_DELAY_MS = 500;
const LISTENER_MAX_RETRY_DELAY_MS = 15_000;
const LISTENER_MAX_CONSECUTIVE_FAILURES = 20;
const MAX_SESSION_METADATA_VALUE_BYTES = 512;
const MAX_SESSION_METADATA_ENTRIES = 32;
const OUTBOUND_AWARENESS_MAX_ITEMS = 3;

const BROKER_SYSTEM_SESSION_ID = "agentelegraph";
const ALERT_META_KIND_KEY = "agentelegraph.kind";
const ALERT_KIND_UNREAD_TIMEOUT = "unread_timeout_alert";
const ALERT_KIND_ACK_TIMEOUT = "ack_timeout_alert";
const ALERT_META_ORIGINAL_MESSAGE_ID_KEY = "agentelegraph.original_message_id";
const ALERT_META_ORIGINAL_TO_SESSION_KEY = "agentelegraph.original_to_session";
const ALERT_META_RECIPIENT_STATUS_KEY = "agentelegraph.recipient_status";
const ALERT_META_WAITED_SECONDS_KEY = "agentelegraph.waited_seconds";
const ALERT_META_ACK_STATE_KEY = "agentelegraph.ack_state";
const DEFAULT_UNREAD_ALERT_PREFIX = "⏳ ❯";

const BROKER_TOOL_IDENTITY_FIELD: Readonly<Record<BrokerToolKind, string>> = {
  register: "session_id",
  wait: "session_id",
  ack: "session_id",
  send: "from_session",
  revoke: "from_session",
  query: "caller_session",
};

const BROKER_TOOL_KINDS: readonly BrokerToolKind[] = [
  "register",
  "wait",
  "send",
  "revoke",
  "ack",
  "query",
];

const MUX_PANE_METADATA_ENV_MAP: ReadonlyArray<readonly [string, string]> = [
  ["CMUX_SURFACE_ID", "cmux_pane"],
  ["CMUX_WORKSPACE_ID", "cmux_workspace"],
  ["TMUX_PANE", "tmux_pane"],
];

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

function readFirstEnv(keys: readonly string[]): string | undefined {
  for (const key of keys) {
    const val = readEnv(key);
    if (val !== undefined) {
      return val;
    }
  }
  return undefined;
}

function parseBoolString(raw: string | undefined, defaultValue: boolean): boolean {
  const lower = raw?.toLowerCase();
  if (lower === "false" || lower === "0" || lower === "no" || lower === "off") {
    return false;
  }
  if (lower === "true" || lower === "1" || lower === "yes" || lower === "on") {
    return true;
  }
  return defaultValue;
}

function parseEnvBool(keys: string | readonly string[], defaultValue: boolean): boolean {
  const raw = typeof keys === "string" ? readEnv(keys) : readFirstEnv(keys);
  return parseBoolString(raw, defaultValue);
}

function isDefaultAutoTitle(title: string): boolean {
  const trimmed = title.trim();
  return trimmed.length === 0 || /^New session\s*-/i.test(trimmed);
}

function formatHostForUrl(host: string): string {
  const trimmed = host.trim();
  if (trimmed.includes(":") && !(trimmed.startsWith("[") && trimmed.endsWith("]"))) {
    return `[${trimmed}]`;
  }
  return trimmed;
}

export function planMuxTitleCommands(title: string): PlannedMuxCommand[] {
  const trimmed = title.trim();
  if (
    !trimmed ||
    !parseEnvBool(
      ["AGENTELEGRAPH_LAUNCH_SYNC_MUX_TITLE", "AGENTELEGRAPH__LAUNCH__SYNC_MUX_TITLE"],
      true,
    )
  ) {
    return [];
  }

  const cmuxSurfaceId = readEnv("CMUX_SURFACE_ID");
  if (cmuxSurfaceId) {
    const commands: PlannedMuxCommand[] = [
      {
        program: "cmux",
        args: ["rename-tab", "--surface", cmuxSurfaceId, "--", trimmed],
      },
    ];
    if (
      parseEnvBool(
        [
          "AGENTELEGRAPH_LAUNCH_SYNC_CMUX_WORKSPACE",
          "AGENTELEGRAPH__LAUNCH__SYNC_CMUX_WORKSPACE",
        ],
        false,
      )
    ) {
      commands.push({
        program: "cmux",
        args: ["rename-workspace", "--", trimmed],
      });
    }
    return commands;
  }

  if (readEnv("TMUX")) {
    const tmuxPane = readEnv("TMUX_PANE");
    const args = tmuxPane
      ? ["rename-window", "-t", tmuxPane, "--", trimmed]
      : ["rename-window", "--", trimmed];
    return [{ program: "tmux", args }];
  }

  return [];
}

async function runBestEffortCommand(
  program: string,
  args: readonly string[],
): Promise<void> {
  try {
    const signal = AbortSignal.timeout(MUX_COMMAND_TIMEOUT_MS);
    const bun = (
      globalThis as {
        Bun?: {
          spawn?: (
            cmd: string[],
            opts?: {
              stdin?: string;
              stdout?: string;
              stderr?: string;
              signal?: AbortSignal;
            },
          ) => { exited?: Promise<unknown>; kill?: () => void };
        };
      }
    ).Bun;
    if (bun?.spawn) {
      const proc = bun.spawn([program, ...args], {
        stdin: "ignore",
        stdout: "ignore",
        stderr: "ignore",
        signal,
      });
      const onAbort = () => {
        try {
          proc.kill?.();
        } catch {
          // Ignore kill errors if process already exited.
        }
      };
      signal.addEventListener("abort", onAbort, { once: true });
      try {
        await proc.exited?.catch(() => undefined);
      } finally {
        signal.removeEventListener("abort", onAbort);
      }
      return;
    }
    const { execFile } = await import("node:child_process");
    await new Promise<void>((resolve) => {
      try {
        execFile(program, [...args], { signal }, () => resolve());
      } catch {
        resolve();
      }
    });
  } catch {
    // Strictly best-effort: missing binaries, timeouts, or IPC failures never break tool execution.
  }
}

async function syncMuxTitleBestEffort(title: string): Promise<void> {
  const commands = planMuxTitleCommands(title);
  for (const cmd of commands) {
    await runBestEffortCommand(cmd.program, cmd.args);
  }
}

function normalizeRegisterMode(raw: unknown): RegisterMode | undefined {
  if (raw === "listen" || raw === "on-demand" || raw === "send-only") {
    return raw;
  }
  return undefined;
}

function resolveLaunchMode(): RegisterMode {
  return (
    normalizeRegisterMode(
      readFirstEnv(["AGENTELEGRAPH_LAUNCH_MODE", "AGENTELEGRAPH__LAUNCH__MODE"]),
    ) ?? "listen"
  );
}

export function resolveBrokerUrl(): string {
  const explicit = readEnv("AGENTELEGRAPH_URL");
  if (explicit) {
    return explicit;
  }
  const host =
    readFirstEnv(["AGENTELEGRAPH_HOST", "AGENTELEGRAPH__SERVER__HOST"]) ?? "127.0.0.1";
  const port =
    readFirstEnv(["AGENTELEGRAPH_PORT", "AGENTELEGRAPH__SERVER__PORT"]) ?? "7337";
  const path =
    readFirstEnv(["AGENTELEGRAPH_MCP_PATH", "AGENTELEGRAPH__SERVER__MCP_PATH"]) ?? "/mcp";
  const normalizedPath = path.startsWith("/") ? path : `/${path}`;
  return `http://${formatHostForUrl(host)}:${port}${normalizedPath}`;
}

export function resolveBrokerBaseUrl(): string {
  const raw = resolveBrokerUrl() || DEFAULT_BROKER_URL;
  try {
    return new URL(raw).origin;
  } catch {
    return raw.replace(/\/+$/, "");
  }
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

function resolveStateDir(): string | undefined {
  const xdgStateHome = readEnv("XDG_STATE_HOME");
  if (xdgStateHome && isAbsolute(xdgStateHome)) {
    return join(xdgStateHome, "agentelegraph", "opencode");
  }
  const home = readEnv("HOME") || (() => {
    try {
      return homedir();
    } catch {
      return undefined;
    }
  })();
  if (!home) {
    return undefined;
  }
  return join(home, ".local", "state", "agentelegraph", "opencode");
}

function sanitizeStateSessionFilename(openCodeSessionId: string): string | undefined {
  const trimmed = openCodeSessionId.trim();
  if (!trimmed || trimmed === "." || trimmed === "..") {
    return undefined;
  }
  if (/^[A-Za-z0-9._-]+$/.test(trimmed)) {
    return `${trimmed}.json`;
  }
  const safe = trimmed.replace(/[^A-Za-z0-9._-]/g, "_");
  if (!safe || safe === "." || safe === "..") {
    return undefined;
  }
  return `${safe}.json`;
}

export function resolveStateFilePath(openCodeSessionId: string): string | undefined {
  const dir = resolveStateDir();
  const filename = sanitizeStateSessionFilename(openCodeSessionId);
  if (!dir || !filename) {
    return undefined;
  }
  return join(dir, filename);
}

function persistRegistrationToDisk(
  openCodeSessionId: string,
  reg: CachedRegistration,
): void {
  const dir = resolveStateDir();
  const filePath = resolveStateFilePath(openCodeSessionId);
  if (!dir || !filePath) {
    return;
  }
  const tmpPath = `${filePath}.${process.pid}.${Date.now()}.${Math.random()
    .toString(16)
    .slice(2)}.tmp`;
  try {
    mkdirSync(dir, { recursive: true, mode: 0o700 });
    try {
      chmodSync(dir, 0o700);
    } catch {
      // Best-effort permission tightening on existing directories.
    }
    const payload = JSON.stringify(
      {
        session_id: reg.session_id,
        session_secret: reg.session_secret,
        mode: reg.mode,
      },
      null,
      2,
    );
    writeFileSync(tmpPath, `${payload}\n`, { encoding: "utf8", mode: 0o600 });
    chmodSync(tmpPath, 0o600);
    renameSync(tmpPath, filePath);
  } catch {
    try {
      unlinkSync(tmpPath);
    } catch {
      // Ignore cleanup errors.
    }
  }
}

function loadRegistrationFromDisk(
  openCodeSessionId: string,
): CachedRegistration | undefined {
  const filePath = resolveStateFilePath(openCodeSessionId);
  if (!filePath) {
    return undefined;
  }
  try {
    const raw = readFileSync(filePath, "utf8");
    const parsed = parseJsonSafe(raw);
    if (typeof parsed !== "object" || parsed === null) {
      return undefined;
    }
    const obj = parsed as Record<string, unknown>;
    const sessionId =
      typeof obj.session_id === "string" ? obj.session_id.trim() : "";
    const sessionSecret =
      typeof obj.session_secret === "string" ? obj.session_secret.trim() : "";
    const mode = normalizeRegisterMode(obj.mode) ?? "listen";
    if (!sessionId || !sessionSecret) {
      return undefined;
    }
    return {
      session_id: sessionId,
      session_secret: sessionSecret,
      mode,
    };
  } catch {
    return undefined;
  }
}

function deleteRegistrationFromDisk(openCodeSessionId: string): void {
  const filePath = resolveStateFilePath(openCodeSessionId);
  if (!filePath) {
    return;
  }
  try {
    unlinkSync(filePath);
  } catch {
    // Ignore missing files or permission errors.
  }
}

function normalizeSafeMetadataValue(raw: string | undefined): string | undefined {
  if (!raw) {
    return undefined;
  }
  const trimmed = raw.trim();
  if (!trimmed) {
    return undefined;
  }
  if (/[\x00-\x1f\x7f]/.test(trimmed)) {
    return undefined;
  }
  if (Buffer.byteLength(trimmed, "utf8") > MAX_SESSION_METADATA_VALUE_BYTES) {
    return undefined;
  }
  return trimmed;
}

function collectMuxPaneMetadata(): Record<string, string> {
  const result: Record<string, string> = {};
  for (const [envKey, metaKey] of MUX_PANE_METADATA_ENV_MAP) {
    const clean = normalizeSafeMetadataValue(readEnv(envKey));
    if (clean !== undefined) {
      result[metaKey] = clean;
    }
  }
  return result;
}

function mergeMissingMetadata(
  existingArgs: Record<string, unknown>,
  candidates: Record<string, string>,
): Record<string, unknown> | undefined {
  const entries = Object.entries(candidates);
  if (entries.length === 0) {
    return undefined;
  }
  const existing = existingArgs.metadata;
  let merged: Record<string, unknown>;
  if (existing === undefined || existing === null) {
    merged = {};
  } else if (typeof existing === "object" && !Array.isArray(existing)) {
    merged = { ...(existing as Record<string, unknown>) };
  } else {
    return undefined;
  }

  let changed = false;
  for (const [key, value] of entries) {
    const current = merged[key];
    const isMissing =
      current === undefined ||
      current === null ||
      (typeof current === "string" && current.trim().length === 0);
    if (!isMissing) {
      continue;
    }
    if (!(key in merged) && Object.keys(merged).length >= MAX_SESSION_METADATA_ENTRIES) {
      break;
    }
    merged[key] = value;
    changed = true;
  }

  return changed ? merged : undefined;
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

function classifyBrokerTool(toolName: string): BrokerToolKind | undefined {
  for (const kind of BROKER_TOOL_KINDS) {
    if (matchesBrokerTool(toolName, kind)) {
      return kind;
    }
  }
  return undefined;
}

function parseJsonSafe(raw: string): unknown {
  try {
    return JSON.parse(raw);
  } catch {
    return undefined;
  }
}

function isStringRecord(value: unknown): value is Record<string, string> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return false;
  }
  return Object.values(value).every((v) => typeof v === "string");
}

function isInboundMessage(
  value: unknown,
  allowMetadataOnly = false,
): value is InboundMessage {
  if (typeof value !== "object" || value === null) {
    return false;
  }
  const record = value as Record<string, unknown>;
  if (typeof record.id !== "number" || typeof record.from_session !== "string") {
    return false;
  }
  if (typeof record.body === "string") {
    return true;
  }
  return allowMetadataOnly && (record.body === undefined || record.body === null);
}

function extractCallerAwareness(raw: unknown): CallerAwareness | undefined {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    return undefined;
  }
  const obj = raw as Record<string, unknown>;
  const pendingOutboundRaw = Array.isArray(obj.pending_outbound)
    ? obj.pending_outbound
    : [];
  const pendingOutbound: PendingOutboundSummary[] = [];
  for (const item of pendingOutboundRaw) {
    if (typeof item !== "object" || item === null) {
      continue;
    }
    const rec = item as Record<string, unknown>;
    if (
      typeof rec.message_id === "number" &&
      typeof rec.to_session === "string" &&
      typeof rec.age_seconds === "number" &&
      typeof rec.recipient_status === "string"
    ) {
      pendingOutbound.push({
        message_id: rec.message_id,
        to_session: rec.to_session,
        thread_id: typeof rec.thread_id === "string" ? rec.thread_id : null,
        age_seconds: rec.age_seconds,
        recipient_status: rec.recipient_status,
        unread_alert_in_seconds:
          typeof rec.unread_alert_in_seconds === "number"
            ? rec.unread_alert_in_seconds
            : null,
      });
    }
  }
  const pendingOutboundTotal =
    typeof obj.pending_outbound_total === "number" && obj.pending_outbound_total >= 0
      ? obj.pending_outbound_total
      : pendingOutbound.length;
  const pendingInboundCount =
    typeof obj.pending_inbound_count === "number" && obj.pending_inbound_count >= 0
      ? obj.pending_inbound_count
      : 0;
  if (pendingOutboundTotal === 0 && pendingInboundCount === 0) {
    return undefined;
  }
  return {
    pending_outbound: pendingOutbound,
    pending_outbound_total: pendingOutboundTotal,
    pending_inbound_count: pendingInboundCount,
  };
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

export function extractWaitEnvelope(rawOutput: unknown): WaitEnvelope | undefined {
  const envelope = unwrapEnvelopeMatching(rawOutput, (obj) => Array.isArray(obj.messages));
  if (!envelope || !Array.isArray(envelope.messages)) {
    return undefined;
  }
  const rendered =
    typeof envelope.rendered === "string" && envelope.rendered.trim().length > 0
      ? envelope.rendered
      : undefined;
  const allowMetadataOnly = rendered !== undefined;
  const messages = envelope.messages
    .filter((item): item is InboundMessage => isInboundMessage(item, allowMetadataOnly))
    .map((item) => {
      const rec = item as unknown as Record<string, unknown>;
      return {
        id: item.id,
        from_session: item.from_session,
        thread_id: typeof item.thread_id === "string" ? item.thread_id : null,
        body: typeof item.body === "string" ? item.body : undefined,
        metadata: isStringRecord(rec.metadata) ? rec.metadata : undefined,
      };
    });
  const session_secret =
    typeof envelope.session_secret === "string" && envelope.session_secret.trim().length > 0
      ? envelope.session_secret.trim()
      : undefined;
  const caller_awareness = extractCallerAwareness(envelope.caller_awareness);
  return {
    messages,
    rendered,
    echo_rendered: envelope.echo_rendered === true,
    timed_out: envelope.timed_out === true,
    cancelled: envelope.cancelled === true,
    broker_restarting: envelope.broker_restarting === true,
    session_secret,
    caller_awareness,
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

export function formatDurationSeconds(seconds: number): string {
  const whole = Math.max(0, Math.floor(seconds));
  if (whole === 0) {
    return "0s";
  }
  const units: ReadonlyArray<readonly [string, number]> = [
    ["d", 86_400],
    ["h", 3_600],
    ["m", 60],
    ["s", 1],
  ];
  let rem = whole;
  const parts: string[] = [];
  for (const [label, size] of units) {
    if (rem >= size) {
      const qty = Math.floor(rem / size);
      rem %= size;
      parts.push(`${qty}${label}`);
    }
  }
  return parts.join(" ");
}

function alertKindOf(
  msg: InboundMessage,
): typeof ALERT_KIND_UNREAD_TIMEOUT | typeof ALERT_KIND_ACK_TIMEOUT | undefined {
  if (msg.from_session !== BROKER_SYSTEM_SESSION_ID || !msg.metadata) {
    return undefined;
  }
  const kind = msg.metadata[ALERT_META_KIND_KEY];
  if (kind === ALERT_KIND_UNREAD_TIMEOUT || kind === ALERT_KIND_ACK_TIMEOUT) {
    return kind;
  }
  return undefined;
}

function parsePositiveInt(raw: string | undefined): number | undefined {
  if (!raw) {
    return undefined;
  }
  const n = Number(raw.trim());
  return Number.isInteger(n) && n >= 0 ? n : undefined;
}

function formatBrokerAlertPlain(
  msg: InboundMessage,
  kind: typeof ALERT_KIND_UNREAD_TIMEOUT | typeof ALERT_KIND_ACK_TIMEOUT,
): string {
  const meta = msg.metadata ?? {};
  const waited = parsePositiveInt(meta[ALERT_META_WAITED_SECONDS_KEY]);
  const originalTo = meta[ALERT_META_ORIGINAL_TO_SESSION_KEY]?.trim() ?? "";
  const originalId = parsePositiveInt(meta[ALERT_META_ORIGINAL_MESSAGE_ID_KEY]);
  const recipientStatus = meta[ALERT_META_RECIPIENT_STATUS_KEY]?.trim() ?? "";
  const ackState = meta[ALERT_META_ACK_STATE_KEY]?.trim() ?? "";
  const thread = typeof msg.thread_id === "string" ? msg.thread_id.trim() : "";

  const isAck = kind === ALERT_KIND_ACK_TIMEOUT;
  const prefix = isAck
    ? waited !== undefined
      ? `${DEFAULT_UNREAD_ALERT_PREFIX} Ack lease expired after ${formatDurationSeconds(waited)}:`
      : `${DEFAULT_UNREAD_ALERT_PREFIX} Ack lease expired:`
    : waited !== undefined
      ? `${DEFAULT_UNREAD_ALERT_PREFIX} Unread after ${formatDurationSeconds(waited)}:`
      : DEFAULT_UNREAD_ALERT_PREFIX;

  const badges: string[] = [];
  if (originalTo) {
    badges.push(`🤖·${originalTo}`);
  }
  if (thread) {
    badges.push(`🧵·"${thread}"`);
  }
  badges.push(`🔖·${originalId ?? msg.id}`);

  let suffix = "";
  if (isAck) {
    if (ackState && recipientStatus) {
      suffix = ` (still ${ackState}, ${recipientStatus})`;
    } else if (ackState) {
      suffix = ` (still ${ackState})`;
    } else if (recipientStatus) {
      suffix = ` (${recipientStatus})`;
    }
  } else if (recipientStatus) {
    suffix = ` (still pending, ${recipientStatus})`;
  }

  const header = `${prefix} ${badges.join("  ")}${suffix}`;
  const isStructured =
    waited !== undefined &&
    originalTo.length > 0 &&
    originalId !== undefined &&
    recipientStatus.length > 0 &&
    (!isAck || ackState.length > 0);
  const bodyLines = (msg.body ?? "")
    .replace(/\r\n/g, "\n")
    .split("\n")
    .filter((line, idx, arr) => !(idx === arr.length - 1 && line === ""));
  if (isStructured && bodyLines.length <= 1) {
    return header;
  }
  return bodyLines.length > 0 ? `${header}\n${bodyLines.join("\n")}` : header;
}

function formatInboundPlain(msg: InboundMessage): string {
  const alertKind = alertKindOf(msg);
  if (alertKind) {
    return formatBrokerAlertPlain(msg, alertKind);
  }
  const thread = typeof msg.thread_id === "string" ? msg.thread_id.trim() : "";
  const body = msg.body ?? "";
  if (thread) {
    return `📩 ❮❮❮ 🤖·${msg.from_session}  🧵·"${thread}"  🔖·${msg.id}\n${body}`;
  }
  return `📩 ❮❮❮ 🤖·${msg.from_session}  🔖·${msg.id}\n${body}`;
}

export function formatCallerAwarenessFooter(
  awareness: CallerAwareness | undefined,
): string | undefined {
  if (!awareness) {
    return undefined;
  }
  const segments: string[] = [];
  if (awareness.pending_outbound_total > 0) {
    if (awareness.pending_outbound.length === 0) {
      segments.push(`⏳ Unread outbound (${awareness.pending_outbound_total})`);
    } else {
      const shown = awareness.pending_outbound.slice(0, OUTBOUND_AWARENESS_MAX_ITEMS);
      const parts = shown.map((item) => {
        const thread = typeof item.thread_id === "string" ? item.thread_id.trim() : "";
        const target = thread
          ? `#${item.message_id} → ${item.to_session}: ${thread}`
          : `#${item.message_id} → ${item.to_session}`;
        const age = formatDurationSeconds(item.age_seconds);
        let alertPart = "";
        if (item.unread_alert_in_seconds === 0) {
          alertPart = ", alert due";
        } else if (
          typeof item.unread_alert_in_seconds === "number" &&
          item.unread_alert_in_seconds > 0
        ) {
          alertPart = `, alert in ${formatDurationSeconds(item.unread_alert_in_seconds)}`;
        }
        return `${target} (${item.recipient_status}, ${age} ago${alertPart})`;
      });
      const overflow = Math.max(0, awareness.pending_outbound_total - shown.length);
      if (overflow > 0) {
        parts.push(`+${overflow} more`);
      }
      segments.push(
        `⏳ Unread outbound (${awareness.pending_outbound_total}): ${parts.join(" · ")}`,
      );
    }
  }
  if (awareness.pending_inbound_count > 0) {
    segments.push(`📬 ${awareness.pending_inbound_count} unread inbound waiting`);
  }
  return segments.length > 0 ? segments.join(" | ") : undefined;
}

function appendAwarenessFooter(
  text: string,
  awareness: CallerAwareness | undefined,
): string {
  const footer = formatCallerAwarenessFooter(awareness);
  if (!footer) {
    return text;
  }
  const trimmed = text.replace(/\n+$/, "");
  if (!trimmed) {
    return footer;
  }
  if (trimmed.includes(footer)) {
    return trimmed;
  }
  return `${trimmed}\n\n${footer}`;
}

export function renderInboundForToast(envelope: WaitEnvelope): string {
  const base =
    envelope.rendered ?? envelope.messages.map(formatInboundPlain).join("\n");
  return appendAwarenessFooter(base, envelope.caller_awareness);
}

function formatSendToast(
  envelope: Record<string, unknown>,
): { title: string; message: string } | undefined {
  const awareness = extractCallerAwareness(envelope.caller_awareness);
  const msg = envelope.message as Record<string, unknown> | null | undefined;
  if (msg && typeof msg.to_session === "string" && typeof msg.id === "number") {
    const thread =
      typeof msg.thread_id === "string" && msg.thread_id.trim().length > 0
        ? `  🧵·"${msg.thread_id.trim()}"`
        : "";
    const warning =
      typeof envelope.recipient_warning === "string" &&
      envelope.recipient_warning.trim().length > 0
        ? `\n${envelope.recipient_warning.trim()}`
        : "";
    return {
      title: `agentelegraph: sent to ${msg.to_session}`,
      message: appendAwarenessFooter(
        `📤 ❯❯❯ 🤖·${msg.to_session}${thread}  🔖·${msg.id}${warning}`,
        awareness,
      ),
    };
  }
  if (envelope.dry_run === true && Array.isArray(envelope.matched_sessions)) {
    const names = envelope.matched_sessions.filter(
      (s): s is string => typeof s === "string",
    );
    return {
      title: `agentelegraph: dry-run (${names.length})`,
      message: appendAwarenessFooter(
        `📤 ❯❯❯ [dry-run] ${names.map((n) => `🤖·${n}`).join(", ")}`,
        awareness,
      ),
    };
  }
  if (Array.isArray(envelope.deliveries) && envelope.deliveries.length > 0) {
    const parts: string[] = [];
    for (const d of envelope.deliveries) {
      if (typeof d === "object" && d !== null) {
        const inner = (d as Record<string, unknown>).message as
          | Record<string, unknown>
          | undefined;
        if (inner && typeof inner.to_session === "string") {
          const seq = typeof inner.id === "number" ? ` 🔖·${inner.id}` : "";
          parts.push(`🤖·${inner.to_session}${seq}`);
        }
      }
    }
    if (parts.length > 0) {
      return {
        title: `agentelegraph: sent to ${parts.length} peers`,
        message: appendAwarenessFooter(`📤 ❯❯❯ ${parts.join(", ")}`, awareness),
      };
    }
  }
  return undefined;
}

function formatRevokeToast(
  envelope: Record<string, unknown>,
): { title: string; message: string } | undefined {
  const msg = envelope.message as Record<string, unknown> | null | undefined;
  if (!msg || typeof msg.to_session !== "string" || typeof msg.id !== "number") {
    return undefined;
  }
  const awareness = extractCallerAwareness(envelope.caller_awareness);
  return {
    title: "agentelegraph: message revoked",
    message: appendAwarenessFooter(
      `↩️ ❯ 🤖·${msg.to_session}  🔖·${msg.id} revoked`,
      awareness,
    ),
  };
}

function formatQueryToast(
  envelope: Record<string, unknown>,
): { title: string; message: string } | undefined {
  if (!Array.isArray(envelope.items)) {
    return undefined;
  }
  const awareness = extractCallerAwareness(envelope.caller_awareness);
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
      message: appendAwarenessFooter(
        names.length > 0 ? names.join(", ") : "No active sessions",
        awareness,
      ),
    };
  }
  const count = envelope.items.length;
  const viewLabels: Readonly<Record<string, readonly [string, string]>> = {
    messages: ["message", "No matching messages"],
    threads: ["thread", "No matching threads"],
    summary: ["summary bucket", "No summary buckets"],
  };
  const label = viewLabels[view];
  if (!label) {
    return undefined;
  }
  const [noun, emptyText] = label;
  const plural = count === 1 ? "" : "s";
  const title =
    view === "summary"
      ? `agentelegraph: summary (${count} bucket${plural})`
      : `agentelegraph: ${count} ${noun}${plural}`;
  const body = count > 0 ? `Matched ${count} ${noun}${plural}` : emptyText;
  return {
    title,
    message: appendAwarenessFooter(body, awareness),
  };
}

function formatAckToast(
  envelope: Record<string, unknown>,
): { title: string; message: string } | undefined {
  const msg = envelope.message as Record<string, unknown> | null | undefined;
  if (!msg || typeof msg.id !== "number") {
    return undefined;
  }
  const awareness = extractCallerAwareness(envelope.caller_awareness);
  const ackState = typeof msg.ack_state === "string" ? msg.ack_state : "updated";
  const note =
    typeof msg.ack_note === "string" && msg.ack_note.trim().length > 0
      ? ` (${msg.ack_note.trim()})`
      : "";
  return {
    title: `agentelegraph: ack ${ackState}`,
    message: appendAwarenessFooter(`✅ ❯ 🔖·${msg.id} ${ackState}${note}`, awareness),
  };
}

function toastTitleForMessages(messages: InboundMessage[]): string {
  if (messages.length === 1) {
    const kind = alertKindOf(messages[0]);
    if (kind === ALERT_KIND_UNREAD_TIMEOUT) {
      return "agentelegraph: unread timeout alert";
    }
    if (kind === ALERT_KIND_ACK_TIMEOUT) {
      return "agentelegraph: ack timeout alert";
    }
    return `agentelegraph: message from ${messages[0].from_session}`;
  }
  return `agentelegraph: ${messages.length} messages`;
}

function injectCredentialsForTool(
  toolKind: BrokerToolKind,
  args: Record<string, unknown>,
  cached: CachedRegistration | undefined,
): void {
  if (!cached) {
    return;
  }
  const identityField = BROKER_TOOL_IDENTITY_FIELD[toolKind];
  const explicitId =
    typeof args[identityField] === "string" ? args[identityField].trim() : "";

  if (!explicitId) {
    args[identityField] = cached.session_id;
  }

  const effectiveId = explicitId || cached.session_id;
  const hasExplicitSecret =
    typeof args.session_secret === "string" && args.session_secret.trim().length > 0;
  if (!hasExplicitSecret && effectiveId === cached.session_id && cached.session_secret.length > 0) {
    args.session_secret = cached.session_secret;
  }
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

async function closeMcpListenerSession(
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

export const AgentelegraphPlugin = async ({ client, directory }: PluginContext) => {
  const registrations = new Map<string, CachedRegistration>();
  const activeListeners = new Map<string, AbortController>();
  const inFlightPreRegistrations = new Map<string, Promise<void>>();
  const pendingWaitContext = new Map<
    string,
    { openCodeSessionId: string; sessionId?: string; mode: RegisterMode }
  >();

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

  const stopListener = (openCodeSessionId: string) => {
    const existing = activeListeners.get(openCodeSessionId);
    if (existing) {
      existing.abort();
      activeListeners.delete(openCodeSessionId);
    }
  };

  const showRegistrationToast = async (
    reg: CachedRegistration,
    awareness?: CallerAwareness,
  ) => {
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

  const preRegisterSession = async (
    openCodeSessionId: string,
    eventTitle?: string,
  ): Promise<void> => {
    if (parseEnvBool("AGENTELEGRAPH_DISABLE", false)) {
      return;
    }
    if (getCachedRegistration(openCodeSessionId)) {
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

        const meaningfulTitle = isDefaultAutoTitle(currentTitle) ? "" : currentTitle;
        const resolvedName = meaningfulTitle || launchName;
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
        const muxMetadata = collectMuxPaneMetadata();
        if (Object.keys(muxMetadata).length > 0) {
          registerPayload.metadata = muxMetadata;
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

        saveRegistration(openCodeSessionId, reg);
        if (currentTitle !== reg.session_id) {
          await client.session
            .update({
              path: { id: openCodeSessionId },
              body: { title: reg.session_id },
            })
            .catch(() => undefined);
        }
        await syncMuxTitleBestEffort(reg.session_id);
        const regEnvelope = unwrapEnvelopeMatching(
          body,
          (obj) => typeof obj.session_secret === "string" && typeof obj.session === "object",
        );
        await showRegistrationToast(
          reg,
          extractCallerAwareness(regEnvelope?.caller_awareness),
        );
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
      const toolKind = classifyBrokerTool(input.tool);
      if (!toolKind) {
        return;
      }

      const pendingPreReg = inFlightPreRegistrations.get(input.sessionID);
      if (pendingPreReg) {
        await pendingPreReg.catch(() => undefined);
      }

      const cached = getCachedRegistration(input.sessionID);

      if (toolKind === "wait") {
        injectCredentialsForTool("wait", output.args, cached);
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
          output.args.mode = cached?.mode ?? resolveLaunchMode();
        }
        const waitSessionId =
          typeof output.args.session_id === "string" &&
          output.args.session_id.trim().length > 0
            ? output.args.session_id.trim()
            : cached?.session_id;
        const waitMode =
          normalizeRegisterMode(
            typeof output.args.mode === "string" ? output.args.mode.trim() : undefined,
          ) ??
          cached?.mode ??
          resolveLaunchMode();
        pendingWaitContext.set(input.callID, {
          openCodeSessionId: input.sessionID,
          sessionId: waitSessionId,
          mode: waitMode,
        });
        return;
      }

      if (toolKind !== "register") {
        injectCredentialsForTool(toolKind, output.args, cached);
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
        output.args.mode = cached?.mode ?? resolveLaunchMode();
      }

      const mergedMetadata = mergeMissingMetadata(output.args, collectMuxPaneMetadata());
      if (mergedMetadata !== undefined) {
        output.args.metadata = mergedMetadata;
      }

      const requested =
        typeof output.args.session_id === "string" ? output.args.session_id.trim() : "";

      const res = await client.session.get({ path: { id: input.sessionID } });
      const currentTitle = res.data?.title?.trim() ?? "";
      const hasMeaningfulTitle = !isDefaultAutoTitle(currentTitle);

      let resolvedName: string;
      if (!hasMeaningfulTitle && !requested) {
        const dirBase = pathBasename(directory);
        const safeDirBase =
          dirBase === BROKER_SYSTEM_SESSION_ID
            ? `${BROKER_SYSTEM_SESSION_ID}-dev`
            : dirBase;
        resolvedName =
          readEnv("AGENTELEGRAPH_LAUNCH_NAME") || safeDirBase || "session";
        await client.session.update({
          path: { id: input.sessionID },
          body: { title: resolvedName },
        });
        output.args.session_id = resolvedName;
      } else if (!hasMeaningfulTitle && requested) {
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

      output.args.session_id = resolvedName;
      injectCredentialsForTool("register", output.args, cached);
    },

    "tool.execute.after": async (
      input: ToolExecuteAfterInput,
      output: ToolExecuteAfterOutput,
    ) => {
      const toolKind = classifyBrokerTool(input.tool);
      if (!toolKind) {
        return;
      }

      if (toolKind === "register") {
        const reg = extractRegistration(output.output);
        if (!reg) {
          return;
        }
        saveRegistration(input.sessionID, reg);
        await syncMuxTitleBestEffort(reg.session_id);
        const regEnvelope = unwrapEnvelopeMatching(
          output.output,
          (obj) => typeof obj.session_secret === "string" && typeof obj.session === "object",
        );
        if (regEnvelope?.echo_rendered !== true) {
          await showRegistrationToast(
            reg,
            extractCallerAwareness(regEnvelope?.caller_awareness),
          );
        }
        if (reg.mode === "listen") {
          startListener(input.sessionID, reg);
        } else {
          stopListener(input.sessionID);
        }
        return;
      }

      if (toolKind === "send") {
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

      if (toolKind === "revoke") {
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

      if (toolKind === "ack") {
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

      if (toolKind === "query") {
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

      // toolKind === "wait"
      const waitCtx = pendingWaitContext.get(input.callID);
      pendingWaitContext.delete(input.callID);

      const envelope = extractWaitEnvelope(output.output);
      if (!envelope) {
        return;
      }

      if (envelope.session_secret) {
        const existing = getCachedRegistration(input.sessionID);
        if (existing) {
          if (!waitCtx?.sessionId || waitCtx.sessionId === existing.session_id) {
            saveRegistration(input.sessionID, {
              ...existing,
              session_secret: envelope.session_secret,
            });
          }
        } else if (waitCtx?.sessionId) {
          saveRegistration(input.sessionID, {
            session_id: waitCtx.sessionId,
            session_secret: envelope.session_secret,
            mode: waitCtx.mode,
          });
        }
      }

      if (envelope.echo_rendered === true) {
        return;
      }
      if (envelope.messages.length === 0) {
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
        deleteRegistrationFromDisk(deletedId);
        for (const [callId, ctx] of pendingWaitContext.entries()) {
          if (ctx.openCodeSessionId === deletedId) {
            pendingWaitContext.delete(callId);
          }
        }
      }
    },
  };
};

export default AgentelegraphPlugin;
