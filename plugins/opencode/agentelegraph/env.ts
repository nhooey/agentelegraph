import { execFile } from "node:child_process";
import { closeSync, constants as fsConstants, openSync, readFileSync, writeSync } from "node:fs";
import { homedir } from "node:os";
import { isAbsolute, join } from "node:path";

import type {
  BrokerToolKind,
  CachedRegistration,
  MultiplexerFallback,
  PlannedMuxCommand,
  PluginConfig,
  ProgrammaticRenderPolicy,
  RegisterMode,
  TitleSyncPlan,
} from "./types.ts";
import {
  BROKER_TOOL_IDENTITY_FIELD,
  BROKER_TOOL_KINDS,
  DEFAULT_BROKER_URL,
  DEFAULT_SYSTEM_CONFIG_PATH,
  MAX_SESSION_METADATA_ENTRIES,
  MAX_SESSION_METADATA_VALUE_BYTES,
  MUX_COMMAND_TIMEOUT_MS,
  MUX_PANE_METADATA_ENV_MAP,
  PLUGIN_VERSION,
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
  const lower = raw?.trim().toLowerCase();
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

export function isPluginDisabled(): boolean {
  return parseEnvBool("AGENTELEGRAPH_DISABLE", false);
}

export function normalizeRegisterMode(raw: unknown): RegisterMode | undefined {
  return raw === "listen" || raw === "on-demand" || raw === "send-only" ? raw : undefined;
}

function normalizeProgrammaticRender(
  raw: string | undefined,
): ProgrammaticRenderPolicy | undefined {
  const lower = raw?.trim().toLowerCase();
  return lower === "auto" || lower === "always" || lower === "never" ? lower : undefined;
}

function normalizeMultiplexerFallback(
  raw: string | undefined,
): MultiplexerFallback | undefined {
  const lower = raw?.trim().toLowerCase();
  return lower === "osc2" || lower === "none" ? lower : undefined;
}

export function parseJsonSafe(raw: string): unknown {
  try {
    return JSON.parse(raw);
  } catch {
    return undefined;
  }
}

function findOutsideYamlQuotes(
  raw: string,
  match: (ch: string, idx: number) => boolean,
): number {
  let quote: "'" | '"' | null = null;
  for (let i = 0; i < raw.length; i += 1) {
    const ch = raw[i];
    if (quote === '"') {
      if (ch === "\\") {
        i += 1;
      } else if (ch === '"') {
        quote = null;
      }
    } else if (quote === "'") {
      if (ch === "'" && raw[i + 1] === "'") {
        i += 1;
      } else if (ch === "'") {
        quote = null;
      }
    } else if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (match(ch, i)) {
      return i;
    }
  }
  return -1;
}

function splitOutsideYamlQuotes(raw: string, delimiter: string): string[] {
  const parts: string[] = [];
  let rest = raw;
  while (true) {
    const idx = findOutsideYamlQuotes(rest, (ch) => ch === delimiter);
    if (idx < 0) {
      parts.push(rest);
      return parts;
    }
    parts.push(rest.slice(0, idx));
    rest = rest.slice(idx + 1);
  }
}

function stripYamlComment(raw: string): string {
  const idx = findOutsideYamlQuotes(
    raw,
    (ch, i) => ch === "#" && (i === 0 || raw[i - 1] === " " || raw[i - 1] === "\t"),
  );
  return (idx >= 0 ? raw.slice(0, idx) : raw).trim();
}

function parseYamlScalar(raw: string): string | undefined {
  const trimmed = stripYamlComment(raw);
  if (!trimmed || trimmed === "null" || trimmed === "~") {
    return undefined;
  }
  if (trimmed.startsWith('"') && trimmed.endsWith('"') && trimmed.length >= 2) {
    const parsed = parseJsonSafe(trimmed);
    return typeof parsed === "string" ? parsed : trimmed.slice(1, -1);
  }
  if (trimmed.startsWith("'") && trimmed.endsWith("'") && trimmed.length >= 2) {
    return trimmed.slice(1, -1).replace(/''/g, "'");
  }
  return trimmed;
}

function splitYamlMappingLine(line: string): readonly [string, string] | undefined {
  const idx = findOutsideYamlQuotes(
    line,
    (ch, i) => ch === ":" && (i + 1 === line.length || line[i + 1] === " " || line[i + 1] === "\t"),
  );
  if (idx <= 0) {
    return undefined;
  }
  const key = parseYamlScalar(line.slice(0, idx));
  return key ? [key, line.slice(idx + 1).trim()] : undefined;
}

export function parseConfigYaml(raw: string): Record<string, string> {
  const out: Record<string, string> = {};
  const stack: Array<{ indent: number; key: string }> = [];
  let blockScalarIndent: number | undefined;

  for (const line of raw.split(/\r?\n/)) {
    if (!line.trim()) {
      continue;
    }
    let indent = 0;
    while (indent < line.length && line[indent] === " ") {
      indent += 1;
    }
    if (indent < line.length && line[indent] === "\t") {
      continue;
    }
    if (blockScalarIndent !== undefined) {
      if (indent > blockScalarIndent) {
        continue;
      }
      blockScalarIndent = undefined;
    }
    const trimmed = line.slice(indent);
    if (trimmed.startsWith("#") || trimmed === "---" || trimmed === "...") {
      continue;
    }
    while (stack.length > 0 && stack[stack.length - 1].indent >= indent) {
      stack.pop();
    }
    if (trimmed === "-" || trimmed.startsWith("- ")) {
      stack.push({ indent, key: "-" });
      continue;
    }
    const pair = splitYamlMappingLine(trimmed);
    if (!pair) {
      continue;
    }
    const [key, rawVal] = pair;
    const strippedVal = stripYamlComment(rawVal);
    if (!strippedVal) {
      stack.push({ indent, key });
      continue;
    }
    if (strippedVal.startsWith("|") || strippedVal.startsWith(">")) {
      blockScalarIndent = indent;
      continue;
    }
    const prefix = [...stack.map((s) => s.key), key].join(".");
    if (strippedVal.startsWith("{") && strippedVal.endsWith("}")) {
      for (const entry of splitOutsideYamlQuotes(strippedVal.slice(1, -1), ",")) {
        const sub = splitYamlMappingLine(entry.trim());
        if (sub) {
          const val = parseYamlScalar(sub[1]);
          if (val !== undefined) {
            out[`${prefix}.${sub[0]}`] = val;
          }
        }
      }
      continue;
    }
    const val = parseYamlScalar(rawVal);
    if (val !== undefined) {
      out[prefix] = val;
    }
  }
  return out;
}

function readOptionalConfigFile(filePath: string | undefined): Record<string, string> {
  if (!filePath) {
    return {};
  }
  try {
    return parseConfigYaml(readFileSync(filePath, "utf8"));
  } catch {
    return {};
  }
}

export function resolveHomeDir(): string | undefined {
  return (
    readEnv("HOME") ||
    (() => {
      try {
        return homedir();
      } catch {
        return undefined;
      }
    })()
  );
}

function resolveUserConfigPath(): string | undefined {
  const xdgConfigHome = readEnv("XDG_CONFIG_HOME");
  if (xdgConfigHome && isAbsolute(xdgConfigHome)) {
    return join(xdgConfigHome, "agentelegraph", "config.yaml");
  }
  const home = resolveHomeDir();
  return home ? join(home, ".config", "agentelegraph", "config.yaml") : undefined;
}

export function loadPluginConfig(): PluginConfig {
  const systemPath = readEnv("AGENTELEGRAPH_SYSTEM_CONFIG") ?? DEFAULT_SYSTEM_CONFIG_PATH;
  const merged = {
    ...readOptionalConfigFile(systemPath),
    ...readOptionalConfigFile(resolveUserConfigPath()),
  };
  const nonEmpty = (raw: string | undefined): string | undefined => {
    const trimmed = raw?.trim();
    return trimmed && trimmed.length > 0 ? trimmed : undefined;
  };
  const host =
    readFirstEnv(["AGENTELEGRAPH_HOST", "AGENTELEGRAPH__SERVER__HOST"]) ??
    nonEmpty(merged["server.host"]) ??
    "127.0.0.1";
  const port =
    readFirstEnv(["AGENTELEGRAPH_PORT", "AGENTELEGRAPH__SERVER__PORT"]) ??
    nonEmpty(merged["server.port"]) ??
    "7337";
  const mcpPath =
    readFirstEnv(["AGENTELEGRAPH_MCP_PATH", "AGENTELEGRAPH__SERVER__MCP_PATH"]) ??
    nonEmpty(merged["server.mcp_path"]) ??
    "/mcp";
  const programmaticRender =
    normalizeProgrammaticRender(readEnv("AGENTELEGRAPH__DISPLAY__PROGRAMMATIC_RENDER")) ??
    normalizeProgrammaticRender(merged["display.programmatic_render"]) ??
    "auto";
  const syncTitle = parseBoolString(
    readEnv("AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE") ?? merged["multiplexer.sync_title"],
    true,
  );
  const fallback =
    normalizeMultiplexerFallback(readEnv("AGENTELEGRAPH__MULTIPLEXER__FALLBACK")) ??
    normalizeMultiplexerFallback(merged["multiplexer.fallback"]) ??
    "osc2";
  return {
    server: { host, port, mcpPath },
    display: { programmaticRender },
    multiplexer: { syncTitle, fallback },
  };
}

export function isDefaultAutoTitle(title: string): boolean {
  const trimmed = title.trim();
  return trimmed.length === 0 || /^New session\s*-/i.test(trimmed);
}

function isControlCode(code: number): boolean {
  return code <= 0x1f || (code >= 0x7f && code <= 0x9f);
}

export function hasControlCharacter(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    if (isControlCode(value.charCodeAt(i))) {
      return true;
    }
  }
  return false;
}

