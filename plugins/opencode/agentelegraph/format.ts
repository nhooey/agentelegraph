import type { CallerAwareness, InboundMessage, WaitEnvelope } from "./types.ts";
import {
  ALERT_KIND_ACK_TIMEOUT,
  ALERT_KIND_UNREAD_TIMEOUT,
  ALERT_META_ACK_STATE_KEY,
  ALERT_META_KIND_KEY,
  ALERT_META_ORIGINAL_MESSAGE_ID_KEY,
  ALERT_META_ORIGINAL_TO_SESSION_KEY,
  ALERT_META_RECIPIENT_STATUS_KEY,
  ALERT_META_WAITED_SECONDS_KEY,
  BROKER_SYSTEM_SESSION_ID,
  DEFAULT_UNREAD_ALERT_PREFIX,
  OUTBOUND_AWARENESS_MAX_ITEMS,
} from "./types.ts";
import { extractCallerAwareness } from "./envelopes.ts";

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

export function alertKindOf(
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

export function parsePositiveInt(raw: string | undefined): number | undefined {
  if (!raw) {
    return undefined;
  }
  const n = Number(raw.trim());
  return Number.isInteger(n) && n >= 0 ? n : undefined;
}

export function formatBrokerAlertPlain(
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

export function formatInboundPlain(msg: InboundMessage): string {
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

export function formatSendToast(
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

export function formatRevokeToast(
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

export function formatQueryToast(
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

export function formatAckToast(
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

export function toastTitleForMessages(messages: InboundMessage[]): string {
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
