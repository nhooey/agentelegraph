export const PLUGIN_VERSION = "0.7.0";

export interface ToolExecuteBeforeInput {
  tool: string;
  sessionID: string;
  callID: string;
}

export interface ToolExecuteBeforeOutput {
  args: Record<string, unknown>;
}

export interface ToolExecuteAfterInput {
  tool: string;
  sessionID: string;
  callID: string;
}

export interface ToolExecuteAfterOutput {
  title?: string;
  output?: unknown;
  metadata?: unknown;
  error?: unknown;
}

export interface PluginEvent {
  type?: string;
  sessionID?: string;
  title?: string;
  properties?: {
    sessionID?: string;
    info?: { id?: string; title?: string };
  };
}

export interface OpenCodeV2ToolBeforeEvent {
  tool: string;
  input: Record<string, unknown>;
  sessionID: string;
  id: string;
}

export interface OpenCodeV2ToolAfterEvent {
  tool: string;
  input: Record<string, unknown>;
  status?: string;
  result?: unknown;
  error?: unknown;
  sessionID: string;
  id: string;
}

export interface OpenCodeV2SessionDomain {
  get(params: {
    sessionID: string;
  }): Promise<OpenCodeSession | { data?: OpenCodeSession } | undefined>;
  update(params: { sessionID: string; title?: string }): Promise<unknown>;
  prompt?(params: { sessionID: string; text: string }): Promise<unknown>;
  synthetic?(params: { sessionID: string; text: string }): Promise<unknown>;
}

export interface OpenCodeV2ToolDomain {
  hook(
    name: "execute.before",
    callback: (event: OpenCodeV2ToolBeforeEvent) => Promise<void> | void,
  ): Promise<unknown> | unknown;
  hook(
    name: "execute.after",
    callback: (event: OpenCodeV2ToolAfterEvent) => Promise<void> | void,
  ): Promise<unknown> | unknown;
}

export interface OpenCodeV2EventDomain {
  subscribe(options?: {
    types?: readonly string[];
  }): AsyncIterable<PluginEvent> | Promise<AsyncIterable<PluginEvent>>;
}

export interface OpenCodeV2PluginContext {
  readonly location?: { readonly directory?: string };
  readonly session: OpenCodeV2SessionDomain;
  readonly tool: OpenCodeV2ToolDomain;
  readonly event?: OpenCodeV2EventDomain;
  readonly tui?: OpenCodeTuiClient;
}

export interface OpenCodeV2PluginDefinition {
  readonly id: string;
  setup(
    ctx: OpenCodeV2PluginContext,
    options?: PluginRuntimeOptions,
  ): Promise<(() => void) | void>;
}

export interface OpenCodeSession {
  id: string;
  title?: string;
}

export interface OpenCodeTuiClient {
  showToast?(params: {
    body: {
      title?: string;
      message: string;
      variant?: "info" | "success" | "warning" | "error";
    };
  }): Promise<unknown>;
}

export interface OpenCodeClient {
  session: {
    get(params: { path: { id: string } }): Promise<{ data?: OpenCodeSession }>;
    update(params: {
      path: { id: string };
      body: { title: string };
    }): Promise<unknown>;
    promptAsync?(params: {
      path: { id: string };
      body: { parts: Array<{ type: "text"; text: string }> };
    }): Promise<unknown>;
  };
  tui?: OpenCodeTuiClient;
}

export interface PluginContext {
  client: OpenCodeClient;
  directory?: string;
}

export type RegisterMode = "listen" | "on-demand" | "send-only";
export type BrokerToolKind = "register" | "wait" | "send" | "revoke" | "ack" | "query";
export type ProgrammaticRenderPolicy = "auto" | "always" | "never";
export type MultiplexerFallback = "osc2" | "none";

export interface PluginConfig {
  readonly server: {
    readonly host: string;
    readonly port: string;
    readonly mcpPath: string;
  };
  readonly display: {
    readonly programmaticRender: ProgrammaticRenderPolicy;
  };
  readonly multiplexer: {
    readonly syncTitle: boolean;
    readonly fallback: MultiplexerFallback;
  };
}

export interface PluginRuntimeOptions {
  readonly pollTimeoutSeconds?: number;
  readonly waitFetchTimeoutMs?: number;
  readonly fastFetchTimeoutMs?: number;
  readonly initialRetryDelayMs?: number;
  readonly maxRetryDelayMs?: number;
  readonly ttyPath?: string;
}

export interface InboundMessage {
  id: number;
  from_session: string;
  thread_id?: string | null;
  body?: string;
  metadata?: Record<string, string>;
}