export function formatOsc2Sequence(title: string): string {
  let clean = "";
  for (let i = 0; i < title.length; i += 1) {
    if (!isControlCode(title.charCodeAt(i))) {
      clean += title[i];
    }
  }
  return `${String.fromCharCode(0x1b)}]2;${clean}${String.fromCharCode(0x07)}`;
}

export function planTitleSync(
  title: string,
  cfg: PluginConfig = loadPluginConfig(),
): TitleSyncPlan | undefined {
  const trimmed = title.trim();
  if (!trimmed || !cfg.multiplexer.syncTitle) {
    return undefined;
  }
  if (readEnv("TMUX")) {
    const tmuxPane = readEnv("TMUX_PANE");
    const args = tmuxPane
      ? ["rename-window", "-t", tmuxPane, "--", trimmed]
      : ["rename-window", "--", trimmed];
    return { kind: "commands", commands: [{ program: "tmux", args }] };
  }
  if (cfg.multiplexer.fallback === "none") {
    return undefined;
  }
  return { kind: "osc2", sequence: formatOsc2Sequence(trimmed) };
}

export function planMuxTitleCommands(title: string): PlannedMuxCommand[] {
  const plan = planTitleSync(title);
  return plan?.kind === "commands" ? plan.commands : [];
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
            opts?: { stdin?: string; stdout?: string; stderr?: string; signal?: AbortSignal },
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
          // Process already exited.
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
    await new Promise<void>((resolve) => {
      try {
        execFile(program, [...args], { signal }, () => resolve());
      } catch {
        resolve();
      }
    });
  } catch {
    // Strictly best-effort.
  }
}

