import type { components } from "../lib/api-generated";

export type StatusResponse = components["schemas"]["StatusResponse"];
export type OpenRouterCredits = components["schemas"]["OpenRouterCreditsResponse"];

export interface ProcessStats {
  rss_bytes: number;
  /** Total system RAM in bytes. `0` on unsupported platforms; render the
   * RAM tile as `rss / total * 100%` when this is non-zero. */
  system_ram_total_bytes: number;
  /** Average CPU% across logical cores (0..100 * num_cpus). `null` on the
   * first sample after boot (no baseline) or on unsupported platforms. */
  cpu_percent: number | null;
  num_cpus: number;
}

export interface HealthSnapshot {
  pid: number;
  updated_at: string;
  uptime_seconds: number;
  components: Record<string, ComponentHealth>;
}

export interface ComponentHealth {
  status: string;
  updated_at: string;
  last_ok: string | null;
  last_error: string | null;
  restart_count: number;
}

export type OptionDomain =
  | "channel_refs"
  | "peer_targets"
  | "peer_groups"
  | "agent_aliases"
  | "tool_names"
  | "memory_categories";

export interface ToolSpec {
  name: string;
  description: string;
  parameters: any;
  output?: any;
  param_domains?: Record<string, OptionDomain>;
}

export interface CronDeliveryConfig {
  mode: string;
  channel?: string | null;
  to?: string | null;
  best_effort?: boolean;
}

export type CronSchedule =
  | { kind: "cron"; expr: string; tz?: string | null }
  | { kind: "at"; at: string }
  | { kind: "every"; every_ms: number };

export interface CronJob {
  id: string;
  name: string | null;
  expression: string;
  command: string;
  prompt: string | null;
  job_type: string;
  schedule: CronSchedule;
  enabled: boolean;
  delivery: CronDeliveryConfig;
  delete_after_run: boolean;
  uses_memory: boolean;
  session_target: string | null;
  model: string | null;
  allowed_tools: string[] | null;
  source: string | null;
  agent_alias: string;
  created_at: string;
  next_run: string;
  last_run: string | null;
  last_status: string | null;
  last_output: string | null;
}

export interface CronRun {
  id: number;
  job_id: string;
  started_at: string;
  finished_at: string;
  status: string;
  output: string | null;
  duration_ms: number | null;
}

export interface Integration {
  name: string;
  description: string;
  /** Stable enum-variant key (e.g. `"ToolsAutomation"`); use for grouping and
   *  filtering, not display. */
  category: string;
  /** Human-readable display label derived by the API from the category enum. */
  category_label: string;
  status: "Available" | "Active";
  /** Canonical ChannelsConfig map key (or model-provider family key) for
   *  entries backed by a schema config slot. It can differ from a runtime
   *  channel kind when multiple backends share one config map. Route config
   *  deep links on this, never on a slug of `name`; `null` when the entry has
   *  no config section. */
  key: string | null;
}

export interface DiagResult {
  severity: "ok" | "warn" | "error";
  category: string;
  message: string;
}

export interface MemoryEntry {
  id: string;
  key: string;
  content: string;
  category: string;
  timestamp: string;
  session_id: string | null;
  score: number | null;
  /** Alias of the agent this entry was captured for (HashMap key in
   * `config.agents`). Populated by SQL-backed memory stores when the
   * agent is known at write time; `null` for older entries or backends
   * without per-agent attribution. */
  agent_alias: string | null;
}

/** The spending limits `GET /api/cost` reports as `budget`: the config the
 * budget check reads. A limit is `null` when there is none to draw a bar
 * against. */
export interface CostBudget {
  tracking: boolean;
  daily_limit_usd: number | null;
  monthly_limit_usd: number | null;
  warn_at_percent: number;
}

export interface CostSummary {
  session_cost_usd: number;
  daily_cost_usd: number;
  monthly_cost_usd: number;
  total_tokens: number;
  request_count: number;
  by_model: Record<string, ModelStats>;
  /** Per-agent rollup. Empty when `[cost].track_per_agent = false` or
   * when no records carry an agent_alias. */
  by_agent: Record<string, AgentCostStats>;
}

export interface ModelStats {
  model: string;
  cost_usd: number;
  total_tokens: number;
  input_tokens: number;
  output_tokens: number;
  cached_input_tokens: number;
  request_count: number;
}

export interface AgentCostStats {
  agent_alias: string;
  cost_usd: number;
  total_tokens: number;
  input_tokens: number;
  output_tokens: number;
  cached_input_tokens: number;
  request_count: number;
}

export interface CliTool {
  name: string;
  path: string;
  version: string | null;
  category: string;
}

export interface Session {
  /** Display form: `gw_` stripped for gateway sessions, full composite for
   * channel-driven sessions. */
  session_id: string;
  /** Full DB key. Use this when calling DELETE / messages / abort
   * endpoints — `session_id` is for display only. */
  session_key: string;
  created_at: string;
  last_activity: string;
  message_count: number;
  name?: string;
  /** Alias of the agent that owned this session. `null` for legacy rows
   * with no attribution at all (channel_id null too). */
  agent_alias: string | null;
  /** Owning channel as `<type>.<alias>` for channel-driven sessions
   * (Discord, Matrix, …). `null` for gateway WebSocket sessions. */
  channel_id: string | null;
}

