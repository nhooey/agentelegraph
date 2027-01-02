import type {
  PluginEvent,
  PluginRuntime,
  ToolExecuteAfterInput,
  ToolExecuteAfterOutput,
  ToolExecuteBeforeInput,
  ToolExecuteBeforeOutput,
} from "./types.ts";
import {
  BROKER_SYSTEM_SESSION_ID,
  PRE_REGISTER_TIMEOUT_MS,
} from "./types.ts";
import {
  classifyBrokerTool,
  collectMuxPaneMetadata,
  injectCredentialsForTool,
  isDefaultAutoTitle,
  mergeMissingMetadata,
  normalizeRegisterMode,
  parseEnvBool,
  parseJsonSafe,
  pathBasename,
  readEnv,
  resolveBrokerBaseUrl,
  resolveLaunchMode,
  syncTerminalTitleBestEffort,
} from "./env.ts";
import { deleteRegistrationFromDisk } from "./state.ts";
import {
  extractCallerAwareness,
  extractRegistration,
  extractWaitEnvelope,
  isInboundMessage,
  unwrapEnvelopeMatching,
} from "./envelopes.ts";
import {
  formatAckToast,
  formatQueryToast,
  formatRevokeToast,
  formatSendToast,
} from "./format.ts";

async function showInfoToast(
  runtime: PluginRuntime,
  toast: { title: string; message: string },
): Promise<void> {
  try {
    await runtime.client.tui?.showToast?.({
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

export function createPreRegisterSession(
  runtime: PluginRuntime,
): (openCodeSessionId: string, eventTitle?: string) => Promise<void> {
  return async (openCodeSessionId: string, eventTitle?: string): Promise<void> => {
    if (parseEnvBool("AGENTELEGRAPH_DISABLE", false)) {
      return;
    }
    if (runtime.getCachedRegistration(openCodeSessionId)) {
      return;
    }
    const existingInFlight = runtime.inFlightPreRegistrations.get(openCodeSessionId);
    if (existingInFlight) {
      return existingInFlight;
    }

    const work = (async () => {
      try {
        const launchName = readEnv("AGENTELEGRAPH_LAUNCH_NAME") ?? "";
        let currentTitle = eventTitle?.trim() ?? "";
        if (!currentTitle) {
          const res = await runtime.client.session
            .get({ path: { id: openCodeSessionId } })
            .catch(() => undefined);
          currentTitle = res?.data?.title?.trim() ?? "";
        }

        const meaningfulTitle = isDefaultAutoTitle(currentTitle) ? "" : currentTitle;
        const resolvedName = meaningfulTitle || launchName;
        if (!resolvedName) {
          return;
        }

        const workspace = runtime.directory?.trim() || readEnv("PWD") || "";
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

        runtime.saveRegistration(openCodeSessionId, reg);
        if (currentTitle !== reg.session_id) {
          await runtime.client.session
            .update({
              path: { id: openCodeSessionId },
              body: { title: reg.session_id },
            })
            .catch(() => undefined);
        }
        await syncTerminalTitleBestEffort(reg.session_id);
        const regEnvelope = unwrapEnvelopeMatching(
          body,
          (obj) => typeof obj.session_secret === "string" && typeof obj.session === "object",
        );
        await runtime.showRegistrationToast(
          reg,
          extractCallerAwareness(regEnvelope?.caller_awareness),
        );
        if (reg.mode === "listen") {
          runtime.startListener(openCodeSessionId, reg);
        }
      } catch {
        // Degrade cleanly when the broker is unreachable or session metadata is unavailable.
      }
    })();

    runtime.inFlightPreRegistrations.set(openCodeSessionId, work);
    try {
      await work;
    } finally {
      if (runtime.inFlightPreRegistrations.get(openCodeSessionId) === work) {
        runtime.inFlightPreRegistrations.delete(openCodeSessionId);
      }
    }
  };
}

export function createToolExecuteBeforeHook(
  runtime: PluginRuntime,
): (input: ToolExecuteBeforeInput, output: ToolExecuteBeforeOutput) => Promise<void> {
  return async (
    input: ToolExecuteBeforeInput,
    output: ToolExecuteBeforeOutput,
  ): Promise<void> => {
    const toolKind = classifyBrokerTool(input.tool);
    if (!toolKind) {
      return;
    }

    const pendingPreReg = runtime.inFlightPreRegistrations.get(input.sessionID);
    if (pendingPreReg) {
      await pendingPreReg.catch(() => undefined);
    }

    const cached = runtime.getCachedRegistration(input.sessionID);

    if (toolKind === "wait") {
      injectCredentialsForTool("wait", output.args, cached);
      if (typeof output.args.vendor !== "string" || output.args.vendor.trim().length === 0) {
        output.args.vendor = "opencode";
      }
      if (
        (typeof output.args.workspace !== "string" ||
          output.args.workspace.trim().length === 0) &&
        runtime.directory &&
        runtime.directory.trim().length > 0
      ) {
        output.args.workspace = runtime.directory.trim();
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
      runtime.pendingWaitContext.set(input.callID, {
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
      runtime.directory &&
      runtime.directory.trim().length > 0
    ) {
      output.args.workspace = runtime.directory.trim();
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

    const res = await runtime.client.session.get({ path: { id: input.sessionID } });
    const currentTitle = res.data?.title?.trim() ?? "";
    const hasMeaningfulTitle = !isDefaultAutoTitle(currentTitle);

    let resolvedName: string;
    if (!hasMeaningfulTitle && !requested) {
      const dirBase = pathBasename(runtime.directory);
      const safeDirBase =
        dirBase === BROKER_SYSTEM_SESSION_ID
          ? `${BROKER_SYSTEM_SESSION_ID}-dev`
          : dirBase;
      resolvedName =
        readEnv("AGENTELEGRAPH_LAUNCH_NAME") || safeDirBase || "session";
      await runtime.client.session.update({
        path: { id: input.sessionID },
        body: { title: resolvedName },
      });
      output.args.session_id = resolvedName;
    } else if (!hasMeaningfulTitle && requested) {
      resolvedName = requested;
      await runtime.client.session.update({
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
  };
}

export function createToolExecuteAfterHook(
  runtime: PluginRuntime,
): (input: ToolExecuteAfterInput, output: ToolExecuteAfterOutput) => Promise<void> {
  return async (
    input: ToolExecuteAfterInput,
    output: ToolExecuteAfterOutput,
  ): Promise<void> => {
    const toolKind = classifyBrokerTool(input.tool);
    if (!toolKind) {
      return;
    }

    if (toolKind === "register") {
      const reg = extractRegistration(output.output);
      if (!reg) {
        return;
      }
      runtime.saveRegistration(input.sessionID, reg);
      await syncTerminalTitleBestEffort(reg.session_id);
      const regEnvelope = unwrapEnvelopeMatching(
        output.output,
        (obj) => typeof obj.session_secret === "string" && typeof obj.session === "object",
      );
      if (regEnvelope?.echo_rendered !== true) {
        await runtime.showRegistrationToast(
          reg,
          extractCallerAwareness(regEnvelope?.caller_awareness),
        );
      }
      if (reg.mode === "listen") {
        runtime.startListener(input.sessionID, reg);
      } else {
        runtime.stopListener(input.sessionID);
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
        await showInfoToast(runtime, toast);
      }
      if (isInboundMessage(envelope.reply)) {
        await runtime.showInboundToast({ messages: [envelope.reply] });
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
        await showInfoToast(runtime, toast);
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
        await showInfoToast(runtime, toast);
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
        await showInfoToast(runtime, toast);
      }
      return;
    }

    // toolKind === "wait"
    const waitCtx = runtime.pendingWaitContext.get(input.callID);
    runtime.pendingWaitContext.delete(input.callID);

    const envelope = extractWaitEnvelope(output.output);
    if (!envelope) {
      return;
    }

    if (envelope.session_secret) {
      const existing = runtime.getCachedRegistration(input.sessionID);
      if (existing) {
        if (!waitCtx?.sessionId || waitCtx.sessionId === existing.session_id) {
          runtime.saveRegistration(input.sessionID, {
            ...existing,
            session_secret: envelope.session_secret,
          });
        }
      } else if (waitCtx?.sessionId) {
        runtime.saveRegistration(input.sessionID, {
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

    await runtime.showInboundToast(envelope);
  };
}

export function createEventHook(
  runtime: PluginRuntime,
  preRegisterSession: (openCodeSessionId: string, eventTitle?: string) => Promise<void>,
): (payload: { event: PluginEvent }) => Promise<void> {
  return async ({ event }: { event: PluginEvent }): Promise<void> => {
    if (event?.type === "session.created") {
      const createdId =
        event.sessionID ?? event.properties?.info?.id ?? event.properties?.sessionID;
      if (typeof createdId === "string" && createdId.length > 0) {
        const createdTitle = event.title ?? event.properties?.info?.title;
        await preRegisterSession(createdId, createdTitle);
      }
      return;
    }
    if (event?.type !== "session.deleted") {
      return;
    }
    const deletedId =
      event.sessionID ?? event.properties?.info?.id ?? event.properties?.sessionID;
    if (typeof deletedId === "string" && deletedId.length > 0) {
      runtime.stopListener(deletedId);
      runtime.registrations.delete(deletedId);
      deleteRegistrationFromDisk(deletedId);
      for (const [callId, ctx] of runtime.pendingWaitContext.entries()) {
        if (ctx.openCodeSessionId === deletedId) {
          runtime.pendingWaitContext.delete(callId);
        }
      }
    }
  };
}