export async function syncTerminalTitleBestEffort(
  title: string,
  ttyPath = "/dev/tty",
): Promise<void> {
  const plan = planTitleSync(title);
  if (!plan) {
    return;
  }
  if (plan.kind === "commands") {
    for (const cmd of plan.commands) {
      await runBestEffortCommand(cmd.program, cmd.args);
    }
    return;
  }
  try {
    const fd = openSync(ttyPath, fsConstants.O_WRONLY);
    try {
      writeSync(fd, plan.sequence);
    } finally {
      closeSync(fd);
    }
  } catch {
    // Best-effort OSC 2 write when controlling TTY is unavailable.
  }
}

export function resolveLaunchMode(): RegisterMode {
  return (
    normalizeRegisterMode(
      readFirstEnv(["AGENTELEGRAPH_LAUNCH_MODE", "AGENTELEGRAPH__LAUNCH__MODE"]),
    ) ?? "listen"
  );
}

function formatHostForUrl(host: string): string {
  const trimmed = host.trim();
  return trimmed.includes(":") && !(trimmed.startsWith("[") && trimmed.endsWith("]"))
    ? `[${trimmed}]`
    : trimmed;
}

export function resolveBrokerUrl(cfg: PluginConfig = loadPluginConfig()): string {
  const explicit = readEnv("AGENTELEGRAPH_URL");
  if (explicit) {
    return explicit;
  }
  const normalizedPath = cfg.server.mcpPath.startsWith("/")
    ? cfg.server.mcpPath
    : `/${cfg.server.mcpPath}`;
  return `http://${formatHostForUrl(cfg.server.host)}:${cfg.server.port}${normalizedPath}`;
}