export interface PendingOutboundSummary {
  message_id: number;
  to_session: string;
  thread_id?: string | null;
  age_seconds: number;
  recipient_status: string;
  unread_alert_in_seconds?: number | null;
}

export interface CallerAwareness {
  pending_outbound: PendingOutboundSummary[];
  pending_outbound_total: number;
  pending_inbound_count: number;
}

export interface CachedRegistration {
  session_id: string;
  session_secret: string;
  mode: RegisterMode;
}

export interface WaitEnvelope {
  messages: InboundMessage[];
  rendered?: string;
  echo_rendered?: boolean;
  timed_out?: boolean;
  cancelled?: boolean;
  broker_restarting?: boolean;
  session_id?: string;
  session_secret?: string;
  caller_awareness?: CallerAwareness;
}

export interface PlannedMuxCommand {
  readonly program: string;
  readonly args: readonly string[];
}

export type TitleSyncPlan =
  | { readonly kind: "commands"; readonly commands: PlannedMuxCommand[] }
  | { readonly kind: "osc2"; readonly sequence: string };

export interface PendingWaitContext {
  openCodeSessionId: string;
  sessionId?: string;
  mode: RegisterMode;
  createdAtMs: number;
}

export interface PluginRuntime {
  readonly client: OpenCodeClient;
  readonly directory?: string;
  readonly options: Required<PluginRuntimeOptions>;
  readonly registrations: Map<string, CachedRegistration>;
  readonly activeListeners: Map<string, AbortController>;
  readonly inFlightPreRegistrations: Map<string, Promise<void>>;
  readonly preRegisterControllers: Map<string, AbortController>;
  readonly pendingWaitContext: Map<string, PendingWaitContext>;
  getCachedRegistration(openCodeSessionId: string): CachedRegistration | undefined;
  saveRegistration(openCodeSessionId: string, reg: CachedRegistration): void;
  showRegistrationToast(
    reg: CachedRegistration,
    awareness?: CallerAwareness,
    echoRendered?: boolean,
  ): Promise<void>;
  showInboundToast(envelope: WaitEnvelope): Promise<void>;
  startListener(openCodeSessionId: string, reg: CachedRegistration): void;
  stopListener(openCodeSessionId: string): void;
  recordPendingWait(
    callId: string,
    ctx: Omit<PendingWaitContext, "createdAtMs">,
  ): void;
}

export const DEFAULT_BROKER_URL = "http://127.0.0.1:7337/mcp";
export const DEFAULT_SYSTEM_CONFIG_PATH = "/etc/agentelegraph/config.yaml";
export const PRE_REGISTER_TIMEOUT_MS = 2_000;
export const CANCEL_WAITERS_TIMEOUT_MS = 5_000;
export const MUX_COMMAND_TIMEOUT_MS = 500;
export const LISTENER_POLL_TIMEOUT_SECONDS = 60;
export const LISTENER_WAIT_FETCH_GRACE_MS = 15_000;
export const LISTENER_INITIAL_RETRY_DELAY_MS = 500;
export const LISTENER_MAX_RETRY_DELAY_MS = 15_000;
export const MAX_SESSION_METADATA_VALUE_BYTES = 512;
export const MAX_SESSION_METADATA_ENTRIES = 32;
export const MAX_SANITIZED_STEM_PREFIX_LEN = 128;
export const MAX_PENDING_WAIT_CONTEXT = 64;
export const PENDING_WAIT_CONTEXT_TTL_MS = 3_600_000;
export const OUTBOUND_AWARENESS_MAX_ITEMS = 3;

export const BROKER_SYSTEM_SESSION_ID = "_broker";
export const ALERT_META_KIND_KEY = "agentelegraph.kind";
export const ALERT_KIND_UNREAD_TIMEOUT = "unread_timeout_alert";
export const ALERT_KIND_ACK_TIMEOUT = "ack_timeout_alert";
export const DEFAULT_UNREAD_ALERT_PREFIX = "⏳ ❯";

export const BROKER_TOOL_IDENTITY_FIELD: Readonly<Record<BrokerToolKind, string>> = {
  register: "session_id",
  wait: "session_id",
  ack: "session_id",
  send: "from_session",
  revoke: "from_session",
  query: "caller_session",
};

export const BROKER_TOOL_KINDS: readonly BrokerToolKind[] = [
  "register",
  "wait",
  "send",
  "revoke",
  "ack",
  "query",
];

export const MUX_PANE_METADATA_ENV_MAP: ReadonlyArray<readonly [string, string]> = [
  ["TMUX_PANE", "tmux_pane"],
];
