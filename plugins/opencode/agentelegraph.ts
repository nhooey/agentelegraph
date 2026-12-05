/**
 * OpenCode plugin for `agentelegraph`.
 *
 * 1. `tool.execute.before`: enforces session-name parity before `register` calls so the
 *    registered broker name never diverges from the OpenCode session title.
 * 2. `tool.execute.after`: displays inbound messages returned by `wait_for_message`
 *    programmatically via an OpenCode TUI toast.
 */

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
  };
  tui?: OpenCodeTuiClient;
}

interface PluginContext {
  client: OpenCodeClient;
}

interface InboundMessage {
  id: number;
  from_session: string;
  thread_id?: string | null;
  body: string;
}

function isRegisterTool(toolName: string): boolean {
  return (
    toolName === "register" ||
    toolName.endsWith("__register") ||
    toolName.endsWith("_register") ||
    toolName.endsWith(":register") ||
    toolName.endsWith("/register")
  );
}

function isWaitForMessageTool(toolName: string): boolean {
  return (
    toolName === "wait_for_message" ||
    toolName.endsWith("__wait_for_message") ||
    toolName.endsWith("_wait_for_message") ||
    toolName.endsWith(":wait_for_message") ||
    toolName.endsWith("/wait_for_message")
  );
}

function parseJsonSafe(raw: string): unknown {
  try {
    return JSON.parse(raw);
  } catch {
    return undefined;
  }
}

function isInboundMessage(value: unknown): value is InboundMessage {
  if (typeof value !== "object" || value === null) {
    return false;
  }
  const record = value as Record<string, unknown>;
  return (
    typeof record.id === "number" &&
    typeof record.from_session === "string" &&
    typeof record.body === "string"
  );
}

function unwrapEnvelope(raw: unknown): Record<string, unknown> | undefined {
  if (typeof raw === "string") {
    const parsed = parseJsonSafe(raw);
    return parsed !== undefined ? unwrapEnvelope(parsed) : undefined;
  }
  if (Array.isArray(raw)) {
    for (const block of raw) {
      if (typeof block === "object" && block !== null) {
        const text = (block as Record<string, unknown>).text;
        if (typeof text === "string") {
          const inner = unwrapEnvelope(text);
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
    if (Array.isArray(obj.messages)) {
      return obj;
    }
    if (Array.isArray(obj.content)) {
      return unwrapEnvelope(obj.content);
    }
  }
  return undefined;
}

function extractInboundMessages(rawOutput: unknown): InboundMessage[] {
  const envelope = unwrapEnvelope(rawOutput);
  if (!envelope || !Array.isArray(envelope.messages)) {
    return [];
  }
  return envelope.messages.filter(isInboundMessage);
}

function formatInboundPlain(msg: InboundMessage): string {
  const thread =
    typeof msg.thread_id === "string" ? msg.thread_id.trim() : "";
  if (thread) {
    return `📨 ❯ From ${msg.from_session} (#${msg.id}, thread ${thread}): ${msg.body}`;
  }
  return `📨 ❯ From ${msg.from_session} (#${msg.id}): ${msg.body}`;
}

export const AgentelegraphPlugin = async ({ client }: PluginContext) => {
  return {
    "tool.execute.before": async (
      input: ToolExecuteBeforeInput,
      output: ToolExecuteBeforeOutput,
    ) => {
      if (!isRegisterTool(input.tool)) {
        return;
      }

      const requested =
        typeof output.args.session_id === "string"
          ? output.args.session_id.trim()
          : "";

      const res = await client.session.get({ path: { id: input.sessionID } });
      const currentTitle = res.data?.title?.trim() ?? "";

      if (!currentTitle && requested) {
        await client.session.update({
          path: { id: input.sessionID },
          body: { title: requested },
        });
        output.args.session_id = requested;
        return;
      }

      if (!currentTitle) {
        throw new Error(
          "agentelegraph: name this OpenCode session first, then pass that exact name as session_id to register.",
        );
      }

      if (!requested) {
        output.args.session_id = currentTitle;
        return;
      }

      if (requested !== currentTitle) {
        throw new Error(
          `agentelegraph: session_id (${JSON.stringify(requested)}) must match OpenCode session title (${JSON.stringify(currentTitle)}).`,
        );
      }
    },

    "tool.execute.after": async (
      input: ToolExecuteAfterInput,
      output: ToolExecuteAfterOutput,
    ) => {
      if (!isWaitForMessageTool(input.tool)) {
        return;
      }

      const messages = extractInboundMessages(output.output);
      if (messages.length === 0) {
        return;
      }

      const formatted = messages.map(formatInboundPlain).join("\n");
      const title =
        messages.length === 1
          ? `agentelegraph: message from ${messages[0].from_session}`
          : `agentelegraph: ${messages.length} messages`;

      try {
        await client.tui?.showToast?.({
          body: {
            title,
            message: formatted,
            variant: "info",
          },
        });
      } catch {
        // Ignore TUI errors in headless mode or if the client method differs.
      }
    },
  };
};

export default AgentelegraphPlugin;
