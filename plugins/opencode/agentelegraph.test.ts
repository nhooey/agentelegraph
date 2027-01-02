import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, it } from "node:test";

import AgentelegraphDefaultPlugin, {
  AgentelegraphPlugin,
  AgentelegraphV2Plugin,
  extractWaitEnvelope,
  formatCallerAwarenessFooter,
  hasControlCharacter,
  normalizeSafeMetadataValue,
  planMuxTitleCommands,
  renderInboundForToast,
  resolveBrokerBaseUrl,
  resolveBrokerUrl,
  resolveStateFilePath,
} from "./agentelegraph.ts";
import type {
  OpenCodeV2ToolAfterEvent,
  OpenCodeV2ToolBeforeEvent,
  PluginEvent,
} from "./agentelegraph/types.ts";

interface RecordedFetch {
  url: string;
  method: string;
  headers: Record<string, string>;
  body: Record<string, unknown>;
}

const originalFetch = globalThis.fetch;
const originalEnv = { ...process.env };
const originalConsoleError = console.error;
let tempStateHome = "";

beforeEach(() => {
  tempStateHome = mkdtempSync(join(tmpdir(), "agentelegraph-opencode-test-"));
  process.env.XDG_STATE_HOME = tempStateHome;
  delete process.env.AGENTELEGRAPH_URL;
  delete process.env.AGENTELEGRAPH_HOST;
  delete process.env.AGENTELEGRAPH_PORT;
  delete process.env.AGENTELEGRAPH_MCP_PATH;
  delete process.env.AGENTELEGRAPH__SERVER__HOST;
  delete process.env.AGENTELEGRAPH__SERVER__PORT;
  delete process.env.AGENTELEGRAPH__SERVER__MCP_PATH;
  delete process.env.AGENTELEGRAPH_LAUNCH_NAME;
  delete process.env.AGENTELEGRAPH_LAUNCH_MODE;
  delete process.env.AGENTELEGRAPH__LAUNCH__MODE;
  delete process.env.AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE;
  delete process.env.TMUX;
  delete process.env.TMUX_PANE;
});

afterEach(() => {
  globalThis.fetch = originalFetch;
  console.error = originalConsoleError;
  for (const key of Object.keys(process.env)) {
    if (!(key in originalEnv)) {
      delete process.env[key];
    }
  }
  Object.assign(process.env, originalEnv);
  if (tempStateHome) {
    rmSync(tempStateHome, { recursive: true, force: true });
    tempStateHome = "";
  }
});

function normalizeHeaders(headers: RequestInit["headers"]): Record<string, string> {
  const out: Record<string, string> = {};
  if (!headers) {
    return out;
  }
  if (headers instanceof Headers) {
    headers.forEach((value, key) => {
      out[key.toLowerCase()] = value;
    });
    return out;
  }
  if (Array.isArray(headers)) {
    for (const [k, v] of headers) {
      out[k.toLowerCase()] = v;
    }
    return out;
  }
  for (const [k, v] of Object.entries(headers)) {
    if (typeof v === "string") {
      out[k.toLowerCase()] = v;
    }
  }
  return out;
}

function makeMockClient(
  initialTitle = "",
  opts?: {
    promptAsyncImpl?: (params: {
      path: { id: string };
      body: { parts: Array<{ type: "text"; text: string }> };
    }) => Promise<unknown>;
  },
) {
  let title = initialTitle;
  const updatedTitles: string[] = [];
  const toasts: Array<{ title?: string; message: string; variant?: string }> = [];
  const prompts: string[] = [];

  return {
    getTitle: () => title,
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
        async promptAsync(params: {
          path: { id: string };
          body: { parts: Array<{ type: "text"; text: string }> };
        }) {
          if (opts?.promptAsyncImpl) {
            return opts.promptAsyncImpl(params);
          }
          prompts.push(params.body.parts.map((p) => p.text).join("\n"));
        },
      },
      tui: {
        async showToast({
          body,
        }: {
          body: {
            title?: string;
            message: string;
            variant?: "info" | "success" | "warning" | "error";
          };
        }) {
          toasts.push(body);
        },
      },
    },
  };
}