export type ChannelReadinessState = 'ready' | 'missing' | 'unknown';

export interface ChannelReadiness {
  enabled: ChannelReadinessState;
  bound_to_agent: ChannelReadinessState;
  authenticated: ChannelReadinessState;
  listening: ChannelReadinessState;
  requirements: string[];
  notes: string[];
}

export interface ChannelDetail {
  /** Composite `<type>.<alias>` identifier. */
  name: string;
  /** Channel type as the schema emits it (kebab; e.g. `"discord"`). */
  type: string;
  /** Per-alias HashMap key (e.g. `"loneliness"`). */
  alias: string;
  /** Agent whose `channels` list contains `<type>.<alias>`, or `null`
   * when the block is orphaned. */
  owning_agent: string | null;
  enabled: boolean;
  /** `false` when this build was compiled without the channel type. */
  compiled: boolean;
  /** For a compiled, enabled, bound channel, `unknown` when authentication or
   * listening readiness is unknown and neither is missing; `not_compiled` when
   * `compiled` is false. */
  status: "active" | "inactive" | "error" | "unknown" | "not_compiled";
  message_count: number;
  last_message_at: string | null;
  /** `unavailable` when `compiled` is false. */
  health: "healthy" | "degraded" | "down" | "unavailable";
  /** Per-alias readiness breakdown (present when the gateway computes it). */
  readiness?: ChannelReadiness;
}

export interface SSEEvent {
  type: string;
  timestamp?: string;
  [key: string]: any;
}

export interface WsMessage {
  type:
    | "message"
    | "chunk"
    | "chunk_reset"
    | "thinking"
    | "tool_call"
    | "tool_call_delta"
    | "tool_result"
    | "usage"
    | "done"
    | "error"
    | "session_start"
    | "connected"
    | "cron_result"
    | "approval_request"
    | "question_request"
    | "history_trimmed"
    | "context_usage"
    | "agent_start"
    | "safeguard_fallback"
    | "output_truncated"
    | "aborted"
    | "shaken";
  content?: string;
  full_response?: string;
  name?: string;
  args?: any;
  output?: string;
  id?: string;
  // `tool_call_delta` (server → client): the next slice of the raw argument
  // JSON of the call at `index` in the step being written. Display-only.
  index?: number;
  delta?: string;
  message?: string;
  code?: string;
  session_id?: string;
  resumed?: boolean;
  message_count?: number;
  /** Reasoning-effort levels the serving model offers (`session_start`,
   *  `done`); `rejected`: the endpoint refused the effort of the ended turn. */
  reasoning?: { key?: string; levels?: string[]; rejected?: boolean };
  timestamp?: string;
  job_id?: string;
  success?: boolean;
  // History-trim token accounting (server → client). Absent on message-limit
  // trims and on older daemons; clients fall back to the count-only notice.
  token_budget?: number;
  tokens_before?: number;
  tokens_after?: number;
  tokens_before_source?: string;
  tokens_after_source?: string;
  // The retained request cannot fit the configured budget (protected newest
  // turn plus schemas) even after trimming. History MAY have been trimmed on
  // the way to that floor, so this flag — not `dropped_messages === 0` — is
  // the authoritative "unsatisfiable" signal. Absent for ordinary trims and
  // older daemons.
  unsatisfiable_floor?: boolean;
  // `shaken` (answer to `/shake`): tool messages dropped from the live
  // history; `tokens_before`/`tokens_after` carry the local estimate.
  removed?: number;
  // Supervised-mode tool approval (server → client).
  request_id?: string;
  tool?: string;
  arguments_summary?: string;
  // Agent question (server → client, `question_request`): `ask_user` / `poll`.
  // `timeout_secs` is null on a question whose deadline the gateway does not
  // know (scoped chat).
  timeout_secs?: number | null;
  question?: string;
  choices?: string[];
  multi_select?: boolean;
  free_text?: boolean;
  dropped_messages?: number;
  dropped_turns?: number;
  kept_turns?: number;
  reason?: string;
  // Safety-safeguard fallback notice (server → client), present only on
  // "safeguard_fallback" frames. Display-only: the gateway sends just the
  // model names and which layer switched (`server`/`client`) — never the
  // classifier category or refusal explanation.
  requested_model?: string;
  served_model?: string;
  fallback_kind?: "server" | "client" | "client_server";
  // Context window info (present on "done" frames). See #7311.
  // `max_context_tokens` is the TRIM BUDGET: the token count at which a trim
  // engages, and the size the trim drives the retained history down to.
  // `model_context_window` is the model's own capacity, before the
  // `[context].request_token_ceiling` clamp.
  // `effective_context_window` is the EFFECTIVE context window
  // (`model_window.min(request_token_ceiling)`) — the meter denominator.
  max_context_tokens?: number;
  model_context_window?: number | null;
  effective_context_window?: number | null;
  input_tokens?: number;
  /** Provenance of `input_tokens` on `context_usage` frames: `provider` when
   * the provider reported it, `estimate` for the pre-dispatch assembled size,
   * `calibrated` when a provider sample has corrected the local estimator.
   * Absent on older daemons. */
  input_tokens_source?: string;
  // Also on "output_truncated" frames, where it is JSON null when the
  // provider reported no usage for the cut reply.
  output_tokens?: number;
  // Emitted as JSON null when the accepted call reports no usage (stale
  // route protection); consumers must branch on null, not undefined.
  //
  // This is the size of the context the turn ENDED with, not necessarily the
  // size the provider last measured: when a trim lands after the final call,
  // the gateway publishes the trim's post-trim estimate here instead, because
  // the measured request no longer exists. A call accepted after the trim
  // replaces it with a real measurement again.
  last_input_tokens?: number | null;
  /** Prompt-cache hits for the step/turn. A *subset* of `input_tokens`, never
   * additive — the rate is `cached ÷ input`. Absent when the provider is
   * silent, which makes any rate a lower bound. Present on `usage`, `done` and
   * `aborted` frames. */
  cached_input_tokens?: number | null;
  /** LLM calls in the finished turn. Present on `done` and `aborted` only, and
   * used to reconcile a turn the page observed only partly. */
  steps?: number | null;
  /** Stored turn number of the finished turn. Present on `done`, `aborted`
   * and turn `error` frames when the gateway persisted the turn. */
  turn?: number;
  /** Stored rows of the finished turn, in store order: `{id, kind,
   * tool_call_id?}`. Present with `turn` when the gateway persisted the turn. */
  row_ids?: TurnRowId[];
  // Turn boundary (broadcast, session-scoped). See the composer plan.
  model_provider?: string;
  model?: string;
}

