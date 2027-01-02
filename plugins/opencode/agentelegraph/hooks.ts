import type {
  CachedRegistration,
  PluginEvent,
  PluginRuntime,
  ToolExecuteAfterInput,
  ToolExecuteAfterOutput,
  ToolExecuteBeforeInput,
  ToolExecuteBeforeOutput,
} from "./types.ts";
import { BROKER_SYSTEM_SESSION_ID, PRE_REGISTER_TIMEOUT_MS } from "./types.ts";
import {
  classifyBrokerTool,
  collectMuxPaneMetadata,
  injectCredentialsForTool,
  isDefaultAutoTitle,
  isPluginDisabled,
  jsonHeaders,
  loadPluginConfig,
  mergeMissingMetadata,
  normalizeRegisterMode,
  parseJsonSafe,
  pathBasename,
  readEnv,
  resolveBrokerBaseUrl,
  resolveLaunchMode,
  syncTerminalTitleBestEffort,
} from "./env.ts";
import { deleteRegistrationFromDisk, loadRegistrationFromDisk } from "./state.ts";
import {
  extractCallerAwareness,
  extractRegistration,
  extractWaitEnvelope,
  isInboundMessage,
  unwrapEnvelopeMatching,
} from "./envelopes.ts";
import { appendAwarenessFooter, TOOL_TOAST_RULES } from "./format.ts";
import { cancelWaiterBestEffort } from "./listener.ts";

