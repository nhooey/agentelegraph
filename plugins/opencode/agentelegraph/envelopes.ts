import type {
  CachedRegistration,
  CallerAwareness,
  InboundMessage,
  PendingOutboundSummary,
  WaitEnvelope,
} from "./types.ts";
import { normalizeRegisterMode, parseJsonSafe } from "./env.ts";

const MAX_ENVELOPE_UNWRAP_DEPTH = 6;
const ENVELOPE_WRAPPER_KEYS = [
  "structuredContent",
  "structured_content",
  "content",
  "result",
  "output",
] as const;

export function isStringRecord(value: unknown): value is Record<string, string> {
  return (
    typeof value === "object" &&
    value !== null &&
    !Array.isArray(value) &&
    Object.values(value).every((v) => typeof v === "string")
  );
}

export function isInboundMessage(
  value: unknown,
  allowMetadataOnly = false,
): value is InboundMessage {
  if (typeof value !== "object" || value === null) {
    return false;
  }
  const rec = value as Record<string, unknown>;
  if (typeof rec.id !== "number" || typeof rec.from_session !== "string") {
    return false;
  }
  return (
    typeof rec.body === "string" ||
    (allowMetadataOnly && (rec.body === undefined || rec.body === null))
  );
}

export function extractCallerAwareness(raw: unknown): CallerAwareness | undefined {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    return undefined;
  }
  const obj = raw as Record<string, unknown>;
  const pendingOutbound: PendingOutboundSummary[] = [];
  for (const item of Array.isArray(obj.pending_outbound) ? obj.pending_outbound : []) {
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
  return pendingOutboundTotal === 0 && pendingInboundCount === 0
    ? undefined
    : {
        pending_outbound: pendingOutbound,
        pending_outbound_total: pendingOutboundTotal,
        pending_inbound_count: pendingInboundCount,
      };
}

export function unwrapEnvelopeMatching(
  raw: unknown,
  predicate: (obj: Record<string, unknown>) => boolean,
  depth = 0,
): Record<string, unknown> | undefined {
  if (depth > MAX_ENVELOPE_UNWRAP_DEPTH || raw === null || raw === undefined) {
    return undefined;
  }
  if (typeof raw === "string") {
    const parsed = parseJsonSafe(raw);
    return parsed !== undefined ? unwrapEnvelopeMatching(parsed, predicate, depth + 1) : undefined;
  }
  if (Array.isArray(raw)) {
    for (const block of raw) {
      if (
        typeof block === "object" &&
        block !== null &&
        typeof (block as Record<string, unknown>).text === "string"
      ) {
        const inner = unwrapEnvelopeMatching(
          (block as Record<string, unknown>).text,
          predicate,
          depth + 1,
        );
        if (inner) {
          return inner;
        }
      }
    }
    return undefined;
  }
  if (typeof raw === "object") {
    const obj = raw as Record<string, unknown>;
    if (predicate(obj)) {
      return obj;
    }
    for (const key of ENVELOPE_WRAPPER_KEYS) {
      if (obj[key] !== undefined && obj[key] !== null) {
        const found = unwrapEnvelopeMatching(obj[key], predicate, depth + 1);
        if (found) {
          return found;
        }
      }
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
  const messages = envelope.messages
    .filter((item): item is InboundMessage => isInboundMessage(item, rendered !== undefined))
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
  const sessionId =
    typeof envelope.session_id === "string" && envelope.session_id.trim().length > 0
      ? envelope.session_id.trim()
      : undefined;
  const sessionSecret =
    typeof envelope.session_secret === "string" && envelope.session_secret.trim().length > 0
      ? envelope.session_secret.trim()
      : undefined;
  return {
    messages,
    rendered,
    echo_rendered: envelope.echo_rendered === true,
    timed_out: envelope.timed_out === true,
    cancelled: envelope.cancelled === true,
    broker_restarting: envelope.broker_restarting === true,
    session_id: sessionId,
    session_secret: sessionSecret,
    caller_awareness: extractCallerAwareness(envelope.caller_awareness),
  };
}

export function extractRegistration(rawOutput: unknown): CachedRegistration | undefined {
  const envelope = unwrapEnvelopeMatching(
    rawOutput,
    (obj) => typeof obj.session_secret === "string" && typeof obj.session === "object",
  );
  const session = envelope?.session as Record<string, unknown> | null | undefined;
  const sessionId = typeof session?.session_id === "string" ? session.session_id.trim() : "";
  const sessionSecret =
    typeof envelope?.session_secret === "string" ? envelope.session_secret.trim() : "";
  if (!sessionId || !sessionSecret) {
    return undefined;
  }
  return {
    session_id: sessionId,
    session_secret: sessionSecret,
    mode: normalizeRegisterMode(envelope?.mode) ?? "listen",
  };
}
