import {
  chmodSync,
  mkdirSync,
  readFileSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { isAbsolute, join } from "node:path";

import type { CachedRegistration } from "./types.ts";
import { MAX_SANITIZED_STEM_PREFIX_LEN } from "./types.ts";
import { normalizeRegisterMode, parseJsonSafe, readEnv, resolveHomeDir } from "./env.ts";

const FNV1A64_OFFSET = 0xcbf29ce484222325n;
const FNV1A64_PRIME = 0x100000001b3n;
const UINT64_MASK = 0xffffffffffffffffn;
const UTF8_ENCODER = new TextEncoder();

export function fnv1a64Hex(input: string): string {
  let hash = FNV1A64_OFFSET;
  for (const b of UTF8_ENCODER.encode(input)) {
    hash ^= BigInt(b);
    hash = (hash * FNV1A64_PRIME) & UINT64_MASK;
  }
  return hash.toString(16).padStart(16, "0");
}

export function sanitizeStateSessionFilename(openCodeSessionId: string): string | undefined {
  const trimmed = openCodeSessionId.trim();
  if (!trimmed) {
    return undefined;
  }
  let lossy = false;
  let sanitized = "";
  for (const b of UTF8_ENCODER.encode(trimmed)) {
    const safe =
      (b >= 0x61 && b <= 0x7a) ||
      (b >= 0x41 && b <= 0x5a) ||
      (b >= 0x30 && b <= 0x39) ||
      b === 0x2d ||
      b === 0x5f ||
      b === 0x2e;
    sanitized += safe ? String.fromCharCode(b) : "_";
    if (!safe) {
      lossy = true;
    }
  }
  if (sanitized === "." || sanitized === ".." || /^\.+$/.test(sanitized)) {
    lossy = true;
    sanitized = "entry";
  }
  if (!lossy && sanitized.length <= MAX_SANITIZED_STEM_PREFIX_LEN) {
    return `${sanitized}.json`;
  }
  return `${sanitized.slice(0, MAX_SANITIZED_STEM_PREFIX_LEN)}-${fnv1a64Hex(trimmed)}.json`;
}

export function resolveStateDir(): string | undefined {
  const xdgStateHome = readEnv("XDG_STATE_HOME");
  if (xdgStateHome && isAbsolute(xdgStateHome)) {
    return join(xdgStateHome, "agentelegraph", "opencode");
  }
  const home = resolveHomeDir();
  return home ? join(home, ".local", "state", "agentelegraph", "opencode") : undefined;
}

export function resolveStateFilePath(openCodeSessionId: string): string | undefined {
  const dir = resolveStateDir();
  const filename = sanitizeStateSessionFilename(openCodeSessionId);
  return dir && filename ? join(dir, filename) : undefined;
}

export function persistRegistrationToDisk(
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
        schema_version: 1,
        session_id: reg.session_id,
        session_secret: reg.session_secret,
        vendor: "opencode",
        mode: reg.mode,
        updated_at_ms: Date.now(),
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

export function loadRegistrationFromDisk(
  openCodeSessionId: string,
): CachedRegistration | undefined {
  const filePath = resolveStateFilePath(openCodeSessionId);
  if (!filePath) {
    return undefined;
  }
  try {
    const parsed = parseJsonSafe(readFileSync(filePath, "utf8"));
    if (typeof parsed !== "object" || parsed === null) {
      return undefined;
    }
    const obj = parsed as Record<string, unknown>;
    const sessionId = typeof obj.session_id === "string" ? obj.session_id.trim() : "";
    const sessionSecret = typeof obj.session_secret === "string" ? obj.session_secret.trim() : "";
    if (!sessionId || !sessionSecret) {
      return undefined;
    }
    return {
      session_id: sessionId,
      session_secret: sessionSecret,
      mode: normalizeRegisterMode(obj.mode) ?? "listen",
    };
  } catch {
    return undefined;
  }
}

export function deleteRegistrationFromDisk(openCodeSessionId: string): void {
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