export function createPreRegisterSession(
  runtime: PluginRuntime,
): (openCodeSessionId: string, eventTitle?: string) => Promise<void> {
  return async (openCodeSessionId: string, eventTitle?: string): Promise<void> => {
    if (isPluginDisabled() || runtime.getCachedRegistration(openCodeSessionId)) {
      return;
    }
    const existingInFlight = runtime.inFlightPreRegistrations.get(openCodeSessionId);
    if (existingInFlight) {
      return existingInFlight;
    }

    const preRegController = new AbortController();
    runtime.preRegisterControllers.set(openCodeSessionId, preRegController);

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
        if (preRegController.signal.aborted) {
          return;
        }
        const resolvedName = (isDefaultAutoTitle(currentTitle) ? "" : currentTitle) || launchName;
        const workspace = runtime.directory?.trim() || readEnv("PWD") || "";
        if (!resolvedName || !workspace) {
          return;
        }

        const registerPayload: Record<string, unknown> = {
          session_id: resolvedName,
          vendor: "opencode",
          workspace,
          mode: resolveLaunchMode(),
          supports_claude_channel: false,
        };
        if (openCodeSessionId.trim().length > 0) {
          registerPayload.conversation_id = openCodeSessionId.trim();
        }
        const muxMetadata = collectMuxPaneMetadata();
        if (Object.keys(muxMetadata).length > 0) {
          registerPayload.metadata = muxMetadata;
        }

        const timeoutSignal = AbortSignal.timeout(PRE_REGISTER_TIMEOUT_MS);
        const res = await fetch(`${resolveBrokerBaseUrl()}/sessions/register`, {
          method: "POST",
          headers: jsonHeaders(),
          body: JSON.stringify(registerPayload),
          signal: AbortSignal.any([preRegController.signal, timeoutSignal]),
        });
        if (preRegController.signal.aborted || !res.ok) {
          return;
        }

        const body = parseJsonSafe(await res.text());
        const reg = extractRegistration(body);
        if (preRegController.signal.aborted || !reg) {
          return;
        }

        runtime.saveRegistration(openCodeSessionId, reg);
        if (currentTitle !== reg.session_id) {
          await runtime.client.session
            .update({ path: { id: openCodeSessionId }, body: { title: reg.session_id } })
            .catch(() => undefined);
        }
        if (preRegController.signal.aborted) {
          return;
        }
        await syncTerminalTitleBestEffort(reg.session_id, runtime.options.ttyPath);
        if (preRegController.signal.aborted) {
          return;
        }
        const regEnvelope = unwrapEnvelopeMatching(
          body,
          (obj) => typeof obj.session_secret === "string" && typeof obj.session === "object",
        );
        await runtime.showRegistrationToast(
          reg,
          extractCallerAwareness(regEnvelope?.caller_awareness),
          regEnvelope?.echo_rendered === true,
        );
        if (!preRegController.signal.aborted && reg.mode === "listen") {
          runtime.startListener(openCodeSessionId, reg);
        }
      } catch {
        // Degrade cleanly when broker is unreachable or session was deleted.
      }
    })();

    runtime.inFlightPreRegistrations.set(openCodeSessionId, work);
    try {
      await work;
    } finally {
      if (runtime.inFlightPreRegistrations.get(openCodeSessionId) === work) {
        runtime.inFlightPreRegistrations.delete(openCodeSessionId);
      }
      if (runtime.preRegisterControllers.get(openCodeSessionId) === preRegController) {
        runtime.preRegisterControllers.delete(openCodeSessionId);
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
    if (isPluginDisabled()) {
      return;
    }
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
      if (typeof output.args.vendor !== "string" || !output.args.vendor.trim()) {
        output.args.vendor = "opencode";
      }
      if (
        (typeof output.args.workspace !== "string" || !output.args.workspace.trim()) &&
        runtime.directory?.trim()
      ) {
        output.args.workspace = runtime.directory.trim();
      }
      if (typeof output.args.mode !== "string" || !normalizeRegisterMode(output.args.mode.trim())) {
        output.args.mode = cached?.mode ?? resolveLaunchMode();
      }
      const waitSessionId =
        typeof output.args.session_id === "string" && output.args.session_id.trim()
          ? output.args.session_id.trim()
          : cached?.session_id;
      const waitMode =
        normalizeRegisterMode(
          typeof output.args.mode === "string" ? output.args.mode.trim() : undefined,
        ) ??
        cached?.mode ??
        resolveLaunchMode();
      runtime.recordPendingWait(input.callID, {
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

    const trimmedConvId = typeof input.sessionID === "string" ? input.sessionID.trim() : "";
    if (
      trimmedConvId &&
      (typeof output.args.conversation_id !== "string" || !output.args.conversation_id.trim())
    ) {
      output.args.conversation_id = trimmedConvId;
    }
    if (typeof output.args.vendor !== "string" || !output.args.vendor.trim()) {
      output.args.vendor = "opencode";
    }
    if (
      (typeof output.args.workspace !== "string" || !output.args.workspace.trim()) &&
      runtime.directory?.trim()
    ) {
      output.args.workspace = runtime.directory.trim();
    }
    if (typeof output.args.mode !== "string" || !normalizeRegisterMode(output.args.mode.trim())) {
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
        dirBase === BROKER_SYSTEM_SESSION_ID ? `${BROKER_SYSTEM_SESSION_ID}-dev` : dirBase;
      resolvedName = readEnv("AGENTELEGRAPH_LAUNCH_NAME") || safeDirBase || "session";
      await runtime.client.session.update({
        path: { id: input.sessionID },
        body: { title: resolvedName },
      });
    } else if (!hasMeaningfulTitle && requested) {
      resolvedName = requested;
      await runtime.client.session.update({
        path: { id: input.sessionID },
        body: { title: resolvedName },
      });
    } else if (!requested || requested === currentTitle) {
      resolvedName = currentTitle;
    } else {
      throw new Error(
        `agentelegraph: session_id (${JSON.stringify(requested)}) must match OpenCode session title (${JSON.stringify(currentTitle)}).`,
      );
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
    const waitCtx = runtime.pendingWaitContext.get(input.callID);
    try {
      if (isPluginDisabled()) {
        return;
      }
      const toolKind = classifyBrokerTool(input.tool);
      if (!toolKind || output.error !== undefined) {
        return;
      }

      if (toolKind === "register") {
        const reg = extractRegistration(output.output);
        if (!reg) {
          return;
        }
        const hadListener = runtime.activeListeners.has(input.sessionID);
        runtime.saveRegistration(input.sessionID, reg);
        await syncTerminalTitleBestEffort(reg.session_id, runtime.options.ttyPath);
        const regEnvelope = unwrapEnvelopeMatching(
          output.output,
          (obj) => typeof obj.session_secret === "string" && typeof obj.session === "object",
        );
        await runtime.showRegistrationToast(
          reg,
          extractCallerAwareness(regEnvelope?.caller_awareness),
          regEnvelope?.echo_rendered === true,
        );
        if (reg.mode === "listen") {
          runtime.startListener(input.sessionID, reg);
        } else {
          runtime.stopListener(input.sessionID);
          if (hadListener) {
            await cancelWaiterBestEffort(reg, false, runtime.options.fastFetchTimeoutMs);
          }
        }
        return;
      }

      if (toolKind === "wait") {
        const envelope = extractWaitEnvelope(output.output);
        if (!envelope) {
          return;
        }
        if (envelope.session_secret) {
          const existing = runtime.getCachedRegistration(input.sessionID);
          const resolvedSessionId = waitCtx?.sessionId ?? envelope.session_id;
          if (existing) {
            if (!resolvedSessionId || resolvedSessionId === existing.session_id) {
              const updated: CachedRegistration = {
                ...existing,
                session_secret: envelope.session_secret,
              };
              runtime.saveRegistration(input.sessionID, updated);
              if (
                updated.mode === "listen" &&
                (!runtime.activeListeners.has(input.sessionID) ||
                  existing.session_secret !== updated.session_secret)
              ) {
                runtime.startListener(input.sessionID, updated);
              }
            }
          } else if (resolvedSessionId) {
            const newReg: CachedRegistration = {
              session_id: resolvedSessionId,
              session_secret: envelope.session_secret,
              mode: waitCtx?.mode ?? resolveLaunchMode(),
            };
            runtime.saveRegistration(input.sessionID, newReg);
            const cur = await runtime.client.session
              .get({ path: { id: input.sessionID } })
              .catch(() => undefined);
            if (isDefaultAutoTitle(cur?.data?.title ?? "")) {
              await runtime.client.session
                .update({ path: { id: input.sessionID }, body: { title: newReg.session_id } })
                .catch(() => undefined);
            }
            await syncTerminalTitleBestEffort(newReg.session_id, runtime.options.ttyPath);
            if (newReg.mode === "listen") {
              runtime.startListener(input.sessionID, newReg);
            }
          }
        }
        if (envelope.echo_rendered !== true && envelope.messages.length > 0) {
          await runtime.showInboundToast(envelope);
        }
        return;
      }

      const rule = TOOL_TOAST_RULES[toolKind];
      if (!rule) {
        return;
      }
      const envelope = unwrapEnvelopeMatching(output.output, rule.match);
      if (
        !envelope ||
        envelope.echo_rendered === true ||
        loadPluginConfig().display.programmaticRender === "never"
      ) {
        return;
      }
      const toast = rule.format(envelope);
      if (toast) {
        const awareness = extractCallerAwareness(envelope.caller_awareness);
        const bodyText =
          typeof envelope.rendered === "string" && envelope.rendered.trim().length > 0
            ? envelope.rendered
            : toast.body;
        try {
          await runtime.client.tui?.showToast?.({
            body: {
              title: toast.title,
              message: appendAwarenessFooter(bodyText, awareness),
              variant: "info",
            },
          });
        } catch {
          // Ignore TUI errors in headless mode.
        }
      }
      if (toolKind === "send" && isInboundMessage(envelope.reply)) {
        await runtime.showInboundToast({ messages: [envelope.reply] });
      }
    } finally {
      runtime.pendingWaitContext.delete(input.callID);
    }
  };
}

export function createEventHook(
  runtime: PluginRuntime,
  preRegisterSession: (openCodeSessionId: string, eventTitle?: string) => Promise<void>,
): (payload: { event: PluginEvent }) => Promise<void> {
  return async ({ event }: { event: PluginEvent }): Promise<void> => {
    const id = event?.sessionID ?? event?.properties?.info?.id ?? event?.properties?.sessionID;
    if (typeof id !== "string" || id.length === 0) {
      return;
    }
    if (event.type === "session.created") {
      await preRegisterSession(id, event.title ?? event.properties?.info?.title);
      return;
    }
    if (event.type !== "session.deleted") {
      return;
    }
    const preRegController = runtime.preRegisterControllers.get(id);
    if (preRegController) {
      preRegController.abort();
      runtime.preRegisterControllers.delete(id);
    }
    const inMem = runtime.registrations.get(id);
    runtime.stopListener(id);
    runtime.registrations.delete(id);
    for (const [callId, ctx] of runtime.pendingWaitContext.entries()) {
      if (ctx.openCodeSessionId === id) {
        runtime.pendingWaitContext.delete(callId);
      }
    }
    if (isPluginDisabled()) {
      return;
    }
    const existing = inMem ?? loadRegistrationFromDisk(id);
    deleteRegistrationFromDisk(id);
    if (existing) {
      await cancelWaiterBestEffort(existing, true, runtime.options.fastFetchTimeoutMs);
    }
  };
}