export type ApprovalDecision = "approve" | "deny" | "always";

export interface PendingApproval {
  requestId: string;
  toolName: string;
  argumentsSummary: string;
  timeoutSecs: number;
  /** Wall-clock millis when the request arrived; used to compute remaining time. */
  receivedAt: number;
}

export interface PendingQuestion {
  requestId: string;
  question: string;
  choices: string[];
  multiSelect: boolean;
  freeText: boolean;
  /** null: the gateway does not know the deadline (scoped chat). */
  timeoutSecs: number | null;
  receivedAt: number;
  /** Socket generation that delivered it; the question dies with that socket. */
  socketVersion: number;
}

export type SessionRowKind =
  | "user"
  | "assistant"
  | "runtime"
  | "step"
  | "tool_call"
  | "tool_result";

/** One stored row of a turn, as the terminal frame's `row_ids` lists it. */
export interface TurnRowId {
  id: number;
  kind: SessionRowKind;
  tool_call_id?: string;
}

/** Row from GET /api/sessions/{id}/messages (a page of whole turns). */
export interface SessionMessageRow {
  id: number;
  /** Dense per-session turn number from 1; 0 on backends without turns. */
  turn: number;
  kind: SessionRowKind;
  role: string;
  /** null only on tool_result rows in a page: the output is fetched on demand. */
  content: string | null;
  content_bytes: number;
  tool_name: string | null;
  tool_call_id: string | null;
  /** RFC 3339 timestamp recorded when the row was persisted. `null` for
   * backends that don't stamp per-row timestamps (JSONL / in-memory). */
  created_at: string | null;
}

export interface SessionMessagesResponse {
  session_id: string;
  messages: SessionMessageRow[];
  session_persistence: boolean;
}

/** GET /api/sessions/{id}/messages/{message_id}: one row, content included. */
export interface SessionMessageResponse {
  session_id: string;
  message: SessionMessageRow;
}

export type MessageSearchSort = "relevance" | "newest" | "oldest" | "size";
export type MessageSearchKind = "chat" | "tool";
export type MessageSearchMatch = "exact" | "approximate";

/** One hit from GET /api/messages/search. */
export interface MessageSearchHit {
  id: number;
  session_key: string;
  session_id: string;
  kind: SessionRowKind;
  role: string;
  tool_name: string | null;
  turn: number;
  created_at: string;
  /** ~120 chars around the hit; matched terms wrapped in <b>…</b>. */
  snippet: string;
  /** Identical messages folded into this hit. */
  duplicates: number;
}

export interface MessageSearchResponse {
  messages: MessageSearchHit[];
  match: MessageSearchMatch;
  has_more: boolean;
  session_persistence: boolean;
}

/** `GET /api/sessions/{id}/state`. The gateway records `running` when a turn
 * starts and moves to `idle` (or `error`) only after it has stored that turn's
 * transcript. Answers 404 when session persistence is disabled. */
export interface SessionStateResponse {
  session_id: string;
  state: string;
  turn_id?: string;
  turn_started_at?: string;
}

export interface TuiEntry {
  tui_id: string;
  connected_at: string;
  peer_label: string;
  transport: string;
}