describe("OpenCode agentelegraph plugin pre-registration and parity", () => {
  it("resolves broker URL and origin from AGENTELEGRAPH_URL, AGENTELEGRAPH__* overrides, IPv6, and custom paths", () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:9999/custom/mcp";
    assert.equal(resolveBrokerUrl(), "http://127.0.0.1:9999/custom/mcp");
    assert.equal(resolveBrokerBaseUrl(), "http://127.0.0.1:9999");

    process.env.AGENTELEGRAPH_URL = "http://[::1]:8444/alt";
    assert.equal(resolveBrokerBaseUrl(), "http://[::1]:8444");

    delete process.env.AGENTELEGRAPH_URL;
    process.env.AGENTELEGRAPH__SERVER__HOST = "::1";
    process.env.AGENTELEGRAPH__SERVER__PORT = "7444";
    process.env.AGENTELEGRAPH__SERVER__MCP_PATH = "custom/rpc";
    assert.equal(resolveBrokerUrl(), "http://[::1]:7444/custom/rpc");
    assert.equal(resolveBrokerBaseUrl(), "http://[::1]:7444");

    // Already-bracketed IPv6 host is not double-bracketed.
    process.env.AGENTELEGRAPH_HOST = "[::1]";
    process.env.AGENTELEGRAPH_PORT = "7555";
    assert.equal(resolveBrokerUrl(), "http://[::1]:7555/custom/rpc");
    assert.equal(resolveBrokerBaseUrl(), "http://[::1]:7555");
  });

  it("plans tmux -t <TMUX_PANE> -- title commands safely and respects AGENTELEGRAPH__LAUNCH__* flags", () => {
    process.env.TMUX = "/tmp/tmux-1000/default,123,0";
    process.env.TMUX_PANE = "%42";
    assert.deepEqual(planMuxTitleCommands("-review"), [
      { program: "tmux", args: ["rename-window", "-t", "%42", "--", "-review"] },
    ]);

    delete process.env.TMUX_PANE;
    assert.deepEqual(planMuxTitleCommands("worker-a"), [
      { program: "tmux", args: ["rename-window", "--", "worker-a"] },
    ]);

    process.env.AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE = "false";
    assert.deepEqual(planMuxTitleCommands("-lead"), []);
  });

  it("pre-registers on session.created in listen mode, syncs title, attaches mux metadata, persists 0o600 state, and cleans up on session.deleted", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-listen";
    process.env.AGENTELEGRAPH_LAUNCH_MODE = "listen";
    process.env.AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE = "false";
    process.env.TMUX_PANE = "%7";

    const calls: RecordedFetch[] = [];
    let waitStartedResolve: (() => void) | undefined;
    const waitStarted = new Promise<void>((resolve) => {
      waitStartedResolve = resolve;
    });
    let deleteResolve: (() => void) | undefined;
    const deleteObserved = new Promise<void>((resolve) => {
      deleteResolve = resolve;
    });

    globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
      const url =
        typeof input === "string"
          ? input
          : input instanceof URL
            ? input.toString()
            : input.url;
      const method = init?.method ?? "GET";
      const headers = normalizeHeaders(init?.headers);
      const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
      calls.push({ url, method, headers, body });

      if (method === "DELETE") {
        deleteResolve?.();
        return new Response("", { status: 204 });
      }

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
    await deleteObserved;

    // 1. Pre-registration POST /sessions/register occurred with resolved launch & mux metadata.
    const regCall = calls.find((c) => c.url === "http://127.0.0.1:7337/sessions/register");
    assert.ok(regCall, "expected POST /sessions/register");
    assert.equal(regCall.body.session_id, "oc-listen");
    assert.equal(regCall.body.vendor, "opencode");
    assert.equal(regCall.body.workspace, "/work/agentelegraph");
    assert.equal(regCall.body.mode, "listen");
    assert.equal(regCall.body.conversation_id, "oc-1");
    assert.deepEqual(regCall.body.metadata, {
      tmux_pane: "%7",
    });

    // 2. Persisted on disk with 0o600 permissions.
    const stateFile = resolveStateFilePath("oc-1");
    assert.ok(stateFile, "expected state file path");
    assert.equal(statSync(stateFile).mode & 0o777, 0o600);
    const persisted = JSON.parse(readFileSync(stateFile, "utf8")) as Record<string, unknown>;
    assert.equal(persisted.session_id, "oc-listen");
    assert.equal(persisted.session_secret, "sec-oc-123");
    assert.equal(persisted.mode, "listen");

    // 3. DELETE /mcp sent on listener teardown with mcp-session-id header.
    const deleteCall = calls.find((c) => c.method === "DELETE");
    assert.ok(deleteCall, "expected DELETE /mcp on listener stop");
    assert.equal(deleteCall.headers["mcp-session-id"], "mcp-oc-1");

    // 4. OpenCode session title synced and registration toast displayed.
    assert.deepEqual(mock.updatedTitles, ["oc-listen"]);
    assert.equal(mock.toasts.length, 1);
    assert.equal(mock.toasts[0].title, "agentelegraph: registered");
    assert.equal(mock.toasts[0].message, "oc-listen (listen)");

    // 5. Subsequent tool.execute.before calls inject cached identity & secret when omitted.
    const sendOutput = { args: { to_session: "peer-b", body: "hello" } as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_send", sessionID: "oc-1", callID: "call-1" },
      sendOutput,
    );
    assert.equal(sendOutput.args.from_session, "oc-listen");
    assert.equal(sendOutput.args.session_secret, "sec-oc-123");

    // Unrelated server tools ending in `_wait` must NOT receive agentelegraph secrets.
    const unrelatedOutput = { args: {} as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "other_server_wait", sessionID: "oc-1", callID: "call-2d" },
      unrelatedOutput,
    );
    assert.equal(unrelatedOutput.args.session_secret, undefined);

    // 6. session.deleted cleans up listener, in-memory cache, and disk file.
    await plugin.event({
      event: {
        type: "session.deleted",
        properties: { info: { id: "oc-1" } },
      },
    });
    assert.throws(() => statSync(stateFile));
    const afterDeleteSend = {
      args: { to_session: "peer-b", body: "hi" } as Record<string, unknown>,
    };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_send", sessionID: "oc-1", callID: "call-3" },
      afterDeleteSend,
    );
    assert.equal(afterDeleteSend.args.session_secret, undefined);
  });

  it("delivers echo_rendered: true metadata_only inbound messages via envelope.rendered without silent drop", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-zero-echo";
    process.env.AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE = "false";

    let waitCalls = 0;
    let promptReceivedResolve: (() => void) | undefined;
    const promptReceived = new Promise<void>((resolve) => {
      promptReceivedResolve = resolve;
    });

    const renderedCard = '📩 ❮❮❮ 🤖·peer-a  🧵·"deploy"  🔖·42\nShip it!';
    globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
      const url =
        typeof input === "string"
          ? input
          : input instanceof URL
            ? input.toString()
            : input.url;
      const method = init?.method ?? "GET";
      if (method === "DELETE") {
        return new Response("", { status: 204 });
      }
      const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
      if (url.endsWith("/sessions/register")) {
        return new Response(
          JSON.stringify({
            session: { session_id: "oc-zero-echo" },
            session_secret: "sec-ze-1",
            mode: "listen",
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }
      if (body.method === "initialize") {
        return new Response(JSON.stringify({ jsonrpc: "2.0", id: 1, result: {} }), {
          status: 200,
          headers: { "content-type": "application/json", "mcp-session-id": "mcp-ze-1" },
        });
      }
      if (body.method === "notifications/initialized") {
        return new Response("", { status: 202 });
      }
      if (body.method === "tools/call") {
        waitCalls += 1;
        if (waitCalls === 1) {
          return new Response(
            JSON.stringify({
              jsonrpc: "2.0",
              id: body.id,
              result: {
                content: [
                  {
                    type: "text",
                    text: JSON.stringify({
                      // metadata_only: body omitted while rendered is populated
                      messages: [{ id: 42, from_session: "peer-a", thread_id: "deploy" }],
                      echo_rendered: true,
                      rendered: renderedCard,
                    }),
                  },
                ],
              },
            }),
            { status: 200, headers: { "content-type": "application/json" } },
          );
        }
        return new Response(
          JSON.stringify({
            jsonrpc: "2.0",
            id: body.id,
            result: {
              content: [{ type: "text", text: JSON.stringify({ messages: [], cancelled: true }) }],
            },
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }
      return new Response("not found", { status: 404 });
    }) as typeof fetch;

    const mock = makeMockClient("", {
      promptAsyncImpl: async ({ body }) => {
        mock.prompts.push(body.parts.map((p) => p.text).join("\n"));
        promptReceivedResolve?.();
      },
    });
    const plugin = await AgentelegraphPlugin({
      client: mock.client,
      directory: "/work/agentelegraph",
    });

    await plugin.event({
      event: { type: "session.created", properties: { info: { id: "oc-ze" } } },
    });
    await promptReceived;

    assert.equal(mock.prompts.length, 1);
    assert.ok(mock.prompts[0].includes(renderedCard));
    const inboundToast = mock.toasts.find((t) => t.title === "agentelegraph: message from peer-a");
    assert.ok(inboundToast, "expected inbound toast from envelope.rendered");
    assert.equal(inboundToast.message, renderedCard);

    // metadata_only without envelope.rendered is rejected cleanly.
    const incomplete = extractWaitEnvelope({
      messages: [{ id: 99, from_session: "peer-a" }],
    });
    assert.ok(incomplete);
    assert.equal(incomplete.messages.length, 0);
  });

  it("logs and surfaces an error toast when promptAsync fails instead of discarding drained deliveries", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-err";
    process.env.AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE = "false";

    const loggedErrors: string[] = [];
    console.error = (...args: unknown[]) => {
      loggedErrors.push(args.map(String).join(" "));
    };

    let waitCalls = 0;
    let errToastResolve: (() => void) | undefined;
    const errToastSeen = new Promise<void>((resolve) => {
      errToastResolve = resolve;
    });

    globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
      const url =
        typeof input === "string"
          ? input
          : input instanceof URL
            ? input.toString()
            : input.url;
      if (init?.method === "DELETE") {
        return new Response("", { status: 204 });
      }
      const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
      if (url.endsWith("/sessions/register")) {
        return new Response(
          JSON.stringify({
            session: { session_id: "oc-err" },
            session_secret: "sec-err-1",
            mode: "listen",
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }
      if (body.method === "initialize") {
        return new Response(JSON.stringify({ jsonrpc: "2.0", id: 1, result: {} }), {
          status: 200,
          headers: { "content-type": "application/json", "mcp-session-id": "mcp-err-1" },
        });
      }
      if (body.method === "notifications/initialized") {
        return new Response("", { status: 202 });
      }
      if (body.method === "tools/call") {
        waitCalls += 1;
        if (waitCalls === 1) {
          return new Response(
            JSON.stringify({
              jsonrpc: "2.0",
              id: body.id,
              result: {
                content: [
                  {
                    type: "text",
                    text: JSON.stringify({
                      messages: [{ id: 5, from_session: "peer-z", body: "critical payload" }],
                    }),
                  },
                ],
              },
            }),
            { status: 200, headers: { "content-type": "application/json" } },
          );
        }
        return new Response(
          JSON.stringify({
            jsonrpc: "2.0",
            id: body.id,
            result: {
              content: [{ type: "text", text: JSON.stringify({ messages: [], cancelled: true }) }],
            },
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }
      return new Response("not found", { status: 404 });
    }) as typeof fetch;

    const mock = makeMockClient("", {
      promptAsyncImpl: async () => {
        throw new Error("session busy");
      },
    });
    const origShowToast = mock.client.tui.showToast;
    mock.client.tui.showToast = async (params) => {
      await origShowToast(params);
      if (params.body.variant === "error") {
        errToastResolve?.();
      }
    };

    const plugin = await AgentelegraphPlugin({
      client: mock.client,
      directory: "/work/agentelegraph",
    });

    await plugin.event({
      event: { type: "session.created", properties: { info: { id: "oc-err-sess" } } },
    });
    await errToastSeen;

    assert.ok(
      loggedErrors.some((line) => line.includes("promptAsync delivery failed") && line.includes("session busy")),
      "expected console.error with failure detail",
    );
    const errorToast = mock.toasts.find((t) => t.variant === "error");
    assert.ok(errorToast, "expected error toast on promptAsync failure");
    assert.equal(errorToast.title, "agentelegraph: delivery failed");
    assert.ok(errorToast.message.includes("session busy"));
    assert.ok(errorToast.message.includes("critical payload"));
  });

  it("restores persisted 0o600 credentials across opencode --continue, preserves cached mode on register, caches wait session_secret, and prevents cross-session secret leakage", async () => {
    process.env.AGENTELEGRAPH_LAUNCH_MODE = "listen";
    process.env.AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE = "false";

    // Instance 1 registers in on-demand mode and persists state to disk.
    const mock1 = makeMockClient("oc-persisted");
    const plugin1 = await AgentelegraphPlugin({
      client: mock1.client,
      directory: "/work/agentelegraph",
    });

    await plugin1["tool.execute.after"](
      { tool: "agentelegraph_register", sessionID: "oc-cont-1", callID: "c-reg-1" },
      {
        output: JSON.stringify({
          session: { session_id: "oc-persisted" },
          session_secret: "sec-disk-1",
          mode: "on-demand",
        }),
      },
    );

    // Instance 2 simulates `opencode --continue` with a fresh empty in-memory Map.
    const mock2 = makeMockClient("oc-persisted");
    const plugin2 = await AgentelegraphPlugin({
      client: mock2.client,
      directory: "/work/agentelegraph",
    });

    // Cached mode (`on-demand`) is preserved on register even though launch mode env is `listen`.
    const regArgs = { args: {} as Record<string, unknown> };
    await plugin2["tool.execute.before"](
      { tool: "agentelegraph_register", sessionID: "oc-cont-1", callID: "c-reg-2" },
      regArgs,
    );
    assert.equal(regArgs.args.session_id, "oc-persisted");
    assert.equal(regArgs.args.session_secret, "sec-disk-1");
    assert.equal(regArgs.args.mode, "on-demand");

    // Cross-session calls across all 6 tools MUST NOT receive cached session_secret.
    const crossToolCases: Array<{ tool: string; field: string }> = [
      { tool: "agentelegraph_wait", field: "session_id" },
      { tool: "agentelegraph_send", field: "from_session" },
      { tool: "agentelegraph_revoke", field: "from_session" },
      { tool: "agentelegraph_ack", field: "session_id" },
      { tool: "agentelegraph_query", field: "caller_session" },
    ];
    for (const tc of crossToolCases) {
      const crossOut = { args: { [tc.field]: "other-peer" } as Record<string, unknown> };
      await plugin2["tool.execute.before"](
        { tool: tc.tool, sessionID: "oc-cont-1", callID: `cross-${tc.tool}` },
        crossOut,
      );
      assert.equal(
        crossOut.args.session_secret,
        undefined,
        `${tc.tool} must not leak cached secret to other-peer`,
      );

      // Exact matching session_id DOES receive cached session_secret.
      const matchOut = { args: { [tc.field]: "oc-persisted" } as Record<string, unknown> };
      await plugin2["tool.execute.before"](
        { tool: tc.tool, sessionID: "oc-cont-1", callID: `match-${tc.tool}` },
        matchOut,
      );
      assert.equal(
        matchOut.args.session_secret,
        "sec-disk-1",
        `${tc.tool} should inject cached secret when session_id matches`,
      );
    }

    // wait response with rotated session_secret updates both memory and disk (even when echo_rendered: true).
    await plugin2["tool.execute.after"](
      { tool: "agentelegraph_wait", sessionID: "oc-cont-1", callID: "match-agentelegraph_wait" },
      {
        output: JSON.stringify({
          messages: [],
          timed_out: true,
          echo_rendered: true,
          session_secret: "sec-rotated-2",
        }),
      },
    );

    const sendAfterRotate = { args: { to_session: "peer-b", body: "hi" } as Record<string, unknown> };
    await plugin2["tool.execute.before"](
      { tool: "agentelegraph_send", sessionID: "oc-cont-1", callID: "c-send-rot" },
      sendAfterRotate,
    );
    assert.equal(sendAfterRotate.args.session_secret, "sec-rotated-2");

    const stateFile = resolveStateFilePath("oc-cont-1");
    assert.ok(stateFile);
    const persisted = JSON.parse(readFileSync(stateFile, "utf8")) as Record<string, unknown>;
    assert.equal(persisted.session_secret, "sec-rotated-2");
  });

  it("awaits inFlightPreRegistrations in tool.execute.before to eliminate Turn 1 races", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-race";
    process.env.AGENTELEGRAPH_LAUNCH_MODE = "on-demand";
    process.env.AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE = "false";

    let releaseRegister: (() => void) | undefined;
    const registerGate = new Promise<void>((resolve) => {
      releaseRegister = resolve;
    });
    let fetchStartedResolve: (() => void) | undefined;
    const fetchStarted = new Promise<void>((resolve) => {
      fetchStartedResolve = resolve;
    });

    globalThis.fetch = (async () => {
      fetchStartedResolve?.();
      await registerGate;
      return new Response(
        JSON.stringify({
          session: { session_id: "oc-race" },
          session_secret: "sec-race-1",
          mode: "on-demand",
        }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    }) as typeof fetch;

    const mock = makeMockClient("");
    const plugin = await AgentelegraphPlugin({
      client: mock.client,
      directory: "/work/agentelegraph",
    });

    const preRegPromise = plugin.event({
      event: { type: "session.created", properties: { info: { id: "oc-race-id" } } },
    });
    await fetchStarted;

    // Turn 1 send starts while pre-registration HTTP call is still in flight.
    const sendOut = { args: { to_session: "peer-x", body: "ping" } as Record<string, unknown> };
    const beforePromise = plugin["tool.execute.before"](
      { tool: "agentelegraph_send", sessionID: "oc-race-id", callID: "call-turn1" },
      sendOut,
    );

    releaseRegister?.();
    await Promise.all([preRegPromise, beforePromise]);

    assert.equal(sendOut.args.from_session, "oc-race");
    assert.equal(sendOut.args.session_secret, "sec-race-1");
  });

  it("prioritizes AGENTELEGRAPH_LAUNCH_NAME over auto-generated 'New session - ...' titles while preserving explicit titles", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-named";
    process.env.AGENTELEGRAPH_LAUNCH_MODE = "on-demand";
    process.env.AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE = "false";

    const registeredIds: string[] = [];
    globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      registeredIds.push(String(body.session_id));
      return new Response(
        JSON.stringify({
          session: { session_id: body.session_id },
          session_secret: `sec-${body.session_id}`,
          mode: "on-demand",
        }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    }) as typeof fetch;

    // 1. Auto-generated default title is overridden by AGENTELEGRAPH_LAUNCH_NAME.
    const mockAuto = makeMockClient("New session - 2026-04-01T12:00:00.000Z");
    const pluginAuto = await AgentelegraphPlugin({
      client: mockAuto.client,
      directory: "/work/agentelegraph",
    });
    await pluginAuto.event({
      event: {
        type: "session.created",
        properties: { info: { id: "oc-auto", title: "New session - 2026-04-01T12:00:00.000Z" } },
      },
    });
    assert.deepEqual(registeredIds, ["oc-named"]);
    assert.deepEqual(mockAuto.updatedTitles, ["oc-named"]);

    // 2. Explicit non-default title is preserved over AGENTELEGRAPH_LAUNCH_NAME.
    const mockExplicit = makeMockClient("custom-worker");
    const pluginExplicit = await AgentelegraphPlugin({
      client: mockExplicit.client,
      directory: "/work/agentelegraph",
    });
    await pluginExplicit.event({
      event: {
        type: "session.created",
        properties: { info: { id: "oc-explicit", title: "custom-worker" } },
      },
    });
    assert.deepEqual(registeredIds, ["oc-named", "custom-worker"]);
    assert.deepEqual(mockExplicit.updatedTitles, []);

    // 3. tool.execute.before register also replaces auto-generated default title without mismatch error.
    const mockReg = makeMockClient("New session - 2026-04-01T13:00:00.000Z");
    const pluginReg = await AgentelegraphPlugin({
      client: mockReg.client,
      directory: "/work/agentelegraph",
    });
    const regOut = { args: {} as Record<string, unknown> };
    await pluginReg["tool.execute.before"](
      { tool: "agentelegraph_register", sessionID: "oc-reg-auto", callID: "call-auto-reg" },
      regOut,
    );
    assert.equal(regOut.args.session_id, "oc-named");
    assert.deepEqual(mockReg.updatedTitles, ["oc-named"]);
  });

  it("sends DELETE /mcp on listener reconnect after broker_restarting", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-reconn";
    process.env.AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE = "false";

    let initCount = 0;
    const deletedSessions: string[] = [];
    let secondDeleteResolve: (() => void) | undefined;
    const secondDeleteSeen = new Promise<void>((resolve) => {
      secondDeleteResolve = resolve;
    });

    globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
      const url =
        typeof input === "string"
          ? input
          : input instanceof URL
            ? input.toString()
            : input.url;
      const method = init?.method ?? "GET";
      const headers = normalizeHeaders(init?.headers);
      if (method === "DELETE") {
        if (headers["mcp-session-id"]) {
          deletedSessions.push(headers["mcp-session-id"]);
        }
        if (deletedSessions.length >= 2) {
          secondDeleteResolve?.();
        }
        return new Response("", { status: 204 });
      }
      const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
      if (url.endsWith("/sessions/register")) {
        return new Response(
          JSON.stringify({
            session: { session_id: "oc-reconn" },
            session_secret: "sec-rc-1",
            mode: "listen",
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }
      if (body.method === "initialize") {
        initCount += 1;
        return new Response(JSON.stringify({ jsonrpc: "2.0", id: 1, result: {} }), {
          status: 200,
          headers: {
            "content-type": "application/json",
            "mcp-session-id": `mcp-rc-${initCount}`,
          },
        });
      }
      if (body.method === "notifications/initialized") {
        return new Response("", { status: 202 });
      }
      if (body.method === "tools/call") {
        if (initCount === 1) {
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
                      broker_restarting: true,
                    }),
                  },
                ],
              },
            }),
            { status: 200, headers: { "content-type": "application/json" } },
          );
        }
        return new Response(
          JSON.stringify({
            jsonrpc: "2.0",
            id: body.id,
            result: {
              content: [{ type: "text", text: JSON.stringify({ messages: [], cancelled: true }) }],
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
      event: { type: "session.created", properties: { info: { id: "oc-rc" } } },
    });
    await secondDeleteSeen;

    assert.deepEqual(deletedSessions, ["mcp-rc-1", "mcp-rc-2"]);
  });

  it("renders unread-timeout alerts, ack-timeout alerts, and caller_awareness summaries consistently with the broker contract", async () => {
    const unreadAlertEnvelope = extractWaitEnvelope({
      messages: [
        {
          id: 101,
          from_session: "_broker",
          thread_id: "release",
          body: "Unread after 5m: peer-b #12",
          metadata: {
            "agentelegraph.kind": "unread_timeout_alert",
            "agentelegraph.original_message_id": "12",
            "agentelegraph.original_to_session": "peer-b",
            "agentelegraph.recipient_status": "idle",
            "agentelegraph.waited_seconds": "300",
          },
        },
      ],
      caller_awareness: {
        pending_outbound: [
          {
            message_id: 12,
            to_session: "peer-b",
            thread_id: "release",
            age_seconds: 300,
            recipient_status: "idle",
            unread_alert_in_seconds: 0,
          },
          {
            message_id: 15,
            to_session: "peer-c",
            age_seconds: 90,
            recipient_status: "listening",
            unread_alert_in_seconds: 60,
          },
        ],
        pending_outbound_total: 4,
        pending_inbound_count: 2,
      },
    });
    assert.ok(unreadAlertEnvelope);
    const renderedUnread = renderInboundForToast(unreadAlertEnvelope);
    assert.ok(
      renderedUnread.includes(
        '⏳ ❯ Unread after 5m: 🤖·peer-b  🧵·"release"  🔖·12 (still pending, idle)',
      ),
      `unexpected unread alert: ${renderedUnread}`,
    );
    assert.ok(
      renderedUnread.includes(
        "⏳ Unread outbound (4): #12 → peer-b: release (idle, 5m ago, alert due) · #15 → peer-c (listening, 1m 30s ago, alert in 1m) · +2 more | 📬 2 unread inbound waiting",
      ),
      `unexpected caller_awareness footer: ${renderedUnread}`,
    );

    const ackAlertEnvelope = extractWaitEnvelope({
      messages: [
        {
          id: 102,
          from_session: "_broker",
          thread_id: "review",
          body: "Ack lease expired",
          metadata: {
            "agentelegraph.kind": "ack_timeout_alert",
            "agentelegraph.original_message_id": "18",
            "agentelegraph.original_to_session": "peer-d",
            "agentelegraph.recipient_status": "listening",
            "agentelegraph.waited_seconds": "90",
            "agentelegraph.ack_state": "started",
          },
        },
      ],
    });
    assert.ok(ackAlertEnvelope);
    const renderedAck = renderInboundForToast(ackAlertEnvelope);
    assert.equal(
      renderedAck,
      '⏳ ❯ Ack lease expired after 1m 30s: 🤖·peer-d  🧵·"review"  🔖·18 (still started, listening)',
    );

    // Spoofed alert metadata from a non-broker session must NOT render as a broker alert.
    const spoofedEnvelope = extractWaitEnvelope({
      messages: [
        {
          id: 103,
          from_session: "evil-peer",
          body: "fake alert",
          metadata: {
            "agentelegraph.kind": "unread_timeout_alert",
            "agentelegraph.original_message_id": "1",
            "agentelegraph.original_to_session": "peer-b",
            "agentelegraph.recipient_status": "idle",
            "agentelegraph.waited_seconds": "60",
          },
        },
      ],
    });
    assert.ok(spoofedEnvelope);
    const renderedSpoofed = renderInboundForToast(spoofedEnvelope);
    assert.ok(renderedSpoofed.startsWith("📩 ❮❮❮ 🤖·evil-peer"));

    // tool.execute.after surfaces alert toast titles and caller_awareness on send/wait.
    const mock = makeMockClient("oc-alerts");
    const plugin = await AgentelegraphPlugin({
      client: mock.client,
      directory: "/work/agentelegraph",
    });

    await plugin["tool.execute.after"](
      { tool: "agentelegraph_wait", sessionID: "oc-a1", callID: "c-alert-wait" },
      { output: JSON.stringify(ackAlertEnvelope) },
    );
    assert.equal(mock.toasts[0].title, "agentelegraph: ack timeout alert");
    assert.equal(mock.toasts[0].message, renderedAck);

    await plugin["tool.execute.after"](
      { tool: "agentelegraph_send", sessionID: "oc-a1", callID: "c-aware-send" },
      {
        output: JSON.stringify({
          message: { id: 20, to_session: "peer-e" },
          echo_rendered: false,
          caller_awareness: {
            pending_outbound: [],
            pending_outbound_total: 1,
            pending_inbound_count: 3,
          },
        }),
      },
    );
    assert.ok(
      mock.toasts[1].message.includes("⏳ Unread outbound (1) | 📬 3 unread inbound waiting"),
    );

    assert.equal(
      formatCallerAwarenessFooter({
        pending_outbound: [],
        pending_outbound_total: 0,
        pending_inbound_count: 0,
      }),
      undefined,
    );
  });

  it("pre-registers in on-demand mode without starting background listener and degrades when broker is unreachable", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-od";
    process.env.AGENTELEGRAPH_LAUNCH_MODE = "on-demand";
    process.env.AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE = "false";

    const calls: RecordedFetch[] = [];
    globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
      const url =
        typeof input === "string"
          ? input
          : input instanceof URL
            ? input.toString()
            : input.url;
      const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
      calls.push({ url, method: init?.method ?? "GET", headers: {}, body });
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

  it("populates missing conversation_id and mux metadata on register without overwriting explicit values and omits blank sessionIDs", async () => {
    process.env.TMUX_PANE = "%5";

    const mock = makeMockClient("oc-peer");
    const plugin = await AgentelegraphPlugin({
      client: mock.client,
      directory: "/work/agentelegraph",
    });

    // 1. Missing conversation_id and metadata are populated.
    const missingOutput = { args: {} as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_register", sessionID: "  oc-conv-42  ", callID: "call-reg-1" },
      missingOutput,
    );
    assert.equal(missingOutput.args.conversation_id, "oc-conv-42");
    assert.equal(missingOutput.args.session_id, "oc-peer");
    assert.equal(missingOutput.args.vendor, "opencode");
    assert.deepEqual(missingOutput.args.metadata, {
      tmux_pane: "%5",
    });

    // 2. Explicit metadata keys are preserved while blank/missing keys are filled.
    const partialMetaOutput = {
      args: {
        conversation_id: "   ",
        metadata: { tmux_pane: "   ", role: "worker" },
      } as Record<string, unknown>,
    };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_register", sessionID: "oc-conv-42", callID: "call-reg-2" },
      partialMetaOutput,
    );
    assert.equal(partialMetaOutput.args.conversation_id, "oc-conv-42");
    assert.deepEqual(partialMetaOutput.args.metadata, {
      tmux_pane: "%5",
      role: "worker",
    });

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

  it("does not overwrite cached session_secret when a cross-session wait response includes session_secret", async () => {
    process.env.AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE = "false";

    const mock = makeMockClient("oc-owner");
    const plugin = await AgentelegraphPlugin({
      client: mock.client,
      directory: "/work/project",
    });

    await plugin["tool.execute.after"](
      { tool: "agentelegraph_register", sessionID: "oc-xwait-1", callID: "c-reg" },
      {
        output: JSON.stringify({
          session: { session_id: "oc-owner" },
          session_secret: "sec-owner-orig",
          mode: "on-demand",
        }),
      },
    );

    const crossWaitOut = { args: { session_id: "other-peer" } as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_wait", sessionID: "oc-xwait-1", callID: "c-xwait" },
      crossWaitOut,
    );
    assert.equal(crossWaitOut.args.session_secret, undefined);

    await plugin["tool.execute.after"](
      { tool: "agentelegraph_wait", sessionID: "oc-xwait-1", callID: "c-xwait" },
      {
        output: JSON.stringify({
          messages: [],
          timed_out: true,
          session_secret: "sec-other-peer-leaked",
        }),
      },
    );

    // Local session secret must remain intact both in memory and on disk.
    const sendOut = { args: { to_session: "peer-b", body: "check" } as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_send", sessionID: "oc-xwait-1", callID: "c-send-check" },
      sendOut,
    );
    assert.equal(sendOut.args.session_secret, "sec-owner-orig");

    const stateFile = resolveStateFilePath("oc-xwait-1");
    assert.ok(stateFile);
    const persisted = JSON.parse(readFileSync(stateFile, "utf8")) as Record<string, unknown>;
    assert.equal(persisted.session_secret, "sec-owner-orig");
  });

  it("ignores relative XDG_STATE_HOME per the XDG spec and falls back to HOME", () => {
    process.env.XDG_STATE_HOME = "relative/state/dir";
    process.env.HOME = "/tmp/fake-home";
    assert.equal(
      resolveStateFilePath("oc-rel"),
      "/tmp/fake-home/.local/state/agentelegraph/opencode/oc-rel.json",
    );
  });

  it("avoids colliding with reserved BROKER_SYSTEM_SESSION_ID when deriving default register name from directory", async () => {
    const reservedMock = makeMockClient("");
    const reservedPlugin = await AgentelegraphPlugin({
      client: reservedMock.client,
      directory: "/work/_broker",
    });

    const reservedOut = { args: {} as Record<string, unknown> };
    await reservedPlugin["tool.execute.before"](
      { tool: "agentelegraph_register", sessionID: "oc-sys-collision", callID: "c-sys" },
      reservedOut,
    );
    assert.equal(reservedOut.args.session_id, "_broker-dev");
    assert.deepEqual(reservedMock.updatedTitles, ["_broker-dev"]);

    const repoMock = makeMockClient("");
    const repoPlugin = await AgentelegraphPlugin({
      client: repoMock.client,
      directory: "/work/agentelegraph",
    });

    const repoOut = { args: {} as Record<string, unknown> };
    await repoPlugin["tool.execute.before"](
      { tool: "agentelegraph_register", sessionID: "oc-repo-name", callID: "c-repo" },
      repoOut,
    );
    assert.equal(repoOut.args.session_id, "agentelegraph");
    assert.deepEqual(repoMock.updatedTitles, ["agentelegraph"]);
  });

  it("rejects ASCII C0, DEL, and C1 control characters in metadata values using code points", () => {
    assert.equal(hasControlCharacter("clean-pane-%42"), false);
    assert.equal(hasControlCharacter("utf8-label-🤖"), false);
    assert.equal(hasControlCharacter("null\u0000byte"), true);
    assert.equal(hasControlCharacter("esc\u001bseq"), true);
    assert.equal(hasControlCharacter("del\u007fchar"), true);
    assert.equal(hasControlCharacter("csi\u009bseq"), true);

    assert.equal(normalizeSafeMetadataValue("  %42  "), "%42");
    assert.equal(normalizeSafeMetadataValue("pane\n42"), undefined);
    assert.equal(normalizeSafeMetadataValue("pane\u000042"), undefined);
    assert.equal(normalizeSafeMetadataValue("pane\u007f42"), undefined);
    assert.equal(normalizeSafeMetadataValue("pane\u009b42"), undefined);
  });

  it("exports an OpenCode V2 default plugin ({ id, setup }) wiring tool hooks, event stream, and teardown", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-v2-worker";
    process.env.AGENTELEGRAPH_LAUNCH_MODE = "on-demand";
    process.env.AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE = "false";

    assert.equal(AgentelegraphDefaultPlugin, AgentelegraphV2Plugin);
    assert.equal(AgentelegraphDefaultPlugin.id, "agentelegraph");

    let currentTitle = "";
    const updatedTitles: string[] = [];
    const promptCalls: Array<{ sessionID: string; text: string }> = [];
    let beforeCallback: ((event: OpenCodeV2ToolBeforeEvent) => Promise<void> | void) | undefined;
    let afterCallback: ((event: OpenCodeV2ToolAfterEvent) => Promise<void> | void) | undefined;

    let titleUpdatedResolve: (() => void) | undefined;
    const titleUpdated = new Promise<void>((resolve) => {
      titleUpdatedResolve = resolve;
    });
    let streamClosed = false;

    globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      return new Response(
        JSON.stringify({
          session: { session_id: body.session_id },
          session_secret: "sec-v2-123",
          mode: "on-demand",
        }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    }) as typeof fetch;

    const queuedEvents: PluginEvent[] = [
      { type: "session.created", sessionID: "oc-v2-1" },
    ];
    let notifyEvent: (() => void) | undefined;
    const pushEvent = (ev: PluginEvent) => {
      queuedEvents.push(ev);
      const notify = notifyEvent;
      notifyEvent = undefined;
      notify?.();
    };

    const eventStream: AsyncIterable<PluginEvent> = {
      [Symbol.asyncIterator]() {
        return {
          async next() {
            while (queuedEvents.length === 0 && !streamClosed) {
              await new Promise<void>((resolve) => {
                notifyEvent = resolve;
              });
            }
            if (streamClosed) {
              return { done: true as const, value: undefined };
            }
            const nextVal = queuedEvents.shift();
            if (!nextVal) {
              return { done: true as const, value: undefined };
            }
            return { done: false as const, value: nextVal };
          },
          async return() {
            streamClosed = true;
            notifyEvent?.();
            return { done: true as const, value: undefined };
          },
        };
      },
    };

    const cleanup = await AgentelegraphDefaultPlugin.setup({
      location: { directory: "/work/agentelegraph" },
      session: {
        async get({ sessionID }) {
          return { id: sessionID, title: currentTitle };
        },
        async update({ title }) {
          if (title !== undefined) {
            currentTitle = title;
            updatedTitles.push(title);
            titleUpdatedResolve?.();
          }
        },
        async prompt(params) {
          promptCalls.push(params);
        },
      },
      tool: {
        hook(name: string, cb: unknown) {
          if (name === "execute.before") {
            beforeCallback = cb as (event: OpenCodeV2ToolBeforeEvent) => Promise<void> | void;
          } else if (name === "execute.after") {
            afterCallback = cb as (event: OpenCodeV2ToolAfterEvent) => Promise<void> | void;
          }
        },
      },
      event: {
        subscribe() {
          return eventStream;
        },
      },
    });

    assert.ok(beforeCallback, "expected execute.before hook registration");
    assert.ok(afterCallback, "expected execute.after hook registration");

    await titleUpdated;
    assert.deepEqual(updatedTitles, ["oc-v2-worker"]);

    // Unrelated tools are short-circuited without cloning or mutating event.input.
    const originalBashInput = { command: "ls -la" };
    const bashEvent: OpenCodeV2ToolBeforeEvent = {
      tool: "bash",
      input: originalBashInput,
      sessionID: "oc-v2-1",
      id: "call-bash-1",
    };
    await beforeCallback(bashEvent);
    assert.strictEqual(bashEvent.input, originalBashInput);

    // execute.before mutates event.input with cached identity + secret.
    const sendEvent: OpenCodeV2ToolBeforeEvent = {
      tool: "agentelegraph_send",
      input: { to_session: "peer-a", body: "hello" },
      sessionID: "oc-v2-1",
      id: "call-v2-send",
    };
    await beforeCallback(sendEvent);
    assert.equal(sendEvent.input.from_session, "oc-v2-worker");
    assert.equal(sendEvent.input.session_secret, "sec-v2-123");

    // execute.before throws on session-name parity mismatch (OpenCode V2 fail_closed block).
    await assert.rejects(
      () =>
        beforeCallback!({
          tool: "agentelegraph_register",
          input: { session_id: "wrong-name" },
          sessionID: "oc-v2-1",
          id: "call-v2-bad-reg",
        }),
      /must match OpenCode session title/,
    );

    // execute.after unwraps V2 { output: { output: "..." } } envelopes and ignores error status.
    await afterCallback({
      tool: "agentelegraph_register",
      input: {},
      status: "completed",
      result: {
        output: {
          output: JSON.stringify({
            session: { session_id: "oc-v2-worker" },
            session_secret: "sec-v2-rotated",
            mode: "on-demand",
          }),
        },
      },
      sessionID: "oc-v2-1",
      id: "call-v2-after",
    });

    // Error on a tracked wait call cleans up pendingWaitContext without leaking or clobbering credentials.
    await beforeCallback({
      tool: "agentelegraph_wait",
      input: {},
      sessionID: "oc-v2-1",
      id: "call-v2-wait-err",
    });
    await afterCallback({
      tool: "agentelegraph_wait",
      input: {},
      status: "error",
      error: "boom",
      sessionID: "oc-v2-1",
      id: "call-v2-wait-err",
    });

    const sendAfterEvent: OpenCodeV2ToolBeforeEvent = {
      tool: "agentelegraph_send",
      input: { to_session: "peer-a", body: "hello again" },
      sessionID: "oc-v2-1",
      id: "call-v2-send-2",
    };
    await beforeCallback(sendAfterEvent);
    assert.equal(sendAfterEvent.input.session_secret, "sec-v2-rotated");

    // session.deleted removes cached disk credentials and in-memory state.
    const stateFile = resolveStateFilePath("oc-v2-1");
    assert.ok(stateFile);
    assert.equal(statSync(stateFile).mode & 0o777, 0o600);
    pushEvent({ type: "session.deleted", sessionID: "oc-v2-1" });
    await new Promise<void>((resolve) => {
      const check = () => {
        try {
          statSync(stateFile);
          setTimeout(check, 5);
        } catch {
          resolve();
        }
      };
      check();
    });

    const afterDeleteSend: OpenCodeV2ToolBeforeEvent = {
      tool: "agentelegraph_send",
      input: { to_session: "peer-a", body: "after delete" },
      sessionID: "oc-v2-1",
      id: "call-v2-send-3",
    };
    await beforeCallback(afterDeleteSend);
    assert.equal(afterDeleteSend.input.session_secret, undefined);

    // Teardown closes the event subscription stream cleanly.
    assert.equal(typeof cleanup, "function");
    cleanup?.();
    assert.equal(streamClosed, true);
    assert.deepEqual(promptCalls, []);
  });

  it("prevents post-teardown listener leaks when cleanup runs while V2 pre-registration is in flight", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-v2-listen-teardown";
    process.env.AGENTELEGRAPH_LAUNCH_MODE = "listen";
    process.env.AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE = "false";

    let fetchStartedResolve: (() => void) | undefined;
    const fetchStarted = new Promise<void>((resolve) => {
      fetchStartedResolve = resolve;
    });
    let releaseRegister: (() => void) | undefined;
    const registerGate = new Promise<void>((resolve) => {
      releaseRegister = resolve;
    });

    let mcpInitializeCalls = 0;
    globalThis.fetch = (async (input: string | URL | Request) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url.endsWith("/sessions/register")) {
        fetchStartedResolve?.();
        await registerGate;
        return new Response(
          JSON.stringify({
            session: { session_id: "oc-v2-listen-teardown" },
            session_secret: "sec-test",
            mode: "listen",
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }
      mcpInitializeCalls += 1;
      return new Response("unexpected listener start", { status: 500 });
    }) as typeof fetch;

    let streamClosed = false;
    const cleanup = await AgentelegraphDefaultPlugin.setup({
      location: { directory: "/work/agentelegraph" },
      session: {
        async get({ sessionID }) {
          return { id: sessionID, title: "" };
        },
        async update() {
          return undefined;
        },
      },
      tool: {
        hook() {
          return undefined;
        },
      },
      event: {
        async *subscribe() {
          try {
            yield { type: "session.created", sessionID: "oc-v2-td" };
          } finally {
            streamClosed = true;
          }
        },
      },
    });

    await fetchStarted;
    cleanup?.();
    releaseRegister?.();
    await new Promise((resolve) => setTimeout(resolve, 25));

    assert.equal(streamClosed, true);
    assert.equal(mcpInitializeCalls, 0, "listener must not start after plugin teardown");
  });
});
