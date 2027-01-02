import assert from "node:assert/strict";
import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, it } from "node:test";

import AgentelegraphDefaultPlugin, {
  AgentelegraphPlugin,
  AgentelegraphV2Plugin,
  PLUGIN_VERSION,
  extractWaitEnvelope,
  fnv1a64Hex,
  formatCallerAwarenessFooter,
  formatOsc2Sequence,
  hasControlCharacter,
  loadPluginConfig,
  normalizeSafeMetadataValue,
  parseConfigYaml,
  planMuxTitleCommands,
  planTitleSync,
  renderInboundForToast,
  resolveBrokerBaseUrl,
  resolveBrokerUrl,
  resolveStateFilePath,
  sanitizeStateSessionFilename,
  syncTerminalTitleBestEffort,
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
let tempRoot = "";
let tempStateHome = "";
let tempConfigHome = "";

beforeEach(() => {
  tempRoot = mkdtempSync(join(tmpdir(), "agentelegraph-opencode-test-"));
  tempStateHome = join(tempRoot, "state");
  tempConfigHome = join(tempRoot, "config");
  mkdirSync(tempStateHome, { recursive: true });
  mkdirSync(tempConfigHome, { recursive: true });
  process.env.XDG_STATE_HOME = tempStateHome;
  process.env.XDG_CONFIG_HOME = tempConfigHome;
  process.env.AGENTELEGRAPH_SYSTEM_CONFIG = join(tempRoot, "nonexistent-system.yaml");
  delete process.env.AGENTELEGRAPH_DISABLE;
  delete process.env.AGENTELEGRAPH_URL;
  delete process.env.AGENTELEGRAPH_HOST;
  delete process.env.AGENTELEGRAPH_PORT;
  delete process.env.AGENTELEGRAPH_MCP_PATH;
  delete process.env.AGENTELEGRAPH__SERVER__HOST;
  delete process.env.AGENTELEGRAPH__SERVER__PORT;
  delete process.env.AGENTELEGRAPH__SERVER__MCP_PATH;
  delete process.env.AGENTELEGRAPH__DISPLAY__PROGRAMMATIC_RENDER;
  delete process.env.AGENTELEGRAPH_LAUNCH_NAME;
  delete process.env.AGENTELEGRAPH_LAUNCH_MODE;
  delete process.env.AGENTELEGRAPH__LAUNCH__MODE;
  delete process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE;
  delete process.env.AGENTELEGRAPH__MULTIPLEXER__FALLBACK;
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
  if (tempRoot) {
    rmSync(tempRoot, { recursive: true, force: true });
    tempRoot = "";
    tempStateHome = "";
    tempConfigHome = "";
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

const FAST_TEST_OPTIONS = {
  initialRetryDelayMs: 2,
  maxRetryDelayMs: 8,
  fastFetchTimeoutMs: 500,
};

describe("OpenCode agentelegraph plugin", () => {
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

  it("layers system config.yaml, user config.yaml, and AGENTELEGRAPH__* env overrides cleanly", () => {
    const systemCfgPath = join(tempRoot, "system.yaml");
    const userCfgDir = join(tempConfigHome, "agentelegraph");
    mkdirSync(userCfgDir, { recursive: true });
    const userCfgPath = join(userCfgDir, "config.yaml");

    writeFileSync(
      systemCfgPath,
      [
        "# system config",
        "storage:",
        "  archive:",
        "    rules:",
        "      - name: keep",
        "        server:",
        "          host: wrong-nested-list-item",
        "server:",
        '  host: "::1" # ipv6 loopback',
        "  port: 8444",
        '  mcp_path: "/sys-mcp"',
        "display:",
        "  programmatic_render: never # disable toasts",
        "multiplexer:",
        "  sync_title: false",
        "  fallback: none",
        "",
      ].join("\n"),
      "utf8",
    );
    process.env.AGENTELEGRAPH_SYSTEM_CONFIG = systemCfgPath;

    const sysOnly = loadPluginConfig();
    assert.deepEqual(sysOnly, {
      server: { host: "::1", port: "8444", mcpPath: "/sys-mcp" },
      display: { programmaticRender: "never" },
      multiplexer: { syncTitle: false, fallback: "none" },
    });
    assert.equal(resolveBrokerUrl(), "http://[::1]:8444/sys-mcp");
    assert.equal(resolveBrokerBaseUrl(), "http://[::1]:8444");

    // Sparse user config overrides only specified keys while preserving system values.
    writeFileSync(
      userCfgPath,
      [
        "server: { port: 9555 }",
        "multiplexer:",
        "  sync_title: true",
        "  fallback: 'osc2'",
        "",
      ].join("\n"),
      "utf8",
    );
    const merged = loadPluginConfig();
    assert.deepEqual(merged, {
      server: { host: "::1", port: "9555", mcpPath: "/sys-mcp" },
      display: { programmaticRender: "never" },
      multiplexer: { syncTitle: true, fallback: "osc2" },
    });

    // Env overrides beat both system and user YAML.
    process.env.AGENTELEGRAPH__SERVER__PORT = "9666";
    process.env.AGENTELEGRAPH__DISPLAY__PROGRAMMATIC_RENDER = "auto";
    process.env.AGENTELEGRAPH__MULTIPLEXER__FALLBACK = "none";
    const envOverridden = loadPluginConfig();
    assert.equal(envOverridden.server.port, "9666");
    assert.equal(envOverridden.display.programmaticRender, "auto");
    assert.equal(envOverridden.multiplexer.fallback, "none");

    // Block scalars and comments inside quoted strings do not corrupt parsing.
    const parsed = parseConfigYaml(
      'server:\n  host: "127.0.0.1" # keep\nnotes: |\n  server:\n    host: ignored\nmultiplexer:\n  fallback: osc2\n',
    );
    assert.equal(parsed["server.host"], "127.0.0.1");
    assert.equal(parsed["multiplexer.fallback"], "osc2");
  });

  it("plans tmux -t <TMUX_PANE> -- commands, OSC 2 fallback, and respects multiplexer.{sync_title,fallback}", async () => {
    process.env.TMUX = "/tmp/tmux-1000/default,123,0";
    process.env.TMUX_PANE = "%42";
    assert.deepEqual(planMuxTitleCommands("-review"), [
      { program: "tmux", args: ["rename-window", "-t", "%42", "--", "-review"] },
    ]);

    delete process.env.TMUX_PANE;
    assert.deepEqual(planMuxTitleCommands("worker-a"), [
      { program: "tmux", args: ["rename-window", "--", "worker-a"] },
    ]);

    // Outside tmux, default fallback emits OSC 2 stripping C0/DEL/C1 control chars.
    delete process.env.TMUX;
    assert.equal(
      formatOsc2Sequence("peer\u001b[31m-ok\u0007\u007f\u009b"),
      "\u001b]2;peer[31m-ok\u0007",
    );
    assert.deepEqual(planTitleSync("worker-osc2"), {
      kind: "osc2",
      sequence: "\u001b]2;worker-osc2\u0007",
    });

    const fakeTty = join(tempRoot, "fake-tty");
    writeFileSync(fakeTty, "", "utf8");
    await syncTerminalTitleBestEffort("worker-osc2", fakeTty);
    assert.equal(readFileSync(fakeTty, "utf8"), "\u001b]2;worker-osc2\u0007");

    // multiplexer.fallback: none disables OSC 2 outside tmux.
    process.env.AGENTELEGRAPH__MULTIPLEXER__FALLBACK = "none";
    assert.equal(planTitleSync("worker-none"), undefined);

    // multiplexer.sync_title: false disables both tmux and OSC 2.
    process.env.TMUX = "/tmp/tmux-1000/default,123,0";
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";
    assert.deepEqual(planMuxTitleCommands("-lead"), []);
    assert.equal(planTitleSync("-lead"), undefined);
  });

  it("produces Go-parity FNV-1a64 state-store filenames matching internal/client/state_store.go", () => {
    // Vectors verified directly against Go internal/client/state_store.go:SanitizeFilenameComponent.
    const vectors: ReadonlyArray<readonly [string, string]> = [
      ["oc-1", "oc-1.json"],
      ["session/with:slash", "session_with_slash-975d42877e29a303.json"],
      ["session:with/slash", "session_with_slash-94383bc87ecb7c89.json"],
      ["..", "entry-07da1a07b4a03f2d.json"],
      ["...", "entry-f7d93e17ec4b1219.json"],
      ["a".repeat(140), `${"a".repeat(128)}-a4c524e5f4db9641.json`],
      ["peer-🤖", "peer-____-824c6ce5166da1db.json"],
      ["  hello world  ", "hello_world-779a65e7023cd2e7.json"],
    ];
    for (const [input, expected] of vectors) {
      assert.equal(
        sanitizeStateSessionFilename(input),
        expected,
        `Go-parity mismatch for ${JSON.stringify(input)}`,
      );
    }
    assert.equal(sanitizeStateSessionFilename("   "), undefined);
    assert.equal(fnv1a64Hex("session/with:slash"), "975d42877e29a303");
    assert.notEqual(
      resolveStateFilePath("session/with:slash"),
      resolveStateFilePath("session:with/slash"),
    );
  });

  it("pre-registers on session.created in listen mode via POST /messages/wait, persists Go-parity 0o600 state, and cancels waiter on session.deleted", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-listen";
    process.env.AGENTELEGRAPH_LAUNCH_MODE = "listen";
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";
    process.env.TMUX_PANE = "%7";

    const calls: RecordedFetch[] = [];
    let waitStartedResolve: (() => void) | undefined;
    const waitStarted = new Promise<void>((resolve) => {
      waitStartedResolve = resolve;
    });
    let waitAborted = false;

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

      if (url.endsWith("/messages/wait")) {
        waitStartedResolve?.();
        return await new Promise<Response>((_resolve, reject) => {
          init?.signal?.addEventListener(
            "abort",
            () => {
              waitAborted = true;
              reject(new DOMException("aborted", "AbortError"));
            },
            { once: true },
          );
        });
      }

      if (url.endsWith("/waiters/cancel")) {
        return new Response(JSON.stringify({ cancelled: 1 }), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      }

      return new Response("not found", { status: 404 });
    }) as typeof fetch;

    const mock = makeMockClient("");
    const plugin = await AgentelegraphPlugin(
      { client: mock.client, directory: "/work/agentelegraph" },
      FAST_TEST_OPTIONS,
    );

    await plugin.event({
      event: {
        type: "session.created",
        properties: { info: { id: "oc-1" } },
      },
    });
    await waitStarted;

    // 1. Pre-registration POST /sessions/register occurred with versioned User-Agent and mux metadata.
    const regCall = calls.find((c) => c.url === "http://127.0.0.1:7337/sessions/register");
    assert.ok(regCall, "expected POST /sessions/register");
    assert.equal(regCall.headers["user-agent"], `agentelegraph-opencode-plugin/${PLUGIN_VERSION}`);
    assert.equal(regCall.body.session_id, "oc-listen");
    assert.equal(regCall.body.vendor, "opencode");
    assert.equal(regCall.body.workspace, "/work/agentelegraph");
    assert.equal(regCall.body.mode, "listen");
    assert.equal(regCall.body.conversation_id, "oc-1");
    assert.deepEqual(regCall.body.metadata, { tmux_pane: "%7" });

    // 2. Background listener uses stateless POST /messages/wait (never MCP initialize).
    const waitCall = calls.find((c) => c.url === "http://127.0.0.1:7337/messages/wait");
    assert.ok(waitCall, "expected stateless POST /messages/wait");
    assert.equal(waitCall.headers["user-agent"], `agentelegraph-opencode-plugin/${PLUGIN_VERSION}`);
    assert.equal(waitCall.body.session_id, "oc-listen");
    assert.equal(waitCall.body.session_secret, "sec-oc-123");
    assert.equal(waitCall.body.vendor, "opencode");
    assert.equal(waitCall.body.mode, "listen");
    assert.equal(waitCall.body.workspace, "/work/agentelegraph");
    assert.equal(
      calls.some((c) => c.url.endsWith("/mcp")),
      false,
      "listener must not open stateful MCP sessions",
    );

    // 3. Persisted on disk with 0o600 permissions and Go-compatible SessionCredentialRecord fields.
    const stateFile = resolveStateFilePath("oc-1");
    assert.ok(stateFile, "expected state file path");
    assert.equal(statSync(stateFile).mode & 0o777, 0o600);
    const persisted = JSON.parse(readFileSync(stateFile, "utf8")) as Record<string, unknown>;
    assert.equal(persisted.schema_version, 1);
    assert.equal(persisted.session_id, "oc-listen");
    assert.equal(persisted.session_secret, "sec-oc-123");
    assert.equal(persisted.vendor, "opencode");
    assert.equal(persisted.mode, "listen");
    assert.equal(typeof persisted.updated_at_ms, "number");

    // 4. OpenCode session title synced and registration toast displayed.
    assert.deepEqual(mock.updatedTitles, ["oc-listen"]);
    assert.equal(mock.toasts.length, 1);
    assert.equal(mock.toasts[0].title, "agentelegraph: registered");
    assert.equal(mock.toasts[0].message, "oc-listen (listen)");

    // 5. Subsequent tool.execute.before calls inject cached identity & secret when omitted.
    const sendOutput = {
      args: { to_session: "peer-b", body: "hello" } as Record<string, unknown>,
    };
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

    // 6. session.deleted aborts in-flight wait, calls POST /waiters/cancel (clean_exit: true), and wipes state.
    await plugin.event({
      event: {
        type: "session.deleted",
        properties: { info: { id: "oc-1" } },
      },
    });
    assert.equal(waitAborted, true, "expected session.deleted to abort parked POST /messages/wait");
    const cancelCall = calls.find((c) => c.url === "http://127.0.0.1:7337/waiters/cancel");
    assert.ok(cancelCall, "expected POST /waiters/cancel on session.deleted");
    assert.equal(cancelCall.body.session_id, "oc-listen");
    assert.equal(cancelCall.body.session_secret, "sec-oc-123");
    assert.equal(cancelCall.body.clean_exit, true);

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
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";

    let waitCalls = 0;
    let promptReceivedResolve: (() => void) | undefined;
    const promptReceived = new Promise<void>((resolve) => {
      promptReceivedResolve = resolve;
    });

    const renderedCard = '📩 ❮❮❮ 🤖·peer-a  🧵·"deploy"  🔖·42\nShip it!';
    globalThis.fetch = (async (input: string | URL | Request) => {
      const url =
        typeof input === "string"
          ? input
          : input instanceof URL
            ? input.toString()
            : input.url;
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
      if (url.endsWith("/messages/wait")) {
        waitCalls += 1;
        if (waitCalls === 1) {
          return new Response(
            JSON.stringify({
              messages: [{ id: 42, from_session: "peer-a", thread_id: "deploy" }],
              echo_rendered: true,
              rendered: renderedCard,
            }),
            { status: 200, headers: { "content-type": "application/json" } },
          );
        }
        return new Response(JSON.stringify({ messages: [], cancelled: true }), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      }
      return new Response("not found", { status: 404 });
    }) as typeof fetch;

    const mock = makeMockClient("", {
      promptAsyncImpl: async ({ body }) => {
        mock.prompts.push(body.parts.map((p) => p.text).join("\n"));
        promptReceivedResolve?.();
      },
    });
    const plugin = await AgentelegraphPlugin(
      { client: mock.client, directory: "/work/agentelegraph" },
      FAST_TEST_OPTIONS,
    );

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
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";

    const loggedErrors: string[] = [];
    console.error = (...args: unknown[]) => {
      loggedErrors.push(args.map(String).join(" "));
    };

    let waitCalls = 0;
    let errToastResolve: (() => void) | undefined;
    const errToastSeen = new Promise<void>((resolve) => {
      errToastResolve = resolve;
    });

    globalThis.fetch = (async (input: string | URL | Request) => {
      const url =
        typeof input === "string"
          ? input
          : input instanceof URL
            ? input.toString()
            : input.url;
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
      if (url.endsWith("/messages/wait")) {
        waitCalls += 1;
        if (waitCalls === 1) {
          return new Response(
            JSON.stringify({
              messages: [{ id: 5, from_session: "peer-z", body: "critical payload" }],
            }),
            { status: 200, headers: { "content-type": "application/json" } },
          );
        }
        return new Response(JSON.stringify({ messages: [], cancelled: true }), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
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

    const plugin = await AgentelegraphPlugin(
      { client: mock.client, directory: "/work/agentelegraph" },
      FAST_TEST_OPTIONS,
    );

    await plugin.event({
      event: { type: "session.created", properties: { info: { id: "oc-err-sess" } } },
    });
    await errToastSeen;

    assert.ok(
      loggedErrors.some(
        (line) => line.includes("promptAsync delivery failed") && line.includes("session busy"),
      ),
      "expected console.error with failure detail",
    );
    const errorToast = mock.toasts.find((t) => t.variant === "error");
    assert.ok(errorToast, "expected error toast on promptAsync failure");
    assert.equal(errorToast.title, "agentelegraph: delivery failed");
    assert.ok(errorToast.message.includes("session busy"));
    assert.ok(errorToast.message.includes("critical payload"));
  });

  it("retries POST /messages/wait after broker_restarting (with cancelled: true) and stops cleanly on terminal HTTP 401/403/404", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-reconn";
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";

    for (const terminalStatus of [401, 403, 404]) {
      let waitCalls = 0;
      let terminalObservedResolve: (() => void) | undefined;
      const terminalObserved = new Promise<void>((resolve) => {
        terminalObservedResolve = resolve;
      });

      globalThis.fetch = (async (input: string | URL | Request) => {
        const url =
          typeof input === "string"
            ? input
            : input instanceof URL
              ? input.toString()
              : input.url;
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
        if (url.endsWith("/messages/wait")) {
          waitCalls += 1;
          if (waitCalls === 1) {
            // Exact Go WaitOutcomeBrokerRestarting payload sets both broker_restarting and cancelled.
            return new Response(
              JSON.stringify({ messages: [], cancelled: true, broker_restarting: true }),
              { status: 200, headers: { "content-type": "application/json" } },
            );
          }
          if (waitCalls === 2) {
            return new Response(JSON.stringify({ messages: [], timed_out: true }), {
              status: 200,
              headers: { "content-type": "application/json" },
            });
          }
          terminalObservedResolve?.();
          return new Response(JSON.stringify({ error: "terminal" }), {
            status: terminalStatus,
            headers: { "content-type": "application/json" },
          });
        }
        return new Response("not found", { status: 404 });
      }) as typeof fetch;

      const mock = makeMockClient("");
      const plugin = await AgentelegraphPlugin(
        { client: mock.client, directory: "/work/agentelegraph" },
        FAST_TEST_OPTIONS,
      );

      await plugin.event({
        event: {
          type: "session.created",
          properties: { info: { id: `oc-rc-${terminalStatus}` } },
        },
      });
      await terminalObserved;
      await new Promise((resolve) => setTimeout(resolve, 25));

      assert.equal(
        waitCalls,
        3,
        `expected listener to retry broker_restarting/timed_out then stop on HTTP ${terminalStatus}`,
      );
    }
  });

  it("recovers after >20 consecutive transient failures without permanently dying", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-resilient";
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";

    let waitAttempts = 0;
    let deliveredResolve: (() => void) | undefined;
    const delivered = new Promise<void>((resolve) => {
      deliveredResolve = resolve;
    });

    globalThis.fetch = (async (input: string | URL | Request) => {
      const url =
        typeof input === "string"
          ? input
          : input instanceof URL
            ? input.toString()
            : input.url;
      if (url.endsWith("/sessions/register")) {
        return new Response(
          JSON.stringify({
            session: { session_id: "oc-resilient" },
            session_secret: "sec-res-1",
            mode: "listen",
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }
      if (url.endsWith("/messages/wait")) {
        waitAttempts += 1;
        if (waitAttempts <= 25) {
          if (waitAttempts % 4 === 1) {
            throw new Error("ECONNREFUSED");
          }
          if (waitAttempts % 4 === 2) {
            return new Response("bad gateway", { status: 503 });
          }
          if (waitAttempts % 4 === 3) {
            return new Response(
              JSON.stringify({ messages: [], cancelled: true, broker_restarting: true }),
              { status: 200, headers: { "content-type": "application/json" } },
            );
          }
          return new Response("truncated-{", { status: 200 });
        }
        if (waitAttempts === 26) {
          return new Response(
            JSON.stringify({
              messages: [{ id: 77, from_session: "peer-r", body: "survived 25 failures" }],
            }),
            { status: 200, headers: { "content-type": "application/json" } },
          );
        }
        return new Response(JSON.stringify({ messages: [], cancelled: true }), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      }
      return new Response("not found", { status: 404 });
    }) as typeof fetch;

    const mock = makeMockClient("", {
      promptAsyncImpl: async ({ body }) => {
        mock.prompts.push(body.parts.map((p) => p.text).join("\n"));
        deliveredResolve?.();
      },
    });
    const plugin = await AgentelegraphPlugin(
      { client: mock.client, directory: "/work/agentelegraph" },
      { initialRetryDelayMs: 1, maxRetryDelayMs: 2 },
    );

    await plugin.event({
      event: { type: "session.created", properties: { info: { id: "oc-res-1" } } },
    });
    await delivered;

    assert.ok(waitAttempts >= 26, `expected >= 26 attempts, got ${waitAttempts}`);
    assert.equal(mock.prompts.length, 1);
    assert.ok(mock.prompts[0].includes("survived 25 failures"));
  });

  it("aborts hanging POST /messages/wait fetch via AbortSignal.timeout and recovers on next poll", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-timeout";
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";

    let waitAttempts = 0;
    let firstAbortedByTimeout = false;
    let firstAbortReasonName = "";
    let deliveredResolve: (() => void) | undefined;
    let deliveredReject: ((err: Error) => void) | undefined;
    const delivered = new Promise<void>((resolve, reject) => {
      deliveredResolve = resolve;
      deliveredReject = reject;
    });
    const safetyTimer = setTimeout(() => {
      deliveredReject?.(new Error("timed out waiting for AbortSignal.timeout recovery"));
    }, 5_000);

    globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
      const url =
        typeof input === "string"
          ? input
          : input instanceof URL
            ? input.toString()
            : input.url;
      if (url.endsWith("/sessions/register")) {
        return new Response(
          JSON.stringify({
            session: { session_id: "oc-timeout" },
            session_secret: "sec-to-1",
            mode: "listen",
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }
      if (url.endsWith("/messages/wait")) {
        waitAttempts += 1;
        if (waitAttempts === 1) {
          assert.ok(init?.signal, "expected combined AbortSignal on POST /messages/wait");
          return await new Promise<Response>((_resolve, reject) => {
            init.signal!.addEventListener(
              "abort",
              () => {
                firstAbortedByTimeout = true;
                const reason = init.signal!.reason;
                firstAbortReasonName =
                  reason instanceof Error ? reason.name : String(reason ?? "");
                reject(reason ?? new DOMException("timed out", "TimeoutError"));
              },
              { once: true },
            );
          });
        }
        if (waitAttempts === 2) {
          return new Response(
            JSON.stringify({
              messages: [{ id: 88, from_session: "peer-t", body: "recovered after timeout" }],
            }),
            { status: 200, headers: { "content-type": "application/json" } },
          );
        }
        return new Response(JSON.stringify({ messages: [], cancelled: true }), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      }
      return new Response("not found", { status: 404 });
    }) as typeof fetch;

    const mock = makeMockClient("", {
      promptAsyncImpl: async ({ body }) => {
        mock.prompts.push(body.parts.map((p) => p.text).join("\n"));
        deliveredResolve?.();
      },
    });
    const plugin = await AgentelegraphPlugin(
      { client: mock.client, directory: "/work/agentelegraph" },
      { waitFetchTimeoutMs: 30, initialRetryDelayMs: 2, maxRetryDelayMs: 4 },
    );

    try {
      await plugin.event({
        event: { type: "session.created", properties: { info: { id: "oc-to-1" } } },
      });
      await delivered;
    } finally {
      clearTimeout(safetyTimer);
    }

    assert.equal(firstAbortedByTimeout, true);
    assert.equal(firstAbortReasonName, "TimeoutError");
    assert.equal(mock.prompts.length, 1);
    assert.ok(mock.prompts[0].includes("recovered after timeout"));
  });

  it("rotates session_secret returned by POST /messages/wait and sends POST /waiters/cancel (clean_exit: false) when switching out of listen mode", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-switch";
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";

    const calls: RecordedFetch[] = [];
    let secondWaitStartedResolve: (() => void) | undefined;
    const secondWaitStarted = new Promise<void>((resolve) => {
      secondWaitStartedResolve = resolve;
    });
    let waitCalls = 0;

    globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
      const url =
        typeof input === "string"
          ? input
          : input instanceof URL
            ? input.toString()
            : input.url;
      const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
      calls.push({ url, method: init?.method ?? "GET", headers: normalizeHeaders(init?.headers), body });
      if (url.endsWith("/messages/wait")) {
        waitCalls += 1;
        if (waitCalls === 1) {
          return new Response(
            JSON.stringify({
              messages: [],
              timed_out: true,
              session_secret: "sec-rotated-http",
            }),
            { status: 200, headers: { "content-type": "application/json" } },
          );
        }
        secondWaitStartedResolve?.();
        return await new Promise<Response>((_resolve, reject) => {
          init?.signal?.addEventListener(
            "abort",
            () => reject(new DOMException("aborted", "AbortError")),
            { once: true },
          );
        });
      }
      if (url.endsWith("/waiters/cancel")) {
        return new Response(JSON.stringify({ cancelled: 1 }), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      }
      return new Response("not found", { status: 404 });
    }) as typeof fetch;

    const mock = makeMockClient("oc-switch");
    const plugin = await AgentelegraphPlugin(
      { client: mock.client, directory: "/work/agentelegraph" },
      FAST_TEST_OPTIONS,
    );

    await plugin["tool.execute.after"](
      { tool: "agentelegraph_register", sessionID: "oc-sw-1", callID: "c-sw-1" },
      {
        output: JSON.stringify({
          session: { session_id: "oc-switch" },
          session_secret: "sec-initial-http",
          mode: "listen",
        }),
      },
    );
    await secondWaitStarted;

    const waitReqs = calls.filter((c) => c.url.endsWith("/messages/wait"));
    assert.equal(waitReqs.length, 2);
    assert.equal(waitReqs[0].body.session_secret, "sec-initial-http");
    assert.equal(waitReqs[1].body.session_secret, "sec-rotated-http");

    // Re-registering in on-demand mode cancels active waiter with clean_exit: false.
    await plugin["tool.execute.after"](
      { tool: "agentelegraph_register", sessionID: "oc-sw-1", callID: "c-sw-2" },
      {
        output: JSON.stringify({
          session: { session_id: "oc-switch" },
          session_secret: "sec-rotated-http",
          mode: "on-demand",
        }),
      },
    );
    const cancelReq = calls.find((c) => c.url.endsWith("/waiters/cancel"));
    assert.ok(cancelReq, "expected POST /waiters/cancel when switching from listen to on-demand");
    assert.equal(cancelReq.body.session_id, "oc-switch");
    assert.equal(cancelReq.body.session_secret, "sec-rotated-http");
    assert.equal(cancelReq.body.clean_exit, false);
  });

  it("honors AGENTELEGRAPH_DISABLE across session.created, V1/V2 tool.execute.before, and tool.execute.after", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-disabled";
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";

    // Pre-populate state on disk so we verify disabled hooks don't inject cached secrets either.
    const seedMock = makeMockClient("oc-disabled");
    const seedPlugin = await AgentelegraphPlugin({
      client: seedMock.client,
      directory: "/work/agentelegraph",
    });
    await seedPlugin["tool.execute.after"](
      { tool: "agentelegraph_register", sessionID: "oc-dis-1", callID: "seed-reg" },
      {
        output: JSON.stringify({
          session: { session_id: "oc-disabled" },
          session_secret: "sec-dis-1",
          mode: "on-demand",
        }),
      },
    );

    process.env.AGENTELEGRAPH_DISABLE = "1";
    let fetchCalls = 0;
    globalThis.fetch = (async () => {
      fetchCalls += 1;
      return new Response("unexpected fetch", { status: 500 });
    }) as typeof fetch;

    // V1 plugin
    const mock = makeMockClient("oc-disabled");
    const plugin = await AgentelegraphPlugin({
      client: mock.client,
      directory: "/work/agentelegraph",
    });
    await plugin.event({
      event: { type: "session.created", properties: { info: { id: "oc-dis-2" } } },
    });

    const sendOut = { args: { to_session: "peer-b", body: "hi" } as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_send", sessionID: "oc-dis-1", callID: "dis-send" },
      sendOut,
    );
    assert.equal(sendOut.args.from_session, undefined);
    assert.equal(sendOut.args.session_secret, undefined);

    await plugin["tool.execute.after"](
      { tool: "agentelegraph_register", sessionID: "oc-dis-2", callID: "dis-reg" },
      {
        output: JSON.stringify({
          session: { session_id: "oc-disabled-new" },
          session_secret: "sec-dis-new",
          mode: "listen",
        }),
      },
    );
    assert.equal(mock.toasts.length, 0);
    assert.equal(fetchCalls, 0);
    const dis2Path = resolveStateFilePath("oc-dis-2");
    assert.ok(dis2Path);
    assert.throws(() => statSync(dis2Path));

    // session.deleted when disabled must not read, delete, or cancel pre-seeded disk state.
    const dis1Path = resolveStateFilePath("oc-dis-1");
    assert.ok(dis1Path);
    assert.ok(statSync(dis1Path).isFile());
    await plugin.event({
      event: { type: "session.deleted", properties: { info: { id: "oc-dis-1" } } },
    });
    assert.ok(statSync(dis1Path).isFile(), "disabled session.deleted must leave disk state untouched");
    assert.equal(fetchCalls, 0);

    // V2 plugin
    let beforeCb: ((ev: OpenCodeV2ToolBeforeEvent) => Promise<void> | void) | undefined;
    let afterCb: ((ev: OpenCodeV2ToolAfterEvent) => Promise<void> | void) | undefined;
    const cleanup = await AgentelegraphV2Plugin.setup({
      location: { directory: "/work/agentelegraph" },
      session: {
        async get({ sessionID }) {
          return { id: sessionID, title: "oc-disabled" };
        },
        async update() {
          throw new Error("update must not be called when disabled");
        },
      },
      tool: {
        hook(name: string, cb: unknown) {
          if (name === "execute.before") {
            beforeCb = cb as (ev: OpenCodeV2ToolBeforeEvent) => Promise<void> | void;
          } else if (name === "execute.after") {
            afterCb = cb as (ev: OpenCodeV2ToolAfterEvent) => Promise<void> | void;
          }
        },
      },
      tui: mock.client.tui,
    });
    const origInput = { to_session: "peer-b", body: "hi" };
    const beforeEv: OpenCodeV2ToolBeforeEvent = {
      tool: "agentelegraph_send",
      input: origInput,
      sessionID: "oc-dis-1",
      id: "v2-dis-1",
    };
    await beforeCb!(beforeEv);
    assert.strictEqual(beforeEv.input, origInput);
    await afterCb!({
      tool: "agentelegraph_send",
      input: origInput,
      status: "completed",
      result: JSON.stringify({ message: { id: 1, to_session: "peer-b" }, echo_rendered: false }),
      sessionID: "oc-dis-1",
      id: "v2-dis-1",
    });
    assert.equal(mock.toasts.length, 0);
    cleanup?.();
  });

  it("honors display.programmatic_render: never from config.yaml across tool toasts while still delivering background promptAsync", async () => {
    const userCfgDir = join(tempConfigHome, "agentelegraph");
    mkdirSync(userCfgDir, { recursive: true });
    writeFileSync(
      join(userCfgDir, "config.yaml"),
      "display:\n  programmatic_render: never\nmultiplexer:\n  sync_title: false\n",
      "utf8",
    );
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-never";

    let waitCalls = 0;
    let promptReceivedResolve: (() => void) | undefined;
    const promptReceived = new Promise<void>((resolve) => {
      promptReceivedResolve = resolve;
    });

    globalThis.fetch = (async (input: string | URL | Request) => {
      const url =
        typeof input === "string"
          ? input
          : input instanceof URL
            ? input.toString()
            : input.url;
      if (url.endsWith("/sessions/register")) {
        return new Response(
          JSON.stringify({
            session: { session_id: "oc-never" },
            session_secret: "sec-never-1",
            mode: "listen",
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }
      if (url.endsWith("/messages/wait")) {
        waitCalls += 1;
        if (waitCalls === 1) {
          return new Response(
            JSON.stringify({
              messages: [{ id: 10, from_session: "peer-n", body: "deliver without toast" }],
            }),
            { status: 200, headers: { "content-type": "application/json" } },
          );
        }
        return new Response(JSON.stringify({ messages: [], cancelled: true }), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      }
      return new Response("not found", { status: 404 });
    }) as typeof fetch;

    const mock = makeMockClient("", {
      promptAsyncImpl: async ({ body }) => {
        mock.prompts.push(body.parts.map((p) => p.text).join("\n"));
        promptReceivedResolve?.();
      },
    });
    const plugin = await AgentelegraphPlugin(
      { client: mock.client, directory: "/work/agentelegraph" },
      FAST_TEST_OPTIONS,
    );

    await plugin.event({
      event: { type: "session.created", properties: { info: { id: "oc-never-1" } } },
    });
    await promptReceived;

    // ack and query (which lack echo_rendered) and send/wait/register must all suppress TUI toasts.
    await plugin["tool.execute.after"](
      { tool: "agentelegraph_ack", sessionID: "oc-never-1", callID: "c-ack" },
      { output: JSON.stringify({ message: { id: 10, ack_state: "accepted" } }) },
    );
    await plugin["tool.execute.after"](
      { tool: "agentelegraph_query", sessionID: "oc-never-1", callID: "c-query" },
      { output: JSON.stringify({ view: "sessions", items: [{ session_id: "peer-n" }] }) },
    );
    await plugin["tool.execute.after"](
      { tool: "agentelegraph_send", sessionID: "oc-never-1", callID: "c-send" },
      { output: JSON.stringify({ message: { id: 11, to_session: "peer-n" }, echo_rendered: false }) },
    );

    assert.equal(mock.toasts.length, 0, "expected zero programmatic TUI toasts under programmatic_render: never");
    assert.equal(mock.prompts.length, 1);
    assert.ok(mock.prompts[0].includes("deliver without toast"));
  });

  it("auto-registering wait persists credentials, syncs OpenCode and terminal titles, and starts HTTP wait listener in listen mode", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    const fakeTty = join(tempRoot, "wait-autoreg-tty");
    writeFileSync(fakeTty, "", "utf8");

    let waitListenerStartedResolve: (() => void) | undefined;
    const waitListenerStarted = new Promise<void>((resolve) => {
      waitListenerStartedResolve = resolve;
    });
    const waitCalls: RecordedFetch[] = [];

    globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
      const url =
        typeof input === "string"
          ? input
          : input instanceof URL
            ? input.toString()
            : input.url;
      const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
      waitCalls.push({ url, method: init?.method ?? "GET", headers: normalizeHeaders(init?.headers), body });
      if (url.endsWith("/messages/wait")) {
        waitListenerStartedResolve?.();
        return new Response(JSON.stringify({ messages: [], cancelled: true }), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      }
      return new Response("not found", { status: 404 });
    }) as typeof fetch;

    const mock = makeMockClient("");
    const plugin = await AgentelegraphPlugin(
      { client: mock.client, directory: "/work/agentelegraph" },
      { ...FAST_TEST_OPTIONS, ttyPath: fakeTty },
    );

    const beforeOut = {
      args: { session_id: "auto-waiter", mode: "listen" } as Record<string, unknown>,
    };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_wait", sessionID: "oc-autowait-1", callID: "call-aw-1" },
      beforeOut,
    );
    await plugin["tool.execute.after"](
      { tool: "agentelegraph_wait", sessionID: "oc-autowait-1", callID: "call-aw-1" },
      {
        output: JSON.stringify({
          messages: [],
          timed_out: true,
          session_secret: "sec-autowait-1",
        }),
      },
    );

    await waitListenerStarted;

    assert.deepEqual(mock.updatedTitles, ["auto-waiter"]);
    assert.equal(readFileSync(fakeTty, "utf8"), "\u001b]2;auto-waiter\u0007");
    assert.equal(waitCalls.length, 1);
    assert.equal(waitCalls[0].url, "http://127.0.0.1:7337/messages/wait");
    assert.equal(waitCalls[0].body.session_id, "auto-waiter");
    assert.equal(waitCalls[0].body.session_secret, "sec-autowait-1");

    const stateFile = resolveStateFilePath("oc-autowait-1");
    assert.ok(stateFile);
    const persisted = JSON.parse(readFileSync(stateFile, "utf8")) as Record<string, unknown>;
    assert.equal(persisted.session_id, "auto-waiter");
    assert.equal(persisted.session_secret, "sec-autowait-1");
    assert.equal(persisted.mode, "listen");
  });

  it("cleans up pendingWaitContext on error, abort, and session.deleted so stale callIDs never resurrect credentials", async () => {
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";

    // 1. V1 error output cleans up pendingWaitContext.
    const mock = makeMockClient("");
    const plugin = await AgentelegraphPlugin({
      client: mock.client,
      directory: "/work/agentelegraph",
    });

    await plugin["tool.execute.before"](
      { tool: "agentelegraph_wait", sessionID: "oc-pwc-err", callID: "c-err-1" },
      { args: { session_id: "ghost-peer", mode: "on-demand" } },
    );
    await plugin["tool.execute.after"](
      { tool: "agentelegraph_wait", sessionID: "oc-pwc-err", callID: "c-err-1" },
      { error: new Error("tool failed") },
    );
    // Replaying after with the same callID must not find stale pendingWaitContext.
    await plugin["tool.execute.after"](
      { tool: "agentelegraph_wait", sessionID: "oc-pwc-err", callID: "c-err-1" },
      { output: JSON.stringify({ messages: [], session_secret: "sec-late" }) },
    );
    const errStatePath = resolveStateFilePath("oc-pwc-err");
    assert.ok(errStatePath);
    assert.throws(() => statSync(errStatePath));

    // 2. session.deleted clears pendingWaitContext for the deleted session.
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_wait", sessionID: "oc-pwc-del", callID: "c-del-1" },
      { args: { session_id: "deleted-peer", mode: "on-demand" } },
    );
    await plugin.event({
      event: { type: "session.deleted", properties: { info: { id: "oc-pwc-del" } } },
    });
    await plugin["tool.execute.after"](
      { tool: "agentelegraph_wait", sessionID: "oc-pwc-del", callID: "c-del-1" },
      { output: JSON.stringify({ messages: [], session_secret: "sec-resurrect" }) },
    );
    const delStatePath = resolveStateFilePath("oc-pwc-del");
    assert.ok(delStatePath);
    assert.throws(() => statSync(delStatePath));

    // 3. V2 aborted status also clears pendingWaitContext.
    let beforeCb: ((ev: OpenCodeV2ToolBeforeEvent) => Promise<void> | void) | undefined;
    let afterCb: ((ev: OpenCodeV2ToolAfterEvent) => Promise<void> | void) | undefined;
    const cleanup = await AgentelegraphV2Plugin.setup({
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
        hook(name: string, cb: unknown) {
          if (name === "execute.before") {
            beforeCb = cb as (ev: OpenCodeV2ToolBeforeEvent) => Promise<void> | void;
          } else if (name === "execute.after") {
            afterCb = cb as (ev: OpenCodeV2ToolAfterEvent) => Promise<void> | void;
          }
        },
      },
    });
    await beforeCb!({
      tool: "agentelegraph_wait",
      input: { session_id: "v2-aborted-peer", mode: "on-demand" },
      sessionID: "oc-v2-abort",
      id: "call-v2-abort",
    });
    await afterCb!({
      tool: "agentelegraph_wait",
      input: {},
      status: "aborted",
      sessionID: "oc-v2-abort",
      id: "call-v2-abort",
    });
    await afterCb!({
      tool: "agentelegraph_wait",
      input: {},
      status: "completed",
      result: JSON.stringify({ messages: [], session_secret: "sec-v2-late" }),
      sessionID: "oc-v2-abort",
      id: "call-v2-abort",
    });
    const v2AbortPath = resolveStateFilePath("oc-v2-abort");
    assert.ok(v2AbortPath);
    assert.throws(() => statSync(v2AbortPath));
    cleanup?.();
  });

  it("restores persisted 0o600 credentials across opencode --continue, preserves cached mode on register, caches wait session_secret, and prevents cross-session secret leakage", async () => {
    process.env.AGENTELEGRAPH_LAUNCH_MODE = "listen";
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";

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

    const sendAfterRotate = {
      args: { to_session: "peer-b", body: "hi" } as Record<string, unknown>,
    };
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
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";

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
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";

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

    const mockAuto = makeMockClient("New session - 2026-04-01T12:00:00.000Z");
    const pluginAuto = await AgentelegraphPlugin({
      client: mockAuto.client,
      directory: "/work/agentelegraph",
    });
    await pluginAuto.event({
      event: {
        type: "session.created",
        properties: {
          info: { id: "oc-auto", title: "New session - 2026-04-01T12:00:00.000Z" },
        },
      },
    });
    assert.deepEqual(registeredIds, ["oc-named"]);
    assert.deepEqual(mockAuto.updatedTitles, ["oc-named"]);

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
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";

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

    const missingOutput = { args: {} as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_register", sessionID: "  oc-conv-42  ", callID: "call-reg-1" },
      missingOutput,
    );
    assert.equal(missingOutput.args.conversation_id, "oc-conv-42");
    assert.equal(missingOutput.args.session_id, "oc-peer");
    assert.equal(missingOutput.args.vendor, "opencode");
    assert.deepEqual(missingOutput.args.metadata, { tmux_pane: "%5" });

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

    const explicitOutput = {
      args: { conversation_id: "explicit-conv-99" } as Record<string, unknown>,
    };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_register", sessionID: "oc-conv-42", callID: "call-reg-3" },
      explicitOutput,
    );
    assert.equal(explicitOutput.args.conversation_id, "explicit-conv-99");

    const emptySessionOutput = { args: {} as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_register", sessionID: "   ", callID: "call-reg-4" },
      emptySessionOutput,
    );
    assert.equal(emptySessionOutput.args.conversation_id, undefined);
  });

  it("does not overwrite cached session_secret when a cross-session wait response includes session_secret", async () => {
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";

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
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";

    assert.equal(AgentelegraphDefaultPlugin, AgentelegraphV2Plugin);
    assert.equal(AgentelegraphDefaultPlugin.id, "agentelegraph");
    assert.match(PLUGIN_VERSION, /^\d+\.\d+\.\d+(?:[-+].+)?$/);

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

    const queuedEvents: PluginEvent[] = [{ type: "session.created", sessionID: "oc-v2-1" }];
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

    const originalBashInput = { command: "ls -la" };
    const bashEvent: OpenCodeV2ToolBeforeEvent = {
      tool: "bash",
      input: originalBashInput,
      sessionID: "oc-v2-1",
      id: "call-bash-1",
    };
    await beforeCallback(bashEvent);
    assert.strictEqual(bashEvent.input, originalBashInput);

    const sendEvent: OpenCodeV2ToolBeforeEvent = {
      tool: "agentelegraph_send",
      input: { to_session: "peer-a", body: "hello" },
      sessionID: "oc-v2-1",
      id: "call-v2-send",
    };
    await beforeCallback(sendEvent);
    assert.equal(sendEvent.input.from_session, "oc-v2-worker");
    assert.equal(sendEvent.input.session_secret, "sec-v2-123");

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

    assert.equal(typeof cleanup, "function");
    cleanup?.();
    assert.equal(streamClosed, true);
    assert.deepEqual(promptCalls, []);
  });

  it("prevents post-teardown listener leaks when cleanup runs while V2 pre-registration is in flight", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-v2-listen-teardown";
    process.env.AGENTELEGRAPH_LAUNCH_MODE = "listen";
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";

    let fetchStartedResolve: (() => void) | undefined;
    const fetchStarted = new Promise<void>((resolve) => {
      fetchStartedResolve = resolve;
    });
    let releaseRegister: (() => void) | undefined;
    const registerGate = new Promise<void>((resolve) => {
      releaseRegister = resolve;
    });

    let waitCalls = 0;
    globalThis.fetch = (async (input: string | URL | Request) => {
      const url =
        typeof input === "string"
          ? input
          : input instanceof URL
            ? input.toString()
            : input.url;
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
      waitCalls += 1;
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
    assert.equal(waitCalls, 0, "listener must not start after plugin teardown");
  });

  it("aborts in-flight pre-registration on session.deleted without saving credentials or spawning an orphaned listener", async () => {
    process.env.AGENTELEGRAPH_URL = "http://127.0.0.1:7337/mcp";
    process.env.AGENTELEGRAPH_LAUNCH_NAME = "oc-del-race";
    process.env.AGENTELEGRAPH_LAUNCH_MODE = "listen";
    process.env.AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE = "false";

    // Case 1: slow fetch ignores signal and resolves 200 OK after session.deleted fired.
    let fetchStartedResolve: (() => void) | undefined;
    const fetchStarted = new Promise<void>((resolve) => {
      fetchStartedResolve = resolve;
    });
    let releaseRegister: (() => void) | undefined;
    const registerGate = new Promise<void>((resolve) => {
      releaseRegister = resolve;
    });

    let signalWasAborted = false;
    let waitCalls = 0;
    globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
      const url =
        typeof input === "string"
          ? input
          : input instanceof URL
            ? input.toString()
            : input.url;
      if (url.endsWith("/sessions/register")) {
        init?.signal?.addEventListener(
          "abort",
          () => {
            signalWasAborted = true;
          },
          { once: true },
        );
        fetchStartedResolve?.();
        await registerGate;
        return new Response(
          JSON.stringify({
            session: { session_id: "oc-del-race" },
            session_secret: "sec-race-orphan",
            mode: "listen",
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }
      if (url.endsWith("/messages/wait")) {
        waitCalls += 1;
      }
      return new Response("unexpected", { status: 500 });
    }) as typeof fetch;

    const mock = makeMockClient("");
    const plugin = await AgentelegraphPlugin(
      { client: mock.client, directory: "/work/agentelegraph" },
      FAST_TEST_OPTIONS,
    );

    const preRegPromise = plugin.event({
      event: { type: "session.created", properties: { info: { id: "oc-del-race-1" } } },
    });
    await fetchStarted;

    // Delete session while POST /sessions/register is still in flight.
    await plugin.event({
      event: { type: "session.deleted", properties: { info: { id: "oc-del-race-1" } } },
    });
    assert.equal(signalWasAborted, true, "expected session.deleted to abort in-flight register signal");

    // Release the slow response and verify nothing is persisted or started.
    releaseRegister?.();
    await preRegPromise;
    await new Promise((resolve) => setTimeout(resolve, 25));

    assert.equal(waitCalls, 0, "orphaned background listener must not start after session.deleted");
    const stateFile = resolveStateFilePath("oc-del-race-1");
    assert.ok(stateFile);
    assert.throws(() => statSync(stateFile), "deleted session must not persist credentials");
    assert.deepEqual(mock.updatedTitles, []);
    assert.equal(mock.toasts.length, 0);

    const sendOut = { args: { to_session: "peer-x", body: "check" } as Record<string, unknown> };
    await plugin["tool.execute.before"](
      { tool: "agentelegraph_send", sessionID: "oc-del-race-1", callID: "call-after-del-race" },
      sendOut,
    );
    assert.equal(sendOut.args.session_secret, undefined);
  });
});
