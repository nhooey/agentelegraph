/**
 * OpenCode plugin enforcing session-name parity before `agentelegraph` `register` calls.
 *
 * Ensures the active OpenCode session has a title and rewrites or rejects `session_id`
 * so the registered broker name never diverges from the OpenCode session title.
 */

interface ToolExecuteBeforeInput {
  tool: string;
  sessionID: string;
  callID: string;
}

interface ToolExecuteBeforeOutput {
  args: Record<string, unknown>;
}

interface OpenCodeSession {
  id: string;
  title?: string;
}

interface OpenCodeClient {
  session: {
    get(params: { path: { id: string } }): Promise<{ data?: OpenCodeSession }>;
    update(params: {
      path: { id: string };
      body: { title: string };
    }): Promise<unknown>;
  };
}

interface PluginContext {
  client: OpenCodeClient;
}

function isRegisterTool(toolName: string): boolean {
  return (
    toolName === "register" ||
    toolName.endsWith("_register") ||
    toolName.endsWith(":register") ||
    toolName.endsWith("/register")
  );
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
  };
};

export default AgentelegraphPlugin;