export function resolveBrokerBaseUrl(cfg?: PluginConfig): string {
  const raw = resolveBrokerUrl(cfg) || DEFAULT_BROKER_URL;
  try {
    return new URL(raw).origin;
  } catch {
    return raw.replace(/\/+$/, "");
  }
}

export function jsonHeaders(): Record<string, string> {
  return {
    "Content-Type": "application/json",
    Accept: "application/json",
    "User-Agent": `agentelegraph-opencode-plugin/${PLUGIN_VERSION}`,
  };
}

export function pathBasename(dirPath: string | undefined): string {
  const trimmed = dirPath?.trim().replace(/[\\/]+$/, "");
  if (!trimmed) {
    return "";
  }
  const idx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  return idx >= 0 ? trimmed.slice(idx + 1) : trimmed;
}

export function normalizeSafeMetadataValue(raw: string | undefined): string | undefined {
  const trimmed = raw?.trim();
  if (!trimmed || hasControlCharacter(trimmed)) {
    return undefined;
  }
  return Buffer.byteLength(trimmed, "utf8") <= MAX_SESSION_METADATA_VALUE_BYTES
    ? trimmed
    : undefined;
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
  if (
    existing !== undefined &&
    existing !== null &&
    (typeof existing !== "object" || Array.isArray(existing))
  ) {
    return undefined;
  }
  const merged: Record<string, unknown> = existing
    ? { ...(existing as Record<string, unknown>) }
    : {};
  let changed = false;
  for (const [key, value] of entries) {
    const cur = merged[key];
    if (cur !== undefined && cur !== null && (typeof cur !== "string" || cur.trim().length > 0)) {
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

export function classifyBrokerTool(toolName: string): BrokerToolKind | undefined {
  for (const kind of BROKER_TOOL_KINDS) {
    if (toolName === kind) {
      return kind;
    }
    for (const sep of ["__", "_", ":", "/"]) {
      const suffix = `${sep}${kind}`;
      if (toolName.endsWith(suffix)) {
        const prefix = toolName.slice(0, -suffix.length).toLowerCase();
        if (prefix.includes("agentelegraph") || prefix.includes("broker")) {
          return kind;
        }
      }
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
  const field = BROKER_TOOL_IDENTITY_FIELD[toolKind];
  const explicitId = typeof args[field] === "string" ? args[field].trim() : "";
  if (!explicitId) {
    args[field] = cached.session_id;
  }
  const effectiveId = explicitId || cached.session_id;
  const hasSecret =
    typeof args.session_secret === "string" && args.session_secret.trim().length > 0;
  if (!hasSecret && effectiveId === cached.session_id && cached.session_secret.length > 0) {
    args.session_secret = cached.session_secret;
  }
}
