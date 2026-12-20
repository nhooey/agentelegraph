import assert from "node:assert/strict";
import { afterEach, describe, it } from "node:test";

import { AgentelegraphPlugin, resolveBrokerBaseUrl } from "./agentelegraph.ts";

interface RecordedFetch {
  url: string;
  method: string;
  body: Record<string, unknown>;
}

const originalFetch = globalThis.fetch;
const originalEnv = { ...process.env };

afterEach(() => {
  globalThis.fetch = originalFetch;
  for (const key of Object.keys(process.env)) {
    if (!(key in originalEnv)) {
      delete process.env[key];
    }
  }
  Object.assign(process.env, originalEnv);
});

function makeMockClient(initialTitle = "") {
  let title = initialTitle;
  const updatedTitles: string[] = [];
  const toasts: Array<{ title?: string; message: string; variant?: string }> = [];
  const prompts: string[] = [];

  return {
    updatedTitles,
    toasts,
    prompts,
    client: {
      session: {
        async get() {
          return { data: { id: "oc-1", title } };
        },
        async update({ body }: { path: { id: string }; body: { title: string } }) {
          title = body.title;
          updatedTitles.push(body.title);
        },
        async promptAsync({
          body,
        }: {
          path: { id: string };
          body: { parts: Array<{ type: "text"; text: string }> };
        }) {
          prompts.push(body.parts.map((p) => p.text).join("\n"));
        },
      },
      tui: {
        async showToast({
          body,
        }: {
          body: { title?: string; message: string; variant?: "info" | "success" | "warning" | "error" };
        }) {
          toasts.push(body);
        },
      },
    },
  };
}

