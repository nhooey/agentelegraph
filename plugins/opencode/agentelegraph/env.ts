import type {
  BrokerToolKind,
  CachedRegistration,
  PlannedMuxCommand,
  RegisterMode,
} from "./types.ts";
import {
  BROKER_TOOL_IDENTITY_FIELD,
  BROKER_TOOL_KINDS,
  DEFAULT_BROKER_URL,
  MAX_SESSION_METADATA_ENTRIES,
  MAX_SESSION_METADATA_VALUE_BYTES,
  MUX_COMMAND_TIMEOUT_MS,
  MUX_PANE_METADATA_ENV_MAP,
} from "./types.ts";

export function readEnv(key: string): string | undefined {
  try {
    const env = (globalThis as { process?: { env?: Record<string, string | undefined> } })
      .process?.env;
    const raw = env?.[key]?.trim();
    return raw && raw.length > 0 ? raw : undefined;
  } catch {
    return undefined;
  }
}

export function readFirstEnv(keys: readonly string[]): string | undefined {
  for (const key of keys) {
    const val = readEnv(key);
    if (val !== undefined) {
      return val;
    }
  }
  return undefined;
}

export function parseBoolString(raw: string | undefined, defaultValue: boolean): boolean {
  const lower = raw?.toLowerCase();
  if (lower === "false" || lower === "0" || lower === "no" || lower === "off") {
    return false;
  }
  if (lower === "true" || lower === "1" || lower === "yes" || lower === "on") {
    return true;
  }
  return defaultValue;
}

export function parseEnvBool(keys: string | readonly string[], defaultValue: boolean): boolean {
  const raw = typeof keys === "string" ? readEnv(keys) : readFirstEnv(keys);
  return parseBoolString(raw, defaultValue);
}

export function isDefaultAutoTitle(title: string): boolean {
  const trimmed = title.trim();
  return trimmed.length === 0 || /^New session\s*-/i.test(trimmed);
}

export function formatHostForUrl(host: string): string {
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
      ["AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE"],
      true,
    )
  ) {
    return [];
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

export async function runBestEffortCommand(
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

export async function syncTerminalTitleBestEffort(title: string): Promise<void> {
  const commands = planMuxTitleCommands(title);
  for (const cmd of commands) {
    await runBestEffortCommand(cmd.program, cmd.args);
  }
}

export function normalizeRegisterMode(raw: unknown): RegisterMode | undefined {
  if (raw === "listen" || raw === "on-demand" || raw === "send-only") {
    return raw;
  }
  return undefined;
}

export function resolveLaunchMode(): RegisterMode {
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

export function pathBasename(dirPath: string | undefined): string {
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

export function hasControlCharacter(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) {
      return true;
    }
  }
  return false;
}

export function normalizeSafeMetadataValue(raw: string | undefined): string | undefined {
  if (!raw) {
    return undefined;
  }
  const trimmed = raw.trim();
  if (!trimmed) {
    return undefined;
  }
  if (hasControlCharacter(trimmed)) {
    return undefined;
  }
  if (Buffer.byteLength(trimmed, "utf8") > MAX_SESSION_METADATA_VALUE_BYTES) {
    return undefined;
  }
  return trimmed;
}

export function collectMuxPaneMetadata(): Record<string, string> {
  const result: Record<string, string> = {};
  for (const [envKey, metaKey] of MUX_PANE_METADATA_ENV_MAP) {
    const clean = normalizeSafeMetadataValue(readEnv(envKey));
    if (clean !== undefined) {
      result[metaKey] = clean;
    }
  }
  return result;
}

export function mergeMissingMetadata(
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

export function matchesBrokerTool(toolName: string, shortName: string): boolean {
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

export function classifyBrokerTool(toolName: string): BrokerToolKind | undefined {
  for (const kind of BROKER_TOOL_KINDS) {
    if (matchesBrokerTool(toolName, kind)) {
      return kind;
    }
  }
  return undefined;
}

export function injectCredentialsForTool(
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

export function parseJsonSafe(raw: string): unknown {
  try {
    return JSON.parse(raw);
  } catch {
    return undefined;
  }
}
