import type { BrokerToolKind, CallerAwareness, InboundMessage, WaitEnvelope } from "./types.ts";
import {
  ALERT_KIND_ACK_TIMEOUT,
  ALERT_KIND_UNREAD_TIMEOUT,
  ALERT_META_KIND_KEY,
  BROKER_SYSTEM_SESSION_ID,
  DEFAULT_UNREAD_ALERT_PREFIX,
  OUTBOUND_AWARENESS_MAX_ITEMS,
} from "./types.ts";

export interface ToolToastRule {
  readonly match: (obj: Record<string, unknown>) => boolean;
  readonly format: (obj: Record<string, unknown>) => { title: string; body: string } | undefined;
}

export function formatDurationSeconds(seconds: number): string {
  let rem = Math.max(0, Math.floor(seconds));
  if (rem === 0) {
    return "0s";
  }
  const parts: string[] = [];
  for (const [label, size] of [
    ["d", 86_400],
    ["h", 3_600],
    ["m", 60],
    ["s", 1],
  ] as const) {
    if (rem >= size) {
      parts.push(`${Math.floor(rem / size)}${label}`);
      rem %= size;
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
  return kind === ALERT_KIND_UNREAD_TIMEOUT || kind === ALERT_KIND_ACK_TIMEOUT ? kind : undefined;
}

function parseNonNegInt(raw: string | undefined): number | undefined {
  if (!raw) {
    return undefined;
  }
  const n = Number(raw.trim());
  return Number.isInteger(n) && n >= 0 ? n : undefined;
}

export function formatInboundPlain(msg: InboundMessage): string {
  const kind = alertKindOf(msg);
  const thread = typeof msg.thread_id === "string" ? msg.thread_id.trim() : "";
  if (kind) {
    const meta = msg.metadata ?? {};
    const waited = parseNonNegInt(meta["agentelegraph.waited_seconds"]);
    const originalTo = meta["agentelegraph.original_to_session"]?.trim() ?? "";
    const originalId = parseNonNegInt(meta["agentelegraph.original_message_id"]);
    const status = meta["agentelegraph.recipient_status"]?.trim() ?? "";
    const ackState = meta["agentelegraph.ack_state"]?.trim() ?? "";
    const isAck = kind === ALERT_KIND_ACK_TIMEOUT;
    const prefix = isAck
      ? waited !== undefined
        ? `${DEFAULT_UNREAD_ALERT_PREFIX} Ack lease expired after ${formatDurationSeconds(waited)}:`
        : `${DEFAULT_UNREAD_ALERT_PREFIX} Ack lease expired:`
      : waited !== undefined
        ? `${DEFAULT_UNREAD_ALERT_PREFIX} Unread after ${formatDurationSeconds(waited)}:`
        : DEFAULT_UNREAD_ALERT_PREFIX;
    const badges = [
      ...(originalTo ? [`🤖·${originalTo}`] : []),
      ...(thread ? [`🧵·"${thread}"`] : []),
      `🔖·${originalId ?? msg.id}`,
    ];
    const details = isAck
      ? [ackState ? `still ${ackState}` : "", status].filter(Boolean).join(", ")
      : status
        ? `still pending, ${status}`
        : "";
    const header = `${prefix} ${badges.join("  ")}${details ? ` (${details})` : ""}`;
    const structured =
      waited !== undefined &&
      originalTo.length > 0 &&
      originalId !== undefined &&
      status.length > 0 &&
      (!isAck || ackState.length > 0);
    const lines = (msg.body ?? "")
      .replace(/\r\n/g, "\n")
      .split("\n")
      .filter((line, idx, arr) => !(idx === arr.length - 1 && line === ""));
    return structured && lines.length <= 1
      ? header
      : lines.length > 0
        ? `${header}\n${lines.join("\n")}`
        : header;
  }
  const threadBadge = thread ? `  🧵·"${thread}"` : "";
  return `📩 ❮❮❮ 🤖·${msg.from_session}${threadBadge}  🔖·${msg.id}\n${msg.body ?? ""}`;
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
        const alertPart =
          item.unread_alert_in_seconds === 0
            ? ", alert due"
            : typeof item.unread_alert_in_seconds === "number" && item.unread_alert_in_seconds > 0
              ? `, alert in ${formatDurationSeconds(item.unread_alert_in_seconds)}`
              : "";
        return `${target} (${item.recipient_status}, ${formatDurationSeconds(item.age_seconds)} ago${alertPart})`;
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

export function appendAwarenessFooter(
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
  return trimmed.includes(footer) ? trimmed : `${trimmed}\n\n${footer}`;
}

export function renderInboundForToast(envelope: WaitEnvelope): string {
  const base = envelope.rendered ?? envelope.messages.map(formatInboundPlain).join("\n");
  return appendAwarenessFooter(base, envelope.caller_awareness);
}

export function toastTitleForMessages(messages: InboundMessage[]): string {
  if (messages.length !== 1) {
    return `agentelegraph: ${messages.length} messages`;
  }
  const kind = alertKindOf(messages[0]);
  if (kind === ALERT_KIND_UNREAD_TIMEOUT) {
    return "agentelegraph: unread timeout alert";
  }
  if (kind === ALERT_KIND_ACK_TIMEOUT) {
    return "agentelegraph: ack timeout alert";
  }
  return `agentelegraph: message from ${messages[0].from_session}`;
}

export const TOOL_TOAST_RULES: Readonly<Partial<Record<BrokerToolKind, ToolToastRule>>> = {
  send: {
    match: (obj) =>
      typeof obj.message === "object" ||
      Array.isArray(obj.deliveries) ||
      Array.isArray(obj.matched_sessions),
    format: (obj) => {
      const msg = obj.message as Record<string, unknown> | null | undefined;
      if (msg && typeof msg.to_session === "string" && typeof msg.id === "number") {
        const thread =
          typeof msg.thread_id === "string" && msg.thread_id.trim()
            ? `  🧵·"${msg.thread_id.trim()}"`
            : "";
        const warn =
          typeof obj.recipient_warning === "string" && obj.recipient_warning.trim()
            ? `\n${obj.recipient_warning.trim()}`
            : "";
        return {
          title: `agentelegraph: sent to ${msg.to_session}`,
          body: `📤 ❯❯❯ 🤖·${msg.to_session}${thread}  🔖·${msg.id}${warn}`,
        };
      }
      if (obj.dry_run === true && Array.isArray(obj.matched_sessions)) {
        const names = obj.matched_sessions.filter((s): s is string => typeof s === "string");
        return {
          title: `agentelegraph: dry-run (${names.length})`,
          body: `📤 ❯❯❯ [dry-run] ${names.map((n) => `🤖·${n}`).join(", ")}`,
        };
      }
      if (Array.isArray(obj.deliveries) && obj.deliveries.length > 0) {
        const parts = obj.deliveries
          .map((d) =>
            typeof d === "object" && d !== null
              ? (d as Record<string, unknown>).message
              : undefined,
          )
          .filter(
            (m): m is Record<string, unknown> =>
              typeof m === "object" &&
              m !== null &&
              typeof (m as Record<string, unknown>).to_session === "string",
          )
          .map((m) => `🤖·${m.to_session}${typeof m.id === "number" ? ` 🔖·${m.id}` : ""}`);
        return parts.length > 0
          ? { title: `agentelegraph: sent to ${parts.length} peers`, body: `📤 ❯❯❯ ${parts.join(", ")}` }
          : undefined;
      }
      return undefined;
    },
  },
  revoke: {
    match: (obj) => typeof obj.message === "object",
    format: (obj) => {
      const msg = obj.message as Record<string, unknown> | null | undefined;
      return msg && typeof msg.to_session === "string" && typeof msg.id === "number"
        ? {
            title: "agentelegraph: message revoked",
            body: `↩️ ❯ 🤖·${msg.to_session}  🔖·${msg.id} revoked`,
          }
        : undefined;
    },
  },
  ack: {
    match: (obj) => typeof obj.message === "object",
    format: (obj) => {
      const msg = obj.message as Record<string, unknown> | null | undefined;
      if (!msg || typeof msg.id !== "number") {
        return undefined;
      }
      const state = typeof msg.ack_state === "string" ? msg.ack_state : "updated";
      const note =
        typeof msg.ack_note === "string" && msg.ack_note.trim()
          ? ` (${msg.ack_note.trim()})`
          : "";
      return { title: `agentelegraph: ack ${state}`, body: `✅ ❯ 🔖·${msg.id} ${state}${note}` };
    },
  },
  query: {
    match: (obj) => typeof obj.view === "string" && Array.isArray(obj.items),
    format: (obj) => {
      const view = String(obj.view);
      const items = obj.items as unknown[];
      if (view === "sessions") {
        const names = items
          .filter(
            (e): e is Record<string, unknown> =>
              typeof e === "object" &&
              e !== null &&
              typeof (e as Record<string, unknown>).session_id === "string",
          )
          .map((e) => `${e.session_id}${typeof e.vendor === "string" ? ` (${e.vendor})` : ""}`);
        return {
          title: `agentelegraph: ${names.length} active session${names.length === 1 ? "" : "s"}`,
          body: names.length > 0 ? names.join(", ") : "No active sessions",
        };
      }
      const labels: Readonly<Record<string, readonly [string, string]>> = {
        messages: ["message", "No matching messages"],
        threads: ["thread", "No matching threads"],
        summary: ["summary bucket", "No summary buckets"],
      };
      const label = labels[view];
      if (!label) {
        return undefined;
      }
      const plural = items.length === 1 ? "" : "s";
      return {
        title:
          view === "summary"
            ? `agentelegraph: summary (${items.length} bucket${plural})`
            : `agentelegraph: ${items.length} ${label[0]}${plural}`,
        body: items.length > 0 ? `Matched ${items.length} ${label[0]}${plural}` : label[1],
      };
    },
  },
};