describe("OpenCode agentelegraph plugin pre-registration", () => {
  it("resolves broker base URL from AGENTELEGRAPH_URL and host/port env", () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:9999/mcp";
    assert.equal(resolveBrokerBaseUrl(), "http://127.0.0.1:9999");

    delete process.env.AGENTELEGRAPH_URL;
    process.env.AGENTELEGRAPH_HOST = "127.0.0.1";
    process.env.AGENTELEGRAPH_PORT = "7444";
    assert.equal(resolveBrokerBaseUrl(), "http://127.0.0.1:7444");
  });

  it("pre-registers on session.created in listen mode, syncs title, shows toast, injects secrets, and starts listener", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-listen";
    process.env.AGENTELEGRAPH_LAUNCH_MODE = "listen";
    process.env.AGENTELEGRAPH_LAUNCH_SYNC_MUX_TITLE = "false";

    const calls: RecordedFetch[] = [];
    let waitStartedResolve: (() => void) | undefined;
    const waitStarted = new Promise<void>((resolve) => {
      waitStartedResolve = resolve;
    });

    globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
      calls.push({ url, method: init?.method ?? "GET", body });

      if (url.endsWith("/sessions/register")) {
        return new Response(
          JSON.stringify({
            session: { session_id: "oc-listen" },
            session_secret: "sec-oc-123",
            mode: "listen",
            created: true,
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }

      if (body.method === "initialize") {
        return new Response(JSON.stringify({ jsonrpc: "2.0", id: 1, result: {} }), {
          status: 200,
          headers: {
            "content-type": "application/json",
            "mcp-session-id": "mcp-oc-1",
          },
        });
      }

      if (body.method === "notifications/initialized") {
        return new Response("", { status: 202 });
      }

      if (body.method === "tools/call") {
        waitStartedResolve?.();
        return new Response(
          JSON.stringify({
            jsonrpc: "2.0",
            id: body.id,
            result: {
              content: [
                {
                  type: "text",
                  text: JSON.stringify({
                    messages: [],
                    cancelled: true,
                  }),
                },
              ],
            },
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }

      return new Response("not found", { status: 404 });
    }) as typeof fetch;

    const mock = makeMockClient("");
    const plugin = await AgentelegraphPlugin({
      client: mock.client,
      directory: "/work/agentelegraph",
    });

    await plugin.event({
      event: {
        type: "session.created",
        properties: { info: { id: "oc-1" } },
      },
    });

    await waitStarted;

    // 1. Pre-registration POST /sessions/register occurred with resolved launch metadata.
    const regCall = calls.find((c) => c.url === "http://127.0.0.1:7337/sessions/register");
    assert.ok(regCall, "expected POST /sessions/register");
    assert.equal(regCall.body.session_id, "oc-listen");
    assert.equal(regCall.body.vendor, "opencode");
    assert.equal(regCall.body.workspace, "/work/agentelegraph");
    assert.equal(regCall.body.mode, "listen");
    assert.equal(regCall.body.conversation_id, "oc-1");

    // 2. OpenCode session title synced and registration toast displayed.
    assert.deepEqual(mock.updatedTitles, ["oc-listen"]);
    assert.equal(mock.toasts.length, 1);
    assert.equal(mock.toasts[0].title, "agentelegraph: registered");
    assert.equal(mock.toasts[0].message, "oc-listen (listen)");

    // 3. Background listener invoked MCP wait with cached secret.
    const waitCall = calls.find(
      (c) =>
        c.body.method === "tools/call" &&
        (c.body.params as { name?: string })?.name === "wait",
    );
    assert.ok(waitCall, "expected background wait listener to start");
    const waitArgs = (waitCall.body.params as { arguments: Record<string, unknown> }).arguments;
    assert.equal(waitArgs.session_id, "oc-listen");
    assert.equal(waitArgs.session_secret, "sec-oc-123");

    // 4. Subsequent tool.execute.before calls inject cached identity & secret across send, wait, ack, query.
    const sendOutput = { args: { to_session: "peer-b", body: "hello" } as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_send", sessionID: "oc-1", callID: "call-1" },
      sendOutput,
    );
    assert.equal(sendOutput.args.from_session, "oc-listen");
    assert.equal(sendOutput.args.session_secret, "sec-oc-123");

    const waitOutput = { args: { timeout_seconds: 0 } as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_wait", sessionID: "oc-1", callID: "call-2" },
      waitOutput,
    );
    assert.equal(waitOutput.args.session_id, "oc-listen");
    assert.equal(waitOutput.args.session_secret, "sec-oc-123");
    assert.equal(waitOutput.args.vendor, "opencode");

    const ackOutput = { args: { message_id: 7, status: "accepted" } as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_ack", sessionID: "oc-1", callID: "call-2b" },
      ackOutput,
    );
    assert.equal(ackOutput.args.session_id, "oc-listen");
    assert.equal(ackOutput.args.session_secret, "sec-oc-123");

    const queryOutput = { args: { view: "messages" } as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_query", sessionID: "oc-1", callID: "call-2c" },
      queryOutput,
    );
    assert.equal(queryOutput.args.caller_session, "oc-listen");
    assert.equal(queryOutput.args.session_secret, "sec-oc-123");

    // Unrelated server tools ending in `_wait` must NOT receive agentelegraph secrets.
    const unrelatedOutput = { args: {} as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "other_server_wait", sessionID: "oc-1", callID: "call-2d" },
      unrelatedOutput,
    );
    assert.equal(unrelatedOutput.args.session_secret, undefined);

    // 5. session.deleted cleans up listener and cached registration.
    await plugin.event({
      event: {
        type: "session.deleted",
        properties: { info: { id: "oc-1" } },
      },
    });
    const afterDeleteSend = { args: { to_session: "peer-b", body: "hi" } as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_send", sessionID: "oc-1", callID: "call-3" },
      afterDeleteSend,
    );
    assert.equal(afterDeleteSend.args.session_secret, undefined);
  });

  it("pre-registers in on-demand mode without starting background listener and degrades when broker is unreachable", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-od";
    process.env.AGENTELEGRAPH_LAUNCH_MODE = "on-demand";
    process.env.AGENTELEGRAPH_LAUNCH_SYNC_MUX_TITLE = "false";

    const calls: RecordedFetch[] = [];
    globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
      calls.push({ url, method: init?.method ?? "GET", body });
      return new Response(
        JSON.stringify({
          session: { session_id: "oc-od" },
          session_secret: "sec-od-1",
          mode: "on-demand",
          created: true,
        }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    }) as typeof fetch;

    const mock = makeMockClient("oc-od");
    const plugin = await AgentelegraphPlugin({
      client: mock.client,
      directory: "/work/agentelegraph",
    });

    await plugin.event({
      event: {
        type: "session.created",
        properties: { info: { id: "oc-2", title: "oc-od" } },
      },
    });

    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, "http://127.0.0.1:7337/sessions/register");
    assert.equal(mock.toasts.length, 1);
    assert.equal(mock.toasts[0].message, "oc-od (on-demand)");

    // Unreachable broker degrades silently without throwing.
    globalThis.fetch = (async () => {
      throw new Error("ECONNREFUSED");
    }) as typeof fetch;

    await plugin.event({
      event: {
        type: "session.created",
        properties: { info: { id: "oc-3", title: "oc-offline" } },
      },
    });
  });

  it("populates missing conversation_id on register without overwriting explicit values and omits blank sessionIDs", async () => {
    const mock = makeMockClient("oc-peer");
    const plugin = await AgentelegraphPlugin({
      client: mock.client,
      directory: "/work/agentelegraph",
    });

    // 1. Missing conversation_id is populated from trimmed input.sessionID.
    const missingOutput = { args: {} as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_register", sessionID: "  oc-conv-42  ", callID: "call-reg-1" },
      missingOutput,
    );
    assert.equal(missingOutput.args.conversation_id, "oc-conv-42");
    assert.equal(missingOutput.args.session_id, "oc-peer");
    assert.equal(missingOutput.args.vendor, "opencode");

    // 2. Blank conversation_id is filled from input.sessionID.
    const blankArgOutput = { args: { conversation_id: "   " } as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_register", sessionID: "oc-conv-42", callID: "call-reg-2" },
      blankArgOutput,
    );
    assert.equal(blankArgOutput.args.conversation_id, "oc-conv-42");

    // 3. Explicit non-empty conversation_id is preserved without overwriting.
    const explicitOutput = {
      args: { conversation_id: "explicit-conv-99" } as Record<string, unknown>,
    };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_register", sessionID: "oc-conv-42", callID: "call-reg-3" },
      explicitOutput,
    );
    assert.equal(explicitOutput.args.conversation_id, "explicit-conv-99");

    // 4. Blank input.sessionID degrades gracefully without setting conversation_id.
    const emptySessionOutput = { args: {} as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_register", sessionID: "   ", callID: "call-reg-4" },
      emptySessionOutput,
    );
    assert.equal(emptySessionOutput.args.conversation_id, undefined);
  });
});
