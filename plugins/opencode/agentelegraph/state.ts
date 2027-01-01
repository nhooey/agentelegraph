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

import type { CachedRegistration } from "./types.ts";
import { normalizeRegisterMode, parseJsonSafe, readEnv } from "./env.ts";

export function resolveStateDir(): string | undefined {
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

export function sanitizeStateSessionFilename(openCodeSessionId: string): string | undefined {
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

export function loadRegistrationFromDisk(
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
