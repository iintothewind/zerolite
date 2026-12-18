import { createContext, useContext, useEffect, useRef, useState, useCallback, useMemo } from 'react';
import type {
  ApprovalDecision,
  PendingApproval,
  PendingQuestion,
  SessionMessageResponse,
  SessionMessagesResponse,
  TurnRowId,
  SessionStateResponse,
  WsMessage,
} from '@/types/api';
import {
  WS_CLOSE_ACCESS_LOST,
  WS_CLOSE_CONVERSATION_CLOSED,
  WS_CLOSE_CONVERSATION_LIMIT,
  WS_CLOSE_SESSION_ENDED,
  WebSocketClient,
} from '@/lib/ws';
import { getActiveSessionId, newSessionId, setActiveSessionId } from '@/lib/chatSessions';
import { getOidcSession } from '@/lib/auth';
import { navAccessFor } from '@/lib/navAccess';
import { generateUUID } from '@/lib/uuid';
import { t } from '@/lib/i18n';
import {
  ApiError,
  HttpError,
  getProp,
  putProp,
  resolveAliasSource,
  listProps,
  getStatus,
  getSessionMessages,
  getSessionMessage,
  getSessionState,
  abortSession,
  deleteSession,
  deleteSessionTurn,
  renameSession,
} from '@/lib/api';
import { primeModelProviderCatalog, modelProviderDisplayName } from '@/lib/modelProviders';
import { resolveAvailableModels } from './modelPicker.logic';
import { contextMeterStep, type ContextInputSource } from './contextMeter.logic';
import {
  INITIAL_EFFORT_STATE,
  chooseEffort,
  parseReasoningInfo,
  publishReasoning,
  type EffortLevel,
} from '@/lib/effort.logic';
import { buildHistoryTrimmedNotice } from './historyTrimNotices.logic';
import { formatOutputTruncatedNotice } from '@/lib/outputTruncatedNotice';
import { isPendingCall, type ToolCall } from '@/lib/toolCall';
import {
  dropExpiredQuestions,
  dropQuestion,
  dropSocketQuestions,
  enqueueQuestion,
  nextQuestionExpiry,
  questionFromFrame,
} from '@/lib/pendingQuestions.logic';
import { emptyLiveTurn, type LiveTurn, type TurnSegments } from '@/lib/turnSegments';
import {
  reducePreviews,
  type PreviewFrame,
  type ToolCallPreview,
} from '@/lib/toolCallPreview.logic';
import { firstRowIdOfKind, lastRowIdOfKind, stampToolRowIds } from '@/lib/messageMeta.logic';
import { resolveToolResultIndex } from '@/lib/toolCardMatch';
import {
  errorEndsTurn,
  initialTurnStreamState,
  reduceTurnFrame,
  streamedText,
  type TurnStreamFrame,
  type TurnStreamState,
} from '@/contexts/turnStream.logic';
import { uncommittedLocalTail } from '@/contexts/chatHydration.logic';
import { dropTurn, turnMembership } from '@/lib/messageFlow.logic';
import {
  applyDone,
  applyUsage,
  displayStats,
  emptyTokenStats,
  turnStarted,
  type LiveStats,
  type TokenStats,
} from '@/lib/sessionStats.logic';
import { TokenRateMeter, estimateTokens } from '@/lib/tokenRate';
import {
  loadChatHistory,
  mapServerMessagesToPersisted,
  persistedToUiMessages,
  removeChatHistory,
  saveChatHistory,
  uiMessagesToPersisted,
} from '@/lib/chatHistoryStorage';

export interface ChatMessage {
  id: string;
  role: 'user' | 'agent';
  content: string;
  thinking?: string;
  markdown?: boolean;
  toolCall?: ToolCall;
  timestamp: Date;
  /** True for messages composed locally in the web UI (verbatim user input).
   *  Such content never carries a server prefix, so the bubble must NOT run
   *  the server-prefix stripping on it — otherwise a user message
   *  that happens to start with a bracketed datetime would be clipped. Only
   *  server-sourced messages (live stream + hydrated history) can be prefixed. */
  local?: boolean;
  /**
   * Locally-generated info/system message produced by web slash-command
   * handlers (`/help`, `/model`, unknown-command notices). Excluded from
   * persistence so command output does not pollute localStorage and reappear
   * as fake assistant replies on reload. See #7137.
   */
  ephemeral?: boolean;
  /** User-visible lifecycle notice, rendered distinctly from agent output. */
  notice?: boolean;
  /**
   * The turn's step trajectory, attached when the turn ends (answer, abort,
   * error, or tool-only). Built from the WebSocket stream and deliberately not
   * persisted (see `docs/reports/webui-message-flow-plan.md`): it is dropped by
   * `uiMessagesToPersisted`, so a reloaded turn's group is derived from its
   * bubbles instead.
   */
  segments?: TurnSegments;
  /** Server turn number: set on hydrated rows and stamped from the terminal
   *  frame of a turn finished on this page. Undefined while unknown. */
  turn?: number;
  /** Stored row id (`sessions.id`), shown as `#id`. Set on hydrated rows
   *  and from the terminal frame's `row_ids`; absent while unknown. */
  serverId?: number;
}

/**
 * Keep the newest `keptTurns` user-led exchanges — a user bubble starts a turn,
 * which is how the runtime counts `kept_turns`. Contract: `TurnEvent::HistoryTrimmed`
 * (`crates/zeroclaw-api/src/agent.rs`).
 */
export function purgeUiMessagesToKeptUserTurns(
  messages: ChatMessage[],
  keptTurns: number,
): ChatMessage[] {
  if (keptTurns <= 0 || messages.length === 0) {
    return messages;
  }
  const userIndexes: number[] = [];
  for (let i = 0; i < messages.length; i++) {
    if (messages[i]?.role === 'user') {
      userIndexes.push(i);
    }
  }
  if (userIndexes.length <= keptTurns) {
    return messages;
  }
  const start = userIndexes[userIndexes.length - keptTurns];
  if (start === undefined) {
    return messages;
  }
  return messages.slice(start);
}

export interface AgentContextValue {
  messages: ChatMessage[];
  sendMessage: (content: string) => void;
  /** Ready to send; a per-socket conversation first waits for `session_start`. */
  connected: boolean;
  /** The gateway refused this conversation at the account's conversation limit;
   * the socket stays closed until `retryConnection`. */
  conversationLimited: boolean;
  retryConnection: () => void;
  /** Each socket is a conversation of its own (see `conversationPerSocket`):
   * no history to load, no conversation list, nothing to resume. */
  conversationPerSocket: boolean;
  /** No conversation is open: the next message starts one on a new socket. */
  startsConversationOnSend: boolean;
  /** A message whose socket closed before its conversation started, so it
   * never left the page: the composer takes it back (`takeUnsentMessage`). */
  unsentMessage: string | null;
  takeUnsentMessage: () => void;
  error: string | null;
  typing: boolean;
  currentModel: string | null;
  availableModels: string[];
  switchModel: (model: string) => Promise<void>;
  modelLoading: boolean;
  /** Re-fetch model list from server. Useful after user edits config externally. */
  refreshModels: () => void;
  deleteMessage: (id: string) => void;
  /** Delete the whole committed turn `messageId` belongs to, here and in the
   *  gateway transcript. No-op for an in-flight or unnumbered turn. */
  deleteTurn: (messageId: string) => Promise<void>;
  clearAllMessages: () => void;
  /** Conversation currently on screen for this agent (issue #7543). */
  sessionId: string;
  /**
   * True once the active conversation's transcript has loaded. Sending before
   * this would race the hydration fetch, whose all-or-nothing mutation fence
   * then drops the fetched history entirely — so the composer waits on it.
   */
  hydrated: boolean;
  /**
   * Whether the gateway stores conversations; null before the first answer.
   * False means only the live socket holds context, so there is nothing to
   * switch back to and session management is withheld.
   */
  sessionPersistence: boolean | null;
  /** Conversations another pane is showing; not selectable or deletable here. */
  reservedSessionIds: readonly string[];
  /** Begin an additional conversation without discarding the current one. */
  startNewSession: () => boolean;
  /** Resume a stored conversation; its transcript is rehydrated. */
  goToSession: (sessionId: string) => boolean;
  /** Delete a stored conversation, moving off it when it is the active one. */
  removeSession: (sessionId: string) => Promise<void>;
  /** Persist the operator's explicit conversation name. */
  renameConversation: (sessionId: string, name: string) => Promise<void>;
  /**
   * Append a locally-generated info/system message to the transcript without
   * sending anything to the gateway. Used by web slash-command handlers
   * (`/help`, `/model`, unknown-command notices) to surface feedback inline.
   * See #7137.
   */
  addLocalMessage: (content: string) => void;
  abortSession: () => Promise<void>;
  /**
   * Pending supervised-mode tool-approval prompt, or null. Populated when the
   * gateway emits an `approval_request` frame; cleared once the user responds
   * or a fresh `approval_request` arrives. See #6522.
   */
  pendingApproval: PendingApproval | null;
  respondToApproval: (decision: ApprovalDecision) => void;
  /**
   * Agent questions (`ask_user`, `poll`) waiting for an answer, oldest first;
   * the chat shows the first. Populated from `question_request` frames.
   */
  pendingQuestions: PendingQuestion[];
  /** Answer (`answers`) or dismiss (`null`) a pending question. */
  respondToQuestion: (requestId: string, answers: string[] | null) => void;
  /**
   * `/shake`: ask the gateway to drop the tool rounds from the live history
   * before the next send. `busy` while a reply streams, `offline` without an
   * open socket; the `shaken` answer arrives as a local notice.
   */
  shakeHistory: () => 'sent' | 'busy' | 'offline';
  // Context window tracking (from "done" WS frames). See #7311 and
  // docs/design/context-management.md.
  /** The effective context window: the meter denominator. */
  contextEffectiveWindow: number | null;
  /** The trim budget: where proactive trimming engages, and what it retains to. */
  contextTrimBudgetTokens: number | null;
  contextInputTokens: number | null;
  /** Provenance of `contextInputTokens` — the label the ring panel shows.
   * `calibrated` means the number is a provider measurement anchored on the
   * unchanged prefix plus a local estimate for the unbilled tail. */
  contextInputSource: ContextInputSource;
  /** Reasoning-effort levels the serving model offers; empty hides the picker. */
  effortLevels: EffortLevel[];
  /** The effort the next message is sent with. `auto` (the default) sends
   *  none; the choice is not persisted and resets when the model changes. */
  effort: EffortLevel;
  setEffort: (level: EffortLevel) => void;
  /** Composer stats snapshot. Canonical rule: `docs/design/webui.md`,
   *  "Composer stats semantics". */
  liveStats: LiveStats;
  /** The turn in flight: its closed steps and the step still being written.
   *  Empty between turns, and the transcript renders it as the live trajectory
   *  group plus the answer still arriving. */
  liveTurn: LiveTurn;
  /** Tool calls whose arguments the model is still writing (or has just
   *  finished writing), shown until their `tool_call` card takes over.
   *  Display-only; see `lib/toolCallPreview.logic`. */
  toolPreviews: ToolCallPreview[];
  /** The server holds turns older than the oldest one on screen. */
  hasEarlierTurns: boolean;
  /** A `loadEarlierTurns` request is in flight. */
  loadingEarlier: boolean;
  /** Prepend the next page of older turns. */
  loadEarlierTurns: () => Promise<void>;
  /** Fetch the stored output of the given transcript rows into their cards. */
  loadToolOutputs: (messageIds: readonly number[]) => Promise<void>;
}

const AgentContext = createContext<AgentContextValue | null>(null);

export function useAgent() {
  const ctx = useContext(AgentContext);
  if (!ctx) throw new Error('useAgent must be used within AgentProvider');
  return ctx;
}

const MODEL_SWITCH_TIMEOUT_MS = 10_000;

function friendlyAgentError(message?: string): string {
  const raw = message?.trim() || t('agent.unknown_error');
  const localConnectFailure = raw.match(
    /model_provider=(\w+)\s+model=([^\s]+).*?url \((https?:\/\/[^)]+)\).*?(?:Connection refused|tcp connect error)/i,
  );
  if (localConnectFailure) {
    const provider = localConnectFailure[1] ?? '';
    const model = localConnectFailure[2] ?? 'the selected model';
    const url = localConnectFailure[3] ?? 'the configured endpoint';
    const displayProvider = modelProviderDisplayName(provider);
    return `${displayProvider} is unreachable at ${url}. Start the local provider service, confirm it serves ${model}, then try again.`;
  }
  return raw;
}

/**
 * Whether this browser may keep and show its own copy of transcripts. An
 * account without the operator dashboard chats through the core, which keeps
 * its conversations only while its sign-in lasts and shows them to it alone:
 * a local copy would outlive them, and another account on this browser could
 * read it. The server is that account's only history.
 */
function keepsLocalTranscripts(): boolean {
  return navAccessFor(getOidcSession()).operatorPages && !conversationPerSocket();
}

/**
 * Whether each chat socket is one conversation. A signed-in session whose chat
 * goes through the core (every account without the operator dashboard) gets a
 * new, empty conversation from each socket, and it ends when the socket
 * closes: the core keeps nothing this page can load, list or reopen.
 */
function conversationPerSocket(): boolean {
  const session = getOidcSession();
  return session !== null
    && (session.features.core_sessions === true || !navAccessFor(session).operatorPages);
}

export interface AgentProviderProps {
  /** Configured agent alias this provider is bound to. The WebSocket
   * connection, session ID, and chat history are all scoped to this alias. */
  agentAlias: string;
  /**
   * Conversation to open. Omit to resume the alias's last one. The workspace
   * passes it per pane so the same agent can be open twice on two different
   * conversations, which the per-alias pointer alone cannot express.
   */
  initialSessionId?: string;
  /**
   * Conversations already claimed by other panes. Those must not be opened or
   * deleted from here: two sockets on one gateway session produce two Agents
   * whose histories diverge, and abort/clear address a session by id, so the
   * panes would cancel and wipe each other's turns.
   */
  reservedSessionIds?: readonly string[];
  /** Called when this pane moves to another conversation, so the owner can
   * remember where the pane is. */
  onSessionChange?: (sessionId: string) => void;
  children: React.ReactNode;
  /** Narrow session boundary used by the headless lifecycle regression suite. */
  sessionRuntime?: AgentSessionRuntime;
}

export interface SessionSocket {
  onMessage: ((msg: WsMessage) => void) | null;
  onOpen: (() => void) | null;
  onClose: ((ev: CloseEvent) => void) | null;
  onError: ((ev: Event) => void) | null;
  connect(): void;
  disconnect(): void;
  readonly connected: boolean;
  sendMessage(content: string, effort?: string): void;
  sendApprovalResponse(requestId: string, decision: ApprovalDecision): void;
  sendQuestionResponse(requestId: string, answers: string[] | null): void;
  sendShake(): boolean;
}

export interface AgentSessionRuntime {
  createSocket(options: {
    agentAlias: string;
    sessionId: string;
    autoReconnect?: boolean;
  }): SessionSocket;
  getMessages(
    sessionId: string,
    options?: { beforeTurn?: number; turns?: number },
  ): Promise<SessionMessagesResponse>;
  getMessage(sessionId: string, messageId: number): Promise<SessionMessageResponse>;
  /** Whether the session's turn is still running on the gateway. */
  getState(sessionId: string, signal?: AbortSignal): Promise<SessionStateResponse>;
  delete(sessionId: string): Promise<{ deleted: boolean }>;
  deleteTurn(sessionId: string, turn: number): Promise<{ deleted: boolean }>;
  rename(sessionId: string, name: string): Promise<{ session_id: string; name: string }>;
  mintId(): string;
}

const defaultSessionRuntime: AgentSessionRuntime = {
  createSocket: (options) => new WebSocketClient(options),
  getMessages: getSessionMessages,
  getMessage: getSessionMessage,
  getState: getSessionState,
  delete: deleteSession,
  deleteTurn: deleteSessionTurn,
  rename: renameSession,
  mintId: newSessionId,
};

/** Turns one transcript page holds, on hydration and per "load earlier". */
const HISTORY_PAGE_TURNS = 20;

/** How often a page that shows a turn running on the gateway, but not on its
 * own socket, asks whether that turn has ended. */
export const DETACHED_TURN_POLL_MS = 2_000;

/** How long one such check may take. A check without an answer by then reads
 * as "not running", like a failed one, so a stuck request cannot keep the page
 * waiting on it. */
export const STATE_CHECK_TIMEOUT_MS = 10_000;

/** Resolves after `ms`, or as soon as `signal` aborts. */
function delay(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal.aborted) {
      resolve();
      return;
    }
    const done = () => {
      clearTimeout(timer);
      signal.removeEventListener('abort', done);
      resolve();
    };
    const timer = setTimeout(done, ms);
    signal.addEventListener('abort', done, { once: true });
  });
}

/** Shared empty array so panes with no siblings keep a stable context value. */
const NO_RESERVED_SESSIONS: readonly string[] = [];

export function AgentProvider({
  agentAlias,
  initialSessionId,
  reservedSessionIds,
  onSessionChange,
  children,
  sessionRuntime = defaultSessionRuntime,
}: AgentProviderProps) {
  // The conversation this provider is showing. State, not a ref: switching it
  // is what re-runs hydration and rebuilds the socket, which is how one agent
  // serves several independent conversations (issue #7543).
  const [sessionId, setSessionId] = useState(
    () => initialSessionId ?? getActiveSessionId(agentAlias),
  );
  const [messages, setMessages] = useState<ChatMessage[]>(() => {
    if (!keepsLocalTranscripts()) return [];
    const persisted = loadChatHistory(sessionId);
    return persisted.length > 0 ? persistedToUiMessages(persisted) : [];
  });
  const [hydratedTranscript, setHydratedTranscript] = useState<{
    sessionId: string;
    version: number;
  } | null>(null);
  // Whether the gateway stores transcripts, as reported by the hydration fetch.
  // Null until the first answer. When false there is no server-side record of a
  // conversation, so switching away from one strands it — the picker uses this
  // to withhold the controls that would do that.
  const [sessionPersistence, setSessionPersistence] = useState<boolean | null>(null);
  // Transcript paging: the hydration loads the newest turns, `loadEarlierTurns`
  // prepends older ones. `earlierExhausted` is set when a page came back empty.
  const [earlierExhausted, setEarlierExhausted] = useState(false);
  const [loadingEarlier, setLoadingEarlier] = useState(false);
  const [connected, setConnected] = useState(false);
  const [conversationLimited, setConversationLimited] = useState(false);
  // Fixed for the provider's life: a re-auth as another account reloads.
  const [perSocket] = useState(conversationPerSocket);
  // With one conversation per socket, none is open until a message starts
  // one, and each start opens a new socket (this counter re-runs the socket
  // effect). Until then the socket effect opens nothing.
  const [startsConversationOnSend, setStartsConversationOnSend] = useState(perSocket);
  const [socketGeneration, setSocketGeneration] = useState(0);
  // The gateway's id for the open conversation (from `session_start`): what
  // the stop button aborts. The page's own `sessionId` names nothing there.
  const conversationIdRef = useRef<string | null>(null);
  // A message that starts a conversation, shown at once and sent once the
  // conversation exists, so a refusal at the limit can't lose it.
  const pendingSendRef = useRef<string | null>(null);
  const [unsentMessage, setUnsentMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [typing, setTyping] = useState(false);
  const [currentModel, setCurrentModel] = useState<string | null>(null);
  const [availableModels, setAvailableModels] = useState<string[]>([]);
  const [modelLoading, setModelLoading] = useState(false);
  const [modelInfoVersion, setModelInfoVersion] = useState(0);
  // Bumped to reload the transcript after a socket that closed mid-turn opens
  // again: the turn may have finished on the server while no socket listened.
  const [transcriptVersion, setTranscriptVersion] = useState(0);
  // A switch or reload makes the old transcript unavailable in the same
  // render. The composer and storage mirror must wait for the new load.
  const hydrated = hydratedTranscript?.sessionId === sessionId
    && hydratedTranscript.version === transcriptVersion;
  const resyncOnOpenRef = useRef(false);
  // Set while the page shows a turn that runs on the gateway but streams to
  // no socket of this page (its socket closed mid-turn, or the page loaded
  // while it ran). Aborting it ends the watch without a reload: the next
  // hydration, a conversation switch or clear, a model switch, unmount and
  // the close of the socket do that (the reopen reloads and asks again).
  const detachedTurnWatchRef = useRef<AbortController | null>(null);
  // The turn the current watch shows, so Stop can tell which turn the gateway
  // disowned. Set only while `detachedTurnWatchRef` holds the same watch.
  const watchedTurnRef = useRef<{ watch: AbortController; sid: string; turnId: string } | null>(null);
  // The watched turn Stop got `no_active_response` for. The gateway also says
  // that in the moment between a turn's end and its `idle` write, so this is
  // only a suspicion until two checks that both started after the refusal
  // still read the same turn running. Only the in-process route can refuse
  // here: the core's abort, which also says it for a turn it will not stop,
  // serves scoped accounts only, and their pages are `perSocket` and never
  // watch a turn.
  const stopRefusedRef = useRef<
    { watch: AbortController; turnId: string; confirmations: number } | null
  >(null);
  // Turns whose stored state still read `running` after the gateway said it
  // was not running them (a state write that failed): per conversation, that
  // turn id. A later load does not lock the composer on that turn again; a
  // turn with another id still does. Dropped once the conversation reads
  // anything else.
  const disownedTurnsRef = useRef(new Map<string, string>());
  // Set while a hydration may still start such a watch: from its first state
  // check until it has loaded the transcript. A clear or model switch in that
  // window aborts it, so a late `running` answer cannot start a watch the
  // page no longer wants. Kept apart from `detachedTurnWatchRef` because a
  // conversation switch leaves only a watched turn running.
  const pendingTurnCheckRef = useRef<AbortController | null>(null);
  // What the current reload's first state check has said: `pending` until it
  // answers. During a conversation's first turn the gateway has stored
  // nothing yet, so a `session_start` reporting no stored messages means the
  // conversation started over only when no turn is running there.
  const reloadTurnCheckRef = useRef<
    { watch: AbortController; state: 'pending' | 'running' | 'idle' } | null
  >(null);
  // Set from a reopen until its reload has started that check: a
  // `session_start` can arrive before the reload has begun.
  const reloadDueRef = useRef(false);
  // Conversation whose started-over notice waits for the reload to settle.
  // A `session_start` reporting no stored messages while the reload's state
  // check is out, or while a failed load waits for its retry, defers the
  // decision; that load applies it once the gateway's answer is known.
  const pendingStartedOverRef = useRef<string | null>(null);
  // The last definite answer on whether the gateway stores transcripts.
  // `sessionPersistence` is null again while each reload is in flight, and a
  // `session_start` arriving then still needs to know.
  const serverKeepsTranscriptsRef = useRef<boolean | null>(null);
  // `session_start` frames seen, so a transcript request can tell whether a
  // socket opened its conversation while the request was out.
  const sessionStartsRef = useRef(0);
  // Conversation whose transcript failed to load; its next `session_start`
  // loads it again.
  const hydrationFailedRef = useRef<string | null>(null);
  const [pendingApproval, setPendingApproval] = useState<PendingApproval | null>(null);
  const [pendingQuestions, setPendingQuestions] = useState<PendingQuestion[]>([]);
  // Context window tracking (from "done" WS frames). See #7311.
  const [contextEffectiveWindow, setContextEffectiveWindow] = useState<number | null>(null);
  const [contextTrimBudgetTokens, setContextTrimBudgetTokens] = useState<number | null>(null);
  const [contextInputTokens, setContextInputTokens] = useState<number | null>(null);
  const [contextInputSource, setContextInputSource] = useState<ContextInputSource>(null);
  // Held in memory only: a reload starts every model at `auto`.
  const [effortState, setEffortState] = useState(INITIAL_EFFORT_STATE);
  const effortRef = useRef(effortState.effort);
  effortRef.current = effortState.effort;
  const setEffort = useCallback(
    (level: EffortLevel) => setEffortState((state) => chooseEffort(state, level)),
    [],
  );
  const [tokenStats, setTokenStats] = useState<TokenStats>(emptyTokenStats);
  const [tokenRateState, setTokenRateState] = useState<{ rate: number | null; rateMuted: boolean; rateBilled: boolean }>({
    rate: null,
    rateMuted: false,
    rateBilled: false,
  });
  const tokenRateRef = useRef<TokenRateMeter>(new TokenRateMeter(estimateTokens));
  // Mirrored from the turn-stream ref for the live trajectory view.
  const [liveTurn, setLiveTurn] = useState<LiveTurn>(emptyLiveTurn);
  const [toolPreviews, setToolPreviews] = useState<ToolCallPreview[]>([]);
  const foldPreviews = useCallback((frame: PreviewFrame) => {
    setToolPreviews((previews) => reducePreviews(previews, frame));
  }, []);
  const liveStats = useMemo(
    () => displayStats(messages, tokenStats, liveTurn, tokenRateState),
    [messages, tokenStats, liveTurn, tokenRateState],
  );

  const wsRef = useRef<WebSocketClient | null>(null);
  // Canonical per-turn stream state. Every production transition that mutates
  // it goes through reduceTurnFrame, which is exercised directly by the
  // frame-sequence regression suite.
  const turnStreamStateRef = useRef<TurnStreamState>(initialTurnStreamState());
  const pendingModelSwitchRef = useRef<string | null>(null);
  // A session navigation can open another socket while the config PUT is in
  // flight. Only an open that happens after the write committed proves the
  // live Agent was constructed with the requested model.
  const modelSwitchConfigCommittedRef = useRef(false);
  const modelSwitchSocketRef = useRef<SessionSocket | null>(null);
  const switchTimeoutRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const wsVersionRef = useRef(0);
  // Socket generation that delivered the live `approval_request`, or null.
  // A parked approval dies with the socket that carried it (the gateway
  // auto-denies the request_id when that socket closes), so only that socket's
  // close may clear the banner; a stale close must not wipe an approval a
  // newer socket owns. See the onClose handler in attachSocketCallbacks.
  const approvalSocketVersionRef = useRef<number | null>(null);
  const localMessageMutationVersionRef = useRef(0);
  // Server turns whose delete request is out, so a second click waits.
  const pendingTurnDeletesRef = useRef(new Set<number>());
  // Rebuild callbacks intentionally retain the dependency shape already on
  // master. These mirrors still make their async work use the latest session
  // and injected runtime after a conversation switch.
  const activeSessionIdRef = useRef(sessionId);
  const sessionPersistenceRef = useRef(sessionPersistence);
  const typingRef = useRef(typing);
  const sessionRuntimeRef = useRef(sessionRuntime);
  const messagesRef = useRef(messages);
  activeSessionIdRef.current = sessionId;
  sessionPersistenceRef.current = sessionPersistence;
  typingRef.current = typing;
  messagesRef.current = messages;
  sessionRuntimeRef.current = sessionRuntime;

  // The live throughput readout refreshes once per second while a turn streams.
  // `typing` is the turn's lifecycle flag, so `done`/`aborted`/reset stop the
  // ticker through their own `setTyping(false)`. Frames feed the meter and never
  // publish it; the 1Hz tick is the publisher. The meter's reading holds through
  // silence (prefill, tools, stalls), and returning the same state object when
  // nothing changed makes React skip the render.
  useEffect(() => {
    if (!typing) return;
    const tick = setInterval(() => {
      const reading = tokenRateRef.current.rate();
      const billed = tokenRateRef.current.billed;
      setTokenRateState((s) =>
        s.rate === reading && s.rateBilled === billed
          ? s
          : { rate: reading, rateMuted: s.rateMuted, rateBilled: billed },
      );
    }, 1000);
    return () => clearInterval(tick);
  }, [typing]);

  // Prime the model-provider catalog once so error formatting can resolve
  // display names from the backend registry rather than a local shadow list.
  useEffect(() => {
    void primeModelProviderCatalog();
  }, []);

  // The server holds nothing for this page's conversation, yet the transcript
  // shows messages: the server started it over (it was closed to make room for
  // another, or a restart ended it). Those messages are no longer its context,
  // so they must not look like it.
  const showStartedOver = useCallback(() => {
    localMessageMutationVersionRef.current += 1;
    setMessages([
      {
        id: generateUUID(),
        role: 'agent',
        content: t('agent.conversation_started_over'),
        timestamp: new Date(),
        ephemeral: true,
        notice: true,
      },
    ]);
    setContextInputTokens(null);
    setContextInputSource(null);
  }, []);

  // A `session_start` reporting no stored messages cannot tell, on its own,
  // between a conversation the gateway started over and its first turn still
  // running (nothing is stored until a turn ends). While the reload is
  // mid-flight its load makes that call; defer the decision here. Never
  // defer for a check that already saw a running turn: that conversation is
  // known to exist and its watch shows the turn.
  const deferStartedOverDecision = (
    sid: string | null,
    reloadDue = false,
  ): 'deferred' | 'running' | 'now' => {
    // A check that already confirmed a running turn: the conversation is
    // known to exist, its watch shows the turn. No notice.
    if (reloadTurnCheckRef.current?.state === 'running') return 'running';
    if (
      sid !== null
      && (
        reloadDue
        || reloadTurnCheckRef.current?.state === 'pending'
        || hydrationFailedRef.current === sid
      )
    ) {
      pendingStartedOverRef.current = sid;
      return 'deferred';
    }
    // No reload in flight: nothing will answer later, decide now.
    return 'now';
  };

  // Apply a deferred notice decision once the load has settled. Whether the
  // conversation exists is judged from what the load itself saw, so a stale
  // flag can never invent a notice. True means the notice was shown.
  const runStartedOverDecision = (
    sid: string | null,
    sawStore: boolean,
    sawMessages: boolean,
  ): boolean => {
    const fire = pendingStartedOverRef.current === sid;
    pendingStartedOverRef.current = null;
    if (
      fire
      && sid !== null
      && sid === activeSessionIdRef.current
      && sawStore
      && !sawMessages
      && !typingRef.current
      && messagesRef.current.some((m) => !m.ephemeral)
    ) {
      showStartedOver();
      return true;
    }
    return false;
  };

  // Hydrate chat from server (preferred) or localStorage fallback. Re-runs on
  // every session switch, which is what rehydrates the transcript of the
  // conversation the operator just selected.
  useEffect(() => {
    const sid = sessionId;
    const hydrationStartedAtMutationVersion = localMessageMutationVersionRef.current;
    const sessionStartsAtRequest = sessionStartsRef.current;
    let cancelled = false;
    // This conversation's browser copy, read before the mirror effect can
    // overwrite it: the mirror stays idle until this load finishes. Unlike
    // `messages`, which a session switch has just emptied, it still holds a
    // prompt the gateway has not committed yet.
    const browserCopy = persistedToUiMessages(loadChatHistory(sid));

    // Nothing to load: the conversation lives only as long as its socket.
    if (perSocket) {
      setSessionPersistence(false);
      setHydratedTranscript({ sessionId: sid, version: transcriptVersion });
      return;
    }

    // Session management is a capability, not an optimistic default. Every
    // hydration starts unknown and only an affirmative gateway response opens
    // the transition actions.
    setSessionPersistence(null);
    setHydratedTranscript(null);
    setEarlierExhausted(false);
    setLoadingEarlier(false);
    hydrationFailedRef.current = null;
    if (pendingStartedOverRef.current !== sid) pendingStartedOverRef.current = null;
    const watch = new AbortController();
    // Whether the gateway is still running this conversation's turn. Any
    // failure, including the 404 of a gateway without session persistence,
    // reads as no: the page then keeps its single transcript load. So does a
    // check without an answer by its deadline, or one the watch ends: each
    // check is cancelled and stops being awaited, whatever its request does.
    let runningTurnId = '';
    const turnStillRunning = async (): Promise<boolean> => {
      if (watch.signal.aborted) return false;
      // Only a check that starts after Stop's refusal may confirm it: one
      // already out may carry an answer the gateway gave before the turn ended.
      const refusedAtStart = stopRefusedRef.current;
      const check = new AbortController();
      const end = () => check.abort();
      const deadline = setTimeout(end, STATE_CHECK_TIMEOUT_MS);
      watch.signal.addEventListener('abort', end);
      try {
        const ended = new Promise<never>((_, reject) => {
          check.signal.addEventListener('abort', () => reject(new Error('state check ended')));
        });
        const res = await Promise.race([sessionRuntime.getState(sid, check.signal), ended]);
        const turnId = res.state === 'running' ? res.turn_id ?? '' : null;
        const disowned = disownedTurnsRef.current.get(sid);
        if (disowned !== undefined && disowned !== turnId) disownedTurnsRef.current.delete(sid);
        if (turnId === null) return false;
        if (disowned === turnId) return false;
        if (
          refusedAtStart
          && refusedAtStart === stopRefusedRef.current
          && refusedAtStart.watch === watch
        ) {
          if (refusedAtStart.turnId !== turnId) {
            // Another turn runs now: the refusal was about the one that ended.
            stopRefusedRef.current = null;
          } else if (++refusedAtStart.confirmations >= 2) {
            // Still `running`, twice, after the gateway said it runs no turn
            // here: the stored state is stale. End the watch like a finished turn.
            stopRefusedRef.current = null;
            disownedTurnsRef.current.set(sid, turnId);
            return false;
          }
        }
        runningTurnId = turnId;
        if (watchedTurnRef.current?.watch === watch) {
          watchedTurnRef.current = { watch, sid, turnId };
        }
        return true;
      } catch {
        return false;
      } finally {
        clearTimeout(deadline);
        watch.signal.removeEventListener('abort', end);
      }
    };

    (async () => {
      let watching = false;
      pendingTurnCheckRef.current = watch;
      reloadTurnCheckRef.current = { watch, state: 'pending' };
      reloadDueRef.current = false;
      try {
        // Ask before loading the transcript. The gateway stores a turn before
        // it leaves `running`, so a turn that ends after this answer is either
        // in the transcript or caught by the watch; asked afterwards, a turn
        // ending between the two reads would leave its answer unloaded.
        const runningBeforeLoad = await turnStillRunning();
        if (cancelled) return;
        reloadTurnCheckRef.current = { watch, state: runningBeforeLoad ? 'running' : 'idle' };
        // A running turn means the gateway still has the conversation: a
        // notice deferred before the check answered was about a live turn.
        if (runningBeforeLoad) pendingStartedOverRef.current = null;
        const res = await sessionRuntime.getMessages(sid, { turns: HISTORY_PAGE_TURNS });
        if (cancelled) return;
        serverKeepsTranscriptsRef.current = res.session_persistence;
        setSessionPersistence(res.session_persistence);
        if (res.session_persistence) {
          if (localMessageMutationVersionRef.current === hydrationStartedAtMutationVersion) {
            const snapshotUsers = res.messages
              .filter((row) => row.role === 'user')
              .map((row) => row.content ?? '');
            const hydrated = persistedToUiMessages(mapServerMessagesToPersisted(res.messages));
            // The gateway commits a turn's prompt only when the turn ends, so a
            // reload or a round trip to another conversation mid-turn fetches a
            // snapshot that predates the prompt this browser already showed.
            // Keep that uncommitted tail instead of replacing it.
            setMessages([...hydrated, ...uncommittedLocalTail(snapshotUsers, browserCopy)]);
          }
          // A turn running on the gateway may not be in this snapshot, and its
          // answer will not reach this page's socket. Show it as running before
          // the composer unlocks, instead of offering to send into it, unless
          // a clear or model switch has ended the watch since.
          if (runningBeforeLoad && !watch.signal.aborted && !typingRef.current) {
            watching = true;
            detachedTurnWatchRef.current = watch;
            watchedTurnRef.current = { watch, sid, turnId: runningTurnId };
            typingRef.current = true;
            setTyping(true);
          }
        } else if (!res.session_persistence) {
          setMessages((prev) => {
            if (prev.length > 0 || !keepsLocalTranscripts()) return prev;
            const ls = loadChatHistory(sid);
            return ls.length ? persistedToUiMessages(ls) : prev;
          });
        }
        // The notice a `session_start` deferred is judged here, from what
        // this load itself saw: a store still empty at the end of a check
        // that found no running turn means the gateway did start over; a
        // turn that ended during the check is stored by now and loads, no
        // notice.
        runStartedOverDecision(
          sid,
          res.session_persistence === true,
          res.messages.length > 0,
        );
      } catch {
        if (!cancelled) {
          hydrationFailedRef.current = sid;
          setSessionPersistence(null);
          setMessages((prev) => {
            if (prev.length > 0 || !keepsLocalTranscripts()) return prev;
            const ls = loadChatHistory(sid);
            return ls.length ? persistedToUiMessages(ls) : prev;
          });
          // A conversation the socket creates isn't on the server until the
          // socket opens it. If that happened while this request was out, the
          // refusal may predate it: ask again.
          if (sessionStartsRef.current !== sessionStartsAtRequest) {
            // That retry decides a notice deferred to this load.
            setTranscriptVersion((v) => v + 1);
          } else {
            // Nothing retries now, so nothing would decide: drop the deferred
            // notice rather than let a later load fire it without a fresh
            // `session_start`. The next `session_start` decides again.
            pendingStartedOverRef.current = null;
          }
        }
      } finally {
        if (pendingTurnCheckRef.current === watch) pendingTurnCheckRef.current = null;
        if (reloadTurnCheckRef.current?.watch === watch) reloadTurnCheckRef.current = null;
        if (!cancelled) setHydratedTranscript({ sessionId: sid, version: transcriptVersion });
      }

      if (!watching) return;
      // Ask until the turn leaves `running`. The watch ends without a reload
      // when it is aborted: by the next hydration, a conversation switch or
      // clear, unmount, or a close of the socket (whose reopen reloads).
      do {
        await delay(DETACHED_TURN_POLL_MS, watch.signal);
        // A check once the watch has ended answers no, without a request.
      } while (await turnStillRunning());
      // Aborted while the last check was out: whatever it said is not ours.
      if (watch.signal.aborted) return;
      // The gateway leaves `running` only after it has stored the turn, so
      // this load has the answer.
      detachedTurnWatchRef.current = null;
      typingRef.current = false;
      setTyping(false);
      setTranscriptVersion((v) => v + 1);
    })();

    return () => {
      cancelled = true;
      watch.abort();
      // Every path that re-runs this effect mid-watch has already ended the
      // watch; should one not have, its lock must not outlive it.
      if (detachedTurnWatchRef.current === watch) {
        detachedTurnWatchRef.current = null;
        typingRef.current = false;
        setTyping(false);
      }
      if (watchedTurnRef.current?.watch === watch) watchedTurnRef.current = null;
      if (stopRefusedRef.current?.watch === watch) stopRefusedRef.current = null;
    };
  }, [sessionId, sessionRuntime, transcriptVersion, perSocket, showStartedOver]);

  // Mirror transcript to localStorage (bounded); server remains source of truth when persistence is on
  useEffect(() => {
    if (!hydrated || !keepsLocalTranscripts()) return;
    saveChatHistory(sessionId, uiMessagesToPersisted(messages));
  }, [messages, hydrated, sessionId]);

  // Auto-clear a pending approval when its timeout elapses on the backend.
  // The gateway auto-denies after `timeout_secs`; without this effect the
  // banner would linger indefinitely if the user just walked away. Add a
  // small grace buffer so the user is not penalised for last-second clicks.
  useEffect(() => {
    if (!pendingApproval) return;
    const elapsed = Date.now() - pendingApproval.receivedAt;
    const remainingMs = pendingApproval.timeoutSecs * 1000 - elapsed + 500;
    if (remainingMs <= 0) {
      setPendingApproval(null);
      return;
    }
    const id = setTimeout(() => {
      setPendingApproval((current) =>
        current && current.requestId === pendingApproval.requestId ? null : current,
      );
    }, remainingMs);
    return () => clearTimeout(id);
  }, [pendingApproval]);

  // Drop a question card once its server-side deadline passes: the gateway
  // has already failed the question, so an answer would resolve nothing.
  useEffect(() => {
    const delay = nextQuestionExpiry(pendingQuestions, Date.now());
    if (delay === null) return;
    const id = setTimeout(() => {
      setPendingQuestions((queue) => dropExpiredQuestions(queue, Date.now()));
    }, delay);
    return () => clearTimeout(id);
  }, [pendingQuestions]);

  const foldTurnStream = useCallback((frame: TurnStreamFrame) => {
    const result = reduceTurnFrame(turnStreamStateRef.current, frame);
    turnStreamStateRef.current = result.state;
    // Mirror the trajectory out for the streaming view. A terminal frame hands
    // back fresh state, so this empties the live view exactly when the
    // committed message takes over.
    setLiveTurn({ steps: result.state.segments.steps, open: result.state.openStep });
    // The same boundaries end argument previews: `usage` completes the step's
    // arguments, a named `tool_call` hands its preview to the real card, and
    // every terminal or reset frame ends the turn.
    switch (frame.type) {
      case 'usage':
        foldPreviews({ type: 'settle' });
        break;
      case 'tool_call':
        if (frame.call) foldPreviews({ type: 'call', name: frame.call.name });
        break;
      case 'done':
      case 'message':
      case 'aborted':
      case 'error':
      case 'turn_start':
      case 'reset':
        foldPreviews({ type: 'clear' });
        break;
      default:
        break;
    }
    return result;
  }, [foldPreviews]);

  /** Append a finished turn in its committed layout: the answer bubble carrying
   *  the trajectory, or a trajectory carrier (empty content + segments) when the
   *  turn produced no answer. `turn` is the stored turn number from the
   *  terminal frame: it lands on the committed bubble and on the turn's user
   *  bubble, even when nothing else is committed. `rowIds` (the frame's
   *  `row_ids`) gives those bubbles and the trajectory's tool cards their
   *  stored row ids. */
  const commitTurn = useCallback(
    (
      bubble: { content: string; thinking?: string } | null,
      segments: TurnSegments,
      turn?: number,
      rowIds?: readonly TurnRowId[],
    ) => {
      // An empty group would show a header reading `0 次工具调用`.
      const trajectory = segments.steps.length > 0
        ? (rowIds ? stampToolRowIds(segments, rowIds) : segments)
        : undefined;
      const committed = bubble || trajectory;
      if (!committed && turn === undefined) return;
      const userServerId = rowIds ? firstRowIdOfKind(rowIds, 'user') : undefined;
      const answerServerId = bubble && rowIds ? lastRowIdOfKind(rowIds, 'assistant') : undefined;
      localMessageMutationVersionRef.current += 1;
      setMessages((prev) => {
        let next = prev;
        if (turn !== undefined) {
          let userIndex = -1;
          for (let i = prev.length - 1; i >= 0; i--) {
            if (prev[i]!.role === 'user' && prev[i]!.turn === undefined) {
              userIndex = i;
              break;
            }
          }
          if (userIndex !== -1) {
            next = [...prev];
            next[userIndex] = { ...prev[userIndex]!, turn, serverId: userServerId };
          }
        }
        if (!committed) return next;
        return [
          ...next,
          {
            id: generateUUID(),
            role: 'agent',
            content: bubble?.content ?? '',
            thinking: bubble?.thinking,
            markdown: true,
            timestamp: new Date(),
            segments: trajectory,
            turn,
            serverId: answerServerId,
          },
        ];
      });
    },
    [],
  );

  // Centralised WebSocket message handler — reused across initial connect and reconnects.
  const handleWsMessage = useCallback((msg: WsMessage) => {
    // One place folds the context meter: numerator, label and the serving
    // route's window/budget. Every frame that prices the request moves the ring
    // through this step, so the four paths cannot drift apart — and a mid-turn
    // model switch reaches `limit` / `trim budget` on the first post-switch
    // frame instead of waiting for `done`.
    const meterStep = contextMeterStep(msg);
    if (meterStep) {
      if (meterStep.used !== undefined) setContextInputTokens(meterStep.used);
      if (meterStep.source !== undefined) setContextInputSource(meterStep.source);
      if (meterStep.limits) {
        setContextEffectiveWindow(meterStep.limits.effectiveWindow);
        setContextTrimBudgetTokens(meterStep.limits.trimBudgetTokens);
      }
    }
    switch (msg.type) {
      case 'session_start': {
        if (perSocket) {
          conversationIdRef.current = msg.session_id ?? null;
          setConnected(true);
          const pending = pendingSendRef.current;
          if (pending !== null) {
            try {
              wsRef.current?.sendMessage(pending);
            } catch {
              // The socket started closing before this start was handled, so
              // the message never went out. It stays pending: the close that
              // follows gives it back to the composer, with its notice.
              break;
            }
            pendingSendRef.current = null;
            setTyping(true);
            foldTurnStream({ type: 'turn_start' });
          }
          break;
        }
        sessionStartsRef.current += 1;
        setEffortState((state) => publishReasoning(state, parseReasoningInfo(msg.reasoning)));
        // The server holds nothing for this socket's conversation, yet the
        // transcript shows messages: the server started it over (it was
        // closed to make room for another, or a restart ended it). Those
        // messages are no longer its context, so they must not look like it.
        if (
          serverKeepsTranscriptsRef.current === true
          && msg.message_count === 0
          && !typingRef.current
          && messagesRef.current.some((m) => !m.ephemeral)
        ) {
          // A reload whose state check is still out, or a failed load about
          // to retry, decides once the gateway's answer is known. A check
          // that already saw a running turn confirms the conversation.
          if (
            deferStartedOverDecision(activeSessionIdRef.current, reloadDueRef.current)
            === 'now'
          ) {
            showStartedOver();
          }
        }
        // A transcript that failed to load, typically because the
        // conversation didn't exist until this socket opened it, loads now.
        if (hydrationFailedRef.current === activeSessionIdRef.current) {
          setTranscriptVersion((v) => v + 1);
        }
        break;
      }

      case 'connected':
        break;

      case 'agent_start':
        // Turn boundary for token bookkeeping (`applyDone` reconciliation).
        // Displayed turns come from user bubbles in `messages`, not this frame.
        setTokenStats(turnStarted);
        tokenRateRef.current.reset();
        tokenRateRef.current.begin(Date.now());
        setTokenRateState({ rate: null, rateMuted: false, rateBilled: false });
        break;

      case 'usage':
        // One LLM call completed: its response is accepted, which is the
        // message-flow view's segment boundary. Folding here — rather than
        // letting the next `tool_call` close the step — is what keeps a
        // tool-free step from merging into the one after it, and what makes
        // several calls arriving together one step rather than several.
        foldTurnStream({ type: 'usage' });
        setTokenStats((s) => applyUsage(s, msg));
        tokenRateRef.current.end(msg.output_tokens, Date.now());
        setTokenRateState((s) => ({
          rate: tokenRateRef.current.rate(),
          rateMuted: s.rateMuted,
          rateBilled: tokenRateRef.current.billed,
        }));
        // (The meter moves through `meterUpdateFromFrame` above.)
        break;

      case 'context_usage':
        // Pre-dispatch assembled size, published once per turn. Deliberately
        // not folded as a step: the fold only listens to `usage`, because this
        // frame means "a request is about to go out", not "a call completed".
        break;

      case 'thinking':
        setTyping(true);
        foldTurnStream({ type: 'thinking', content: msg.content });
        // After a request's `usage` frame the meter ignores text until the next
        // request opens (`TokenRateMeter`): that text is post-hoc and billed.
        tokenRateRef.current.push(msg.content ?? '', Date.now());
        break;

      case 'chunk':
        setTyping(true);
        foldTurnStream({ type: 'chunk', content: msg.content });
        tokenRateRef.current.push(msg.content ?? '', Date.now());
        break;

      case 'tool_call_delta':
        // The model is writing a tool call's arguments. A preview card shows
        // them until the call's own `tool_call` frame arrives; the text also
        // feeds the token-rate meter, since it is output like any other.
        if (!msg.name || typeof msg.index !== 'number' || !msg.delta) break;
        setTyping(true);
        foldPreviews({ type: 'delta', index: msg.index, name: msg.name, delta: msg.delta });
        tokenRateRef.current.push(msg.delta, Date.now());
        break;

      case 'chunk_reset':
        // Server signals that the authoritative done message follows. The
        // trajectory keeps the text — it is the record, not the display — and
        // this frame has no emitter left (see `ws.rs`), so nothing else here.
        foldTurnStream({ type: 'chunk_reset' });
        break;

      case 'message':
      case 'done': {
        if (msg.type === 'done' && msg.reasoning) {
          const published = parseReasoningInfo(msg.reasoning);
          setEffortState((state) => publishReasoning(state, published));
        }
        const { completion: outcome, segments } = foldTurnStream({
          type: msg.type,
          full_response: msg.full_response,
          content: msg.content,
        });
        if (outcome?.kind === 'commit') {
          // `commit` includes reasoning-only turns: empty content but present
          // thinking, so the turn renders instead of vanishing silently.
          commitTurn({ content: outcome.content, thinking: outcome.thinking }, segments, msg.turn, msg.row_ids);
        } else if (outcome?.kind === 'skip') {
          // Ended on a tool call: no answer, the trajectory is the record.
          commitTurn(null, segments, msg.turn, msg.row_ids);
        } else if (outcome?.kind === 'diagnostic') {
          // Clean completion with nothing at all — surface a one-off notice so
          // the turn does not disappear. Mirrors zerocode's zc-turn-no-output
          // fallback (#8779). The turn number still lands on its user bubble.
          commitTurn(null, segments, msg.turn, msg.row_ids);
          localMessageMutationVersionRef.current += 1;
          setMessages((prev) => [
            ...prev,
            {
              id: generateUUID(),
              role: 'agent',
              content: t('agent.turn_no_output'),
              timestamp: new Date(),
              ephemeral: true,
            },
          ]);
        }
        // Extract context window info from "done" frame (sent by gateway).
        if (msg.type === 'done') {
          // Reconcile the finished turn against the gateway's own step count
          // and cache total: the client counts `usage` frames, the gateway
          // counts `Usage` events, and they diverge only when the page missed
          // part of the turn.
          setTokenStats((s) => applyDone(s, msg));
          // The route snapshot and the terminal size arrive through the two
          // folds above, which also keep a trim that landed after the final
          // call from being undone here.
        }
        tokenRateRef.current.end(undefined, Date.now());
        setTokenRateState({
          rate: tokenRateRef.current.rate(),
          rateMuted: true,
          rateBilled: tokenRateRef.current.billed,
        });
        setTyping(false);
        // A finished turn has no tool left waiting for an answer.
        setPendingQuestions([]);
        break;
      }

      case 'tool_call': {
        // Defense in depth (issue #7151): the chat WebSocket shares a broadcast
        // bus with observability telemetry, whose `tool_call` frames have a
        // different shape (`tool`/`duration_ms`/`success`) and carry no `name`.
        // Such a frame would otherwise produce a permanent "unknown" tool card
        // with a spinner that never resolves (no matching `tool_result`). The
        // backend already filters these out, but ignore them here too so a
        // malformed telemetry frame can never render a stuck card.
        if (!msg.name) {
          foldTurnStream({ type: 'tool_call', hasName: false });
          break;
        }
        const toolName = msg.name;
        const toolArgs = msg.args;
        const { state } = foldTurnStream({
          type: 'tool_call',
          hasName: true,
          // The same call, recorded in the turn's step trajectory as well as in
          // the message list. The step that made it was closed by its `usage`
          // frame, so this attaches to that step — several calls here is
          // parallel tool use, not several steps.
          call: { name: toolName, args: toolArgs, id: msg.id },
        });
        localMessageMutationVersionRef.current += 1;
        setMessages((prev) => {
          const argsKey = JSON.stringify(toolArgs ?? {});
          if (streamedText(state)) {
            const isDuplicate = prev.some(
              (m) => m.toolCall
                && isPendingCall(m.toolCall)
                && m.toolCall.name === toolName
                && JSON.stringify(m.toolCall.args ?? {}) === argsKey,
            );
            if (isDuplicate) return prev;
          }

          return [
            ...prev,
            {
              id: generateUUID(),
              role: 'agent' as const,
              content: `${t('agent.tool_call_prefix')} ${toolName}(${argsKey})`,
              toolCall: { name: toolName, args: toolArgs, id: msg.id },
              timestamp: new Date(),
            },
          ];
        });
        break;
      }

      case 'tool_result': {
        // Defense in depth (issue #7151): mirrors the `tool_call` guard
        // above. Observability `tool_result`-shaped telemetry would otherwise
        // overwrite the most recent pending tool card with an empty output.
        if (!msg.name) {
          break;
        }
        const toolName = msg.name;
        const resultId = msg.id;
        // Fill the matching call inside the step trajectory too, correlating by
        // `tool_call_id` for the same reason the card does: parallel calls can
        // complete out of order.
        foldTurnStream({ type: 'tool_result', id: resultId, output: msg.output ?? '' });
        // The loop sends the next request once the batch's results are in, so
        // its span opens here; the batch's last result wins. Without this, a
        // tool-only request streams no text, never opens a span, and its
        // `usage` frame bills nothing.
        tokenRateRef.current.begin(Date.now());
        localMessageMutationVersionRef.current += 1;
        setMessages((prev) => {
          // Correlate the result to its pending card by gateway tool_call_id so
          // out-of-order parallel results land on the right card; see
          // resolveToolResultIndex for the id-less fallback.
          const idx = resolveToolResultIndex(prev, resultId);
          if (idx !== -1) {
            const updated = [...prev];
            const existing = prev[idx]!;
            updated[idx] = {
              ...existing,
              toolCall: { ...existing.toolCall!, output: msg.output ?? '' },
            };
            return updated;
          }
          return [
            ...prev,
            {
              id: generateUUID(),
              role: 'agent' as const,
              content: `${t('agent.tool_result_prefix')} ${msg.output ?? ''}`,
              toolCall: { name: toolName, output: msg.output ?? '' },
              timestamp: new Date(),
            },
          ];
        });
        break;
      }

      case 'cron_result': {
        const cronOutput = msg.output ?? '';
        if (cronOutput) {
          localMessageMutationVersionRef.current += 1;
          setMessages((prev) => [
            ...prev,
            {
              id: generateUUID(),
              role: 'agent' as const,
              content: cronOutput,
              markdown: true,
              timestamp: new Date(msg.timestamp ?? Date.now()),
            },
          ]);
        }
        break;
      }

      case 'shaken': {
        // Answer to `/shake`. Contract: `shaken_ws_frame`
        // (`crates/zeroclaw-gateway/src/ws.rs`). Display-only, like the
        // command's other feedback.
        const removed = msg.removed ?? 0;
        const content = removed > 0
          ? t('agent.cmd_shaken')
            .replace('{removed}', String(removed))
            .replace('{before}', String(msg.tokens_before ?? '?'))
            .replace('{after}', String(msg.tokens_after ?? '?'))
          : t('agent.cmd_shake_nothing');
        localMessageMutationVersionRef.current += 1;
        setMessages((prev) => [
          ...prev,
          {
            id: generateUUID(),
            role: 'agent' as const,
            content,
            markdown: true,
            timestamp: new Date(),
            ephemeral: true,
          },
        ]);
        break;
      }

      case 'history_trimmed': {
        // Token-rich when the daemon sent `tokens_before`/`tokens_after`;
        // falls back to the count-only wording for older daemons and
        // message-limit trims. Rendering lives in `historyTrimNotices.logic.ts`
        // so the wording is unit-testable without a React harness.
        const content = buildHistoryTrimmedNotice(msg, t);
        const notice = {
          id: generateUUID(),
          role: 'agent' as const,
          content,
          timestamp: new Date(),
          ephemeral: true,
          notice: true,
        };
        // Cut locally instead of re-reading the store: a store read at this
        // point returns the pre-trim transcript, and rebuilding the list from
        // server rows drops the client-only `segments` that fold a committed
        // turn. Contract: `history_trimmed_ws_frame`
        // (`crates/zeroclaw-gateway/src/ws.rs`).
        // A trim is server-side state the browser's counters know nothing
        // about, so they must be zeroed here. This is the only reset that is
        // not free. See the composer plan §4.1.
        setTokenStats(emptyTokenStats);
        tokenRateRef.current.reset();
        setTokenRateState({ rate: null, rateMuted: false, rateBilled: false });
        localMessageMutationVersionRef.current += 1;
        const keptTurns = typeof msg.kept_turns === 'number' ? msg.kept_turns : 0;
        setMessages((prev) => {
          const withoutNotices = prev.filter((m) => !m.notice);
          const purged = purgeUiMessagesToKeptUserTurns(withoutNotices, keptTurns);
          return [...purged, notice];
        });
        break;
      }

      case 'output_truncated': {
        // Display-only, like `safeguard_fallback`: the provider stopped the
        // reply at its output limit. The partial reply stays as streamed;
        // this ephemeral bubble only says it is cut, and that this is not a
        // context trim. Never persisted.
        const content = formatOutputTruncatedNotice(msg, t);
        localMessageMutationVersionRef.current += 1;
        setMessages((prev) => [
          ...prev,
          {
            id: generateUUID(),
            role: 'agent' as const,
            content,
            timestamp: new Date(),
            ephemeral: true,
            notice: true,
          },
        ]);
        break;
      }

      case 'safeguard_fallback': {
        // Display-only safety-safeguard downgrade notice. Mirrors
        // `history_trimmed`: rendered as an ephemeral warning bubble that is
        // never persisted to localStorage or the backend transcript. Privacy:
        // the gateway sends only model names and which layer switched — no
        // classifier category or refusal explanation reaches the browser.
        const served = msg.served_model ?? '';
        const requested = msg.requested_model ?? '';
        if (!served || !requested) break;
        const key = msg.fallback_kind === 'server'
          ? 'agent.safeguard_fallback_server'
          : msg.fallback_kind === 'client_server'
            ? 'agent.safeguard_fallback_client_server'
            : 'agent.safeguard_fallback_client';
        const content = t(key)
          .replace('{requested}', requested)
          .replace('{served}', served);
        localMessageMutationVersionRef.current += 1;
        setMessages((prev) => [
          ...prev,
          {
            id: generateUUID(),
            role: 'agent' as const,
            content,
            timestamp: new Date(),
            ephemeral: true,
            notice: true,
          },
        ]);
        break;
      }

      case 'approval_request': {
        // Supervised-mode tool consent prompt. Backend parks on a oneshot
        // until we send `approval_response`; if the socket closes or the
        // timeout elapses, the backend auto-denies on its side.
        if (!msg.request_id) break;
        setPendingApproval({
          requestId: msg.request_id,
          toolName: msg.tool ?? 'unknown',
          argumentsSummary: msg.arguments_summary ?? '',
          timeoutSecs: msg.timeout_secs ?? 120,
          receivedAt: Date.now(),
        });
        break;
      }

      case 'question_request': {
        // Stale-socket frames never reach here, so the current socket
        // generation is the one that delivered this question.
        const question = questionFromFrame(msg, Date.now(), wsVersionRef.current);
        if (question) setPendingQuestions((queue) => enqueueQuestion(queue, question));
        break;
      }

      case 'aborted': {
        // Gateway sends this after a cancelled turn; the parked approval (if
        // any) is no longer valid because its request_id belongs to the old
        // turn. Clear so the banner does not linger across the abort.
        // `aborted` carries the same totals as `done`: a cancelled turn still
        // spent the steps and tokens it spent, so the stats row keeps them.
        setTokenStats((s) => applyDone(s, msg));
        tokenRateRef.current.end(undefined, Date.now());
        setTokenRateState({
          rate: tokenRateRef.current.rate(),
          rateMuted: true,
          rateBilled: tokenRateRef.current.billed,
        });
        const { completion, segments } = foldTurnStream({ type: 'aborted' });
        // Same marker the gateway persists, so a reload shows the same bubble.
        const marker = t('agent.turn_interrupted');
        commitTurn(
          completion?.kind === 'commit'
            ? {
                content: completion.content ? `${completion.content}\n\n${marker}` : marker,
                thinking: completion.thinking,
              }
            : { content: marker },
          segments,
          msg.turn,
          msg.row_ids,
        );
        setTyping(false);
        setPendingApproval(null);
        setPendingQuestions([]);
        break;
      }

      case 'error': {
        // The limit line says it, and its Retry sends the waiting message; a
        // chat bubble would say it twice.
        if (perSocket && msg.code === 'CONVERSATION_LIMIT') break;
        // The trajectory lands before the error bubble it explains.
        const { segments } = foldTurnStream({ type: 'error' });
        commitTurn(null, segments, msg.turn, msg.row_ids);
        const friendlyMessage = msg.code === 'TURN_RESULT_LOST'
          ? t('agent.turn_result_lost')
          : friendlyAgentError(msg.message);
        localMessageMutationVersionRef.current += 1;
        setMessages((prev) => [
          ...prev,
          {
            id: generateUUID(),
            role: 'agent',
            content: `${t('agent.error_prefix')} ${friendlyMessage}`,
            timestamp: new Date(),
          },
        ]);
        if (msg.code === 'AGENT_INIT_FAILED' || msg.code === 'AUTH_ERROR' || msg.code === 'PROVIDER_ERROR') {
          setError(`${t('agent.configuration_error')}: ${friendlyMessage}`);
        } else if (msg.code === 'INVALID_JSON' || msg.code === 'UNKNOWN_MESSAGE_TYPE' || msg.code === 'EMPTY_CONTENT') {
          setError(`${t('agent.message_error')}: ${msg.message}`);
        }
        // The refusal is shown above; the turn itself is still running.
        if (!errorEndsTurn(msg.code)) break;
        setTyping(false);
        setPendingApproval(null);
        setPendingQuestions([]);
        break;
      }
    }
  }, [foldTurnStream, foldPreviews, commitTurn, perSocket, showStartedOver]);

  // Wire up a WebSocketClient instance with version-guarded callbacks.
  const attachSocketCallbacks = useCallback((ws: SessionSocket) => {
    const version = ++wsVersionRef.current;

    ws.onOpen = () => {
      if (version !== wsVersionRef.current) return;
      // The transport alone cannot send ahead of a queued first message.
      setConnected(!perSocket);
      setConversationLimited(false);
      setError(null);
      if (resyncOnOpenRef.current) {
        resyncOnOpenRef.current = false;
        reloadDueRef.current = true;
        setTranscriptVersion((v) => v + 1);
      }

      // If we just reconnected after a committed model switch, apply the
      // pending model now. A session socket can open while the config write is
      // still pending; that socket was constructed from the old config and
      // must not settle the switch.
      if (
        pendingModelSwitchRef.current
        && modelSwitchConfigCommittedRef.current
        && modelSwitchSocketRef.current === ws
      ) {
        if (switchTimeoutRef.current) {
          clearTimeout(switchTimeoutRef.current);
          switchTimeoutRef.current = null;
        }
        setCurrentModel(pendingModelSwitchRef.current);
        setModelInfoVersion((v) => v + 1);
        pendingModelSwitchRef.current = null;
        modelSwitchConfigCommittedRef.current = false;
        modelSwitchSocketRef.current = null;
        setModelLoading(false);
      }
    };

    ws.onClose = (ev: CloseEvent) => {
      // A parked approval belongs to the socket that delivered it: the gateway
      // auto-denies that request_id when its socket closes, so the banner must
      // not survive this close even when the socket is already stale. But
      // ownership, not staleness, decides. A session switch disconnects the
      // outgoing socket without detaching this callback, so after A -> B the
      // browser can deliver A's close once B is current and holds its own
      // approval; A owns nothing live any more and must leave B's banner alone.
      if (approvalSocketVersionRef.current === version) {
        approvalSocketVersionRef.current = null;
        setPendingApproval(null);
      }
      // Questions die with the socket that delivered them, stale or not: the
      // gateway fails them when that socket closes.
      setPendingQuestions((queue) => dropSocketQuestions(queue, version));
      if (version !== wsVersionRef.current) return;
      setConnected(false);

      // Closed in the middle of a turn (the session ended, the gateway
      // reloaded, the network dropped). The turn can still finish on the
      // server, but not on this socket: stop showing it as running, and
      // reload the transcript once a socket opens again.
      if (typingRef.current) {
        setTyping(false);
        foldTurnStream({ type: 'reset' });
        // A turn this page was watching on the gateway: the reopen below
        // reloads and asks again.
        detachedTurnWatchRef.current?.abort();
        detachedTurnWatchRef.current = null;
        // A socket that is one conversation reopens onto a new one: there is
        // nothing to catch up on.
        if (!perSocket) resyncOnOpenRef.current = true;
      }

      if (
        pendingModelSwitchRef.current
        && modelSwitchConfigCommittedRef.current
        && modelSwitchSocketRef.current === ws
      ) {
        // We intentionally closed the old socket; non-normal codes mean the reconnect failed.
        if (ev.code !== 1000 && ev.code !== 1001) {
          setError(`${t('agent.connection_closed')} (code: ${ev.code}). ${t('agent.check_configuration')}.`);
        }
        pendingModelSwitchRef.current = null;
        modelSwitchConfigCommittedRef.current = false;
        modelSwitchSocketRef.current = null;
        if (switchTimeoutRef.current) {
          clearTimeout(switchTimeoutRef.current);
          switchTimeoutRef.current = null;
        }
        setModelLoading(false);
        return;
      }

      if (ev.code === WS_CLOSE_CONVERSATION_LIMIT) setConversationLimited(true);

      if (perSocket) {
        conversationIdRef.current = null;
        // Refused at the limit, no conversation was created: the waiting
        // message goes out after Retry.
        if (ev.code === WS_CLOSE_CONVERSATION_LIMIT) return;
        const unsent = pendingSendRef.current;
        pendingSendRef.current = null;
        setStartsConversationOnSend(true);
        localMessageMutationVersionRef.current += 1;
        if (unsent !== null) {
          // Closed before its conversation started (a restart, the network):
          // the message never left the page. It goes back to the composer
          // instead of staying on screen as if it had been sent.
          setMessages((prev) => {
            for (let i = prev.length - 1; i >= 0; i -= 1) {
              const m = prev[i]!;
              if (m.local && m.role === 'user' && m.content === unsent) {
                return [...prev.slice(0, i), ...prev.slice(i + 1)];
              }
            }
            return prev;
          });
          setUnsentMessage(unsent);
          // A signed-in session's end is the auth layer's to explain.
          if (ev.code !== WS_CLOSE_SESSION_ENDED && ev.code !== WS_CLOSE_ACCESS_LOST) {
            setError(t('agent.send_error'));
          }
          return;
        }
        // Whatever closed it (a reload, the session ending, the network), the
        // conversation is over. Its messages stay, marked; the next message
        // starts a new one.
        setMessages((prev) => {
          const last = prev[prev.length - 1];
          if (!prev.some((m) => !m.ephemeral) || (last?.notice && last.content === t('agent.conversation_ended'))) {
            return prev;
          }
          return [
            ...prev,
            {
              id: generateUUID(),
              role: 'agent',
              content: t('agent.conversation_ended'),
              timestamp: new Date(),
              ephemeral: true,
              notice: true,
            },
          ];
        });
        return;
      }

      // A signed-in session's close codes are the auth layer's to explain, and
      // the conversation codes arrive after an error frame that already did.
      if (
        ev.code !== 1000 &&
        ev.code !== 1001 &&
        ev.code !== WS_CLOSE_SESSION_ENDED &&
        ev.code !== WS_CLOSE_ACCESS_LOST &&
        ev.code !== WS_CLOSE_CONVERSATION_LIMIT &&
        ev.code !== WS_CLOSE_CONVERSATION_CLOSED
      ) {
        setError(`${t('agent.connection_closed')} (code: ${ev.code}). ${t('agent.check_configuration')}.`);
      }
    };

    ws.onError = () => {
      if (version !== wsVersionRef.current) return;
      // During the post-write reconnect we let onClose deliver the final
      // verdict. A socket failure during the config write is still an ordinary
      // connection error and does not make the persisted write disappear.
      if (
        !pendingModelSwitchRef.current
        || !modelSwitchConfigCommittedRef.current
        || modelSwitchSocketRef.current !== ws
      ) {
        setError(t('agent.connection_error'));
      }
    };

    ws.onMessage = (msg: WsMessage) => {
      if (version !== wsVersionRef.current) return;
      if (msg.type === 'approval_request' && msg.request_id) {
        approvalSocketVersionRef.current = version;
      }
      handleWsMessage(msg);
    };
  }, [handleWsMessage, foldTurnStream, perSocket]);

  // WebSocket bound to the configured agent and the active conversation.
  // Re-keys (via the outer <AgentProvider key={alias}>) when the alias changes,
  // and re-runs on a session switch so the gateway seeds a fresh Agent from the
  // selected session's persisted history.
  useEffect(() => {
    // One conversation per socket: none opens until a message starts one.
    if (perSocket && socketGeneration === 0) return;
    const ws = sessionRuntime.createSocket({ agentAlias, sessionId, autoReconnect: !perSocket });
    // A navigation after the config write creates an equally valid replacement
    // to the one switchModel would build directly. Mark only sockets created
    // after commit; a socket merely opening after commit may still have been
    // constructed by the gateway from the old config.
    if (pendingModelSwitchRef.current && modelSwitchConfigCommittedRef.current) {
      modelSwitchSocketRef.current = ws;
    }
    attachSocketCallbacks(ws);
    ws.connect();
    wsRef.current = ws as WebSocketClient;

    return () => {
      ws.disconnect();
      // switchModel and clearAllMessages replace the socket this effect
      // created. Before sessions were switchable the effect only re-ran on an
      // alias change, so that replacement was never left behind; now a session
      // switch tears the effect down at any time, and closing only the captured
      // socket would strand the replacement — still connected, still streaming
      // into a conversation the UI has left.
      if (wsRef.current && wsRef.current !== ws) {
        wsRef.current.disconnect();
      }
    };
  }, [attachSocketCallbacks, agentAlias, sessionId, sessionRuntime, perSocket, socketGeneration]);

  // Fetch current model and available models from config.
  useEffect(() => {
    let cancelled = false;

    async function loadModelInfo() {
      try {
        // Agent-scoped status: `/api/status?agent=<alias>` runs the same
        // `resolved_model_provider_for_agent` logic the gateway uses to build
        // the Agent, so the fallback `status.model` is correct for THIS agent
        // rather than the install-wide default. (Ported from
        // zeroclaw-labs/zeroclaw#7191.)
        const status = await getStatus(agentAlias);
        if (cancelled) return;

        let activeModel = status.model;

        // An account without the operator dashboard can't switch models (the
        // switch rewrites the agent's config) and may not read the provider
        // config: show the model the status reports and offer no others.
        if (!navAccessFor(getOidcSession()).operatorPages) {
          setCurrentModel(activeModel);
          setAvailableModels([]);
          return;
        }

        // Per-agent model (multi-agent / schema V3). The old global `model` /
        // `default_model` keys were removed in V3, so the source of truth is THIS
        // agent's own `agents.<alias>.model_provider` — a ref into
        // `providers.models.<family>.<alias>`. (Previously this read the global
        // keys, which now 404, so the button fell back to the daemon's global
        // status model — the wrong model on every agent page.)
        let activeRef: string | null = null;
        try {
          const refProp = await getProp(`agents.${agentAlias}.model_provider`);
          // NOTE: GET /api/config/prop returns only `{ path, value }` — it has
          // no `populated` field (that exists only on /api/config/list). A set
          // prop has a string value; an unset one returns the "<unset>"
          // sentinel; a missing path throws. So gate on the value, not
          // `populated` (which would be undefined here and silently fail).
          if (typeof refProp.value === 'string' && refProp.value !== '<unset>') {
            activeRef = refProp.value;
          }
        } catch {
          // ignore — fall back to the status value below
        }
        if (cancelled) return;
        // Show the agent's configured provider ref (e.g. "kilo.minimax_m3"),
        // falling back to the daemon status model only if unset.
        setCurrentModel(activeRef ?? activeModel);

        // Available switch targets = every configured provider ref
        // (`providers.models.<family>.<alias>`), resolved and sorted by the
        // config layer's canonical alias-source resolver.
        //
        // The `/api/config/resolve-alias-source` endpoint only exists on
        // daemons that declare the `PropKind::AliasRef` contract. Embedded-web
        // builds ship the bundle inside the daemon binary, so skew is
        // impossible there — but `gateway.web_dist_dir` filesystem serving can
        // pair a newer bundle with an older daemon. `resolveAvailableModels`
        // falls back to the pre-resolver `listProps` scan (sorted through the
        // same `family.alias` key) when the endpoint is unavailable, so the
        // picker never silently collapses to a single ref on those deployments.
        try {
          const refs = await resolveAvailableModels({
            resolveAliasSource: () => resolveAliasSource('model_providers'),
            listProps: () => listProps('providers.models'),
          });
          if (cancelled) return;
          setAvailableModels(refs.length > 0 ? refs : activeRef ? [activeRef] : []);
        } catch {
          setAvailableModels(activeRef ? [activeRef] : []);
        }
      } catch {
        // Ignore errors — dropdown will just show current model once loaded
      }
    }

    loadModelInfo();

    return () => {
      cancelled = true;
    };
  }, [modelInfoVersion, agentAlias]);

  const sendMessage = useCallback((content: string) => {
    if (perSocket && pendingSendRef.current !== null) return;
    if (perSocket && !wsRef.current?.connected) {
      // No conversation is open: this message starts one on a new socket.
      pendingSendRef.current = content;
      setError(null);
      setConversationLimited(false);
      setStartsConversationOnSend(false);
      localMessageMutationVersionRef.current += 1;
      setMessages((prev) => [
        ...prev,
        {
          id: generateUUID(),
          role: 'user',
          content,
          timestamp: new Date(),
          local: true,
        },
      ]);
      setSocketGeneration((g) => g + 1);
      return;
    }
    if (!wsRef.current?.connected) return;
    try {
      const effort = effortRef.current;
      wsRef.current.sendMessage(content, effort === 'auto' ? undefined : effort);

      setTyping(true);
      foldTurnStream({ type: 'turn_start' });
      localMessageMutationVersionRef.current += 1;
      setMessages((prev) => [
        ...prev,
        {
          id: generateUUID(),
          role: 'user',
          content,
          timestamp: new Date(),
          local: true,
        },
      ]);
    } catch {
      setError(t('agent.send_error'));
    }
  }, [foldTurnStream, perSocket]);

  const switchModel = useCallback(async (model: string) => {
    if (modelLoading) return; // debounce
    setModelLoading(true);
    pendingModelSwitchRef.current = model;
    modelSwitchConfigCommittedRef.current = false;
    modelSwitchSocketRef.current = null;

    // Watchdog so the UI can never get stuck on the loading spinner. It is
    // armed once per phase — for the config write, then again for the socket
    // reconnect — so each phase gets its own full budget. A single timer armed
    // at the top had to cover *both* phases: a slow daemon write could consume
    // the whole budget and fire "model switch timed out" while the switch was
    // still progressing (and, because it nulled the pending ref, the later
    // onOpen would skip updating currentModel — a timeout error for a switch
    // that actually succeeded). Splitting the budget keeps the spinner bounded
    // against a hung request *and* a reconnect that never opens, without the
    // false positive. The `=== model` identity check stops a fired watchdog
    // from clobbering a newer switch. (Ported from zeroclaw-labs/zeroclaw#7191.)
    const armWatchdog = () => {
      if (switchTimeoutRef.current) clearTimeout(switchTimeoutRef.current);
      switchTimeoutRef.current = setTimeout(() => {
        // The timer has fired; null its ref so it honestly reflects
        // "no watchdog armed" (a later clearTimeout on the dead id is a no-op).
        switchTimeoutRef.current = null;
        if (pendingModelSwitchRef.current === model) {
          pendingModelSwitchRef.current = null;
          modelSwitchConfigCommittedRef.current = false;
          modelSwitchSocketRef.current = null;
          setModelLoading(false);
          setError(t('agent.model_switch_timeout'));
        }
      }, MODEL_SWITCH_TIMEOUT_MS);
    };
    armWatchdog();

    try {
      // Per-agent switch: write THIS agent's own model_provider ref (multi-agent
      // / schema V3). `model` here is a provider ref (e.g. "kilo.minimax_m3").
      // The global `model`/`default_model` keys were removed in V3.
      await putProp(`agents.${agentAlias}.model_provider`, model);
      // The write-phase watchdog may have fired (or a newer switch may have
      // superseded this one) while the request was in flight. Bail before
      // touching the live socket so we never tear it down after giving up.
      if (pendingModelSwitchRef.current !== model) return;
      modelSwitchConfigCommittedRef.current = true;

      // If a turn is actively streaming, abort it on the backend before we tear
      // down the socket. This prevents the old model from continuing to execute
      // tools or persisting its response into the session after we switch.
      if (typingRef.current) {
        const sessionToAbort = perSocket ? conversationIdRef.current : activeSessionIdRef.current;
        try {
          await Promise.race([
            sessionToAbort ? abortSession(sessionToAbort) : Promise.resolve(),
            new Promise((_, reject) =>
              setTimeout(() => reject(new Error('abort-timeout')), 1_500),
            ),
          ]);
        } catch {
          // Best-effort: if abort fails or times out we still proceed with the
          // switch so the user is never stuck. The old turn may continue on the
          // server, but the UI will show a clean new session.
        }
      }

      // Abort any in-flight streaming before rebuilding the connection.
      foldTurnStream({ type: 'reset' });
      setTyping(false);
      typingRef.current = false;
      detachedTurnWatchRef.current?.abort();
      detachedTurnWatchRef.current = null;
      pendingTurnCheckRef.current?.abort();
      pendingTurnCheckRef.current = null;
      // The old socket's request_id no longer maps to anything on the server
      // after we tear it down. Clear here explicitly because we null out the
      // old socket's callbacks below, so its onClose will not fire to do it.
      setPendingApproval(null);
      setPendingQuestions([]);

      // Re-arm the watchdog with a fresh budget for the reconnect phase — the
      // one step no awaited promise covers. Bail first if the write phase
      // already timed out (or a newer switch superseded this one).
      if (pendingModelSwitchRef.current !== model) return;
      armWatchdog();

      // Tear down the old socket and create a fresh one.
      // The backend will read the updated config when the new socket opens
      // and construct a new Agent with the selected model.
      const oldWs = wsRef.current;
      if (oldWs) {
        oldWs.onOpen = null;
        oldWs.onClose = null;
        oldWs.onError = null;
        oldWs.onMessage = null;
        oldWs.disconnect();
      }

      const ws = sessionRuntimeRef.current.createSocket({
        agentAlias,
        sessionId: activeSessionIdRef.current,
        autoReconnect: !perSocket,
      });
      // Point wsRef at the NEW client before connect(), so a synchronous
      // connect() throw (e.g. an invalid WebSocket URL/protocol token) still
      // leaves a live, reconnect-capable socket in the ref instead of the old
      // intentionally-closed one — otherwise the page strands offline with no
      // reconnect path until reload.
      wsRef.current = ws as WebSocketClient;
      modelSwitchSocketRef.current = ws;
      attachSocketCallbacks(ws);
      ws.connect();
    } catch (err) {
      // If the per-phase watchdog already fired (timed out) and nulled the
      // pending ref while this request was in flight, bail so a late rejection
      // doesn't overwrite the timeout state. (The `if (modelLoading) return`
      // debounce above prevents truly concurrent switches.)
      if (pendingModelSwitchRef.current !== model) return;
      if (switchTimeoutRef.current) {
        clearTimeout(switchTimeoutRef.current);
        switchTimeoutRef.current = null;
      }
      pendingModelSwitchRef.current = null;
      modelSwitchConfigCommittedRef.current = false;
      modelSwitchSocketRef.current = null;
      setModelLoading(false);
      setError(err instanceof Error ? err.message : t('agent.failed_switch_model'));
    }
  }, [attachSocketCallbacks, modelLoading, typing, agentAlias, foldTurnStream, perSocket]);

  const deleteMessage = useCallback((id: string) => {
    localMessageMutationVersionRef.current += 1;
    setMessages((prev) => prev.filter((m) => m.id !== id));
  }, []);

  const deleteTurn = useCallback(async (messageId: string) => {
    const membership = turnMembership(messagesRef.current, typingRef.current).get(messageId);
    if (!membership || membership.inFlight || membership.turn === null) return;
    if (perSocket || sessionPersistenceRef.current !== true) return;
    const turn = membership.turn;
    const sid = activeSessionIdRef.current;
    if (pendingTurnDeletesRef.current.has(turn)) return;
    pendingTurnDeletesRef.current.add(turn);
    try {
      await sessionRuntimeRef.current.deleteTurn(sid, turn);
    } catch (err) {
      // 404: the turn is already gone on the server, the outcome asked for.
      const status = err instanceof ApiError || err instanceof HttpError ? err.status : undefined;
      if (status !== 404) {
        if (activeSessionIdRef.current === sid) setError(t('agent.delete_turn_failed'));
        return;
      }
    } finally {
      pendingTurnDeletesRef.current.delete(turn);
    }
    if (activeSessionIdRef.current !== sid) return;
    // By turn number, not ids: a hydration may have replaced the ids
    // meanwhile. The version bump discards a hydration fetched before the
    // delete landed.
    localMessageMutationVersionRef.current += 1;
    setMessages((prev) => dropTurn(prev, turn));
  }, [perSocket]);

  /**
   * Wipe the rendered transcript and any in-flight streaming state. Bumping the
   * mutation version fences off a racing hydration fetch so it can't repopulate
   * the just-cleared view. Shared by "clear chat" and by session switching,
   * which must not show the outgoing conversation while the new one loads.
   */
  const resetTranscriptState = useCallback(() => {
    localMessageMutationVersionRef.current += 1;
    detachedTurnWatchRef.current?.abort();
    detachedTurnWatchRef.current = null;
    pendingTurnCheckRef.current?.abort();
    pendingTurnCheckRef.current = null;
    setMessages([]);
    foldTurnStream({ type: 'reset' });
    setTyping(false);
    setPendingApproval(null);
    setPendingQuestions([]);
    // Context-window figures describe the transcript we just dropped; leaving
    // them would show the outgoing conversation's token usage against an empty
    // one until the next `done` frame refreshes them.
    setContextInputTokens(null);
    setContextInputSource(null);
    // Same reasoning for the live counters: they describe the session we are
    // leaving. Switching conversations and back must not carry them over.
    setTokenStats(emptyTokenStats);
    tokenRateRef.current.reset();
    setTokenRateState({ rate: null, rateMuted: false, rateBilled: false });
  }, [foldTurnStream]);

  const clearAllMessages = useCallback(() => {
    resetTranscriptState();

    if (perSocket) {
      // A new conversation: close this one (the gateway closes it with its
      // socket) and wait for the message that starts the next. Nothing is
      // deleted.
      pendingSendRef.current = null;
      conversationIdRef.current = null;
      setConversationLimited(false);
      setError(null);
      const oldWs = wsRef.current;
      if (oldWs) {
        oldWs.onOpen = null;
        oldWs.onClose = null;
        oldWs.onError = null;
        oldWs.onMessage = null;
        oldWs.disconnect();
      }
      wsRef.current = null;
      setConnected(false);
      setStartsConversationOnSend(true);
      return;
    }

    const sid = activeSessionIdRef.current;
    // Socket identity at the moment of the clear. If it changes while the
    // delete is in flight, a session switch (or another rebuild) has taken over
    // and this closure must not resurrect a connection for the old session.
    const wsAtClear = wsRef.current;

    // The live WebSocket Agent holds the full conversation in memory for the
    // life of the connection, and the gateway persists each turn to the
    // session backend. Clearing only React state leaves both intact, so the
    // next turn still carries prior context and a reload/reconnect repopulates
    // the old transcript (issue #7126). To genuinely reset context we must:
    //   1. delete the persisted backend session history, and
    //   2. tear down + reconnect the socket so the gateway builds a fresh
    //      Agent that seeds from the now-empty backend.
    void (async () => {
      try {
        // Reuses the existing DELETE /api/sessions/{id} primitive
        // (gateway -> SessionBackend::delete_session). Best-effort: a 404 when
        // session persistence is disabled, or any transport failure, must not
        // block the local clear or the reconnect below.
        await sessionRuntimeRef.current.delete(sid);
      } catch {
        // Persistence disabled or request failed — proceed with the reconnect
        // so the live in-memory context is reset regardless.
      }

      if (wsRef.current !== wsAtClear) return;

      // Rebuild the socket so the backend constructs a new Agent with no seeded
      // history. Detach the old socket's callbacks first so its onClose does
      // not write stale connection state. If there is no socket (disconnected),
      // the alias-bound effect will reconnect on its own — nothing to do here.
      const oldWs = wsRef.current;
      if (oldWs) {
        oldWs.onOpen = null;
        oldWs.onClose = null;
        oldWs.onError = null;
        oldWs.onMessage = null;
        oldWs.disconnect();

        const ws = sessionRuntimeRef.current.createSocket({
          agentAlias,
          sessionId: activeSessionIdRef.current,
          autoReconnect: !perSocket,
        });
        // Assign wsRef before connect() so a synchronous throw can't strand the
        // page on the old intentionally-closed socket (see switchModel).
        wsRef.current = ws as WebSocketClient;
        attachSocketCallbacks(ws);
        ws.connect();
      }
    })();
  }, [agentAlias, attachSocketCallbacks, foldTurnStream, perSocket]);

  const addLocalMessage = useCallback((content: string) => {
    localMessageMutationVersionRef.current += 1;
    setMessages((prev) => [
      ...prev,
      {
        id: generateUUID(),
        role: 'agent',
        content,
        markdown: true,
        timestamp: new Date(),
        ephemeral: true,
      },
    ]);
  }, []);

  /**
   * Point this agent at `nextSessionId`. The socket effect tears down the old
   * connection and reconnects with the new id, and the hydration effect pulls
   * that conversation's transcript — so nothing here touches either directly.
   *
   * A turn streaming in the outgoing conversation is aborted first: the socket
   * is going away regardless, and leaving it running would keep executing tools
   * against a session the operator has navigated away from.
   */
  const transitionToSession = useCallback((nextSessionId: string, force = false): boolean => {
    const currentSessionId = activeSessionIdRef.current;
    if (nextSessionId === currentSessionId) return false;
    // Unknown is deliberately denied alongside false. A failed or in-flight
    // hydration cannot prove there will be a persisted route back. The sole
    // forced caller is a completed delete whose target is now active: that
    // conversation no longer exists, so staying put is not a valid fallback.
    if (!force && sessionPersistenceRef.current !== true) return false;

    // A turn streaming on this page's socket is aborted. A detached turn the
    // page only watches was never this page's to stop: it kept running when
    // its socket went, and keeps running when the page moves on.
    if (typingRef.current && !detachedTurnWatchRef.current) {
      void abortSession(currentSessionId).catch(() => {
        // Best-effort: never block the switch on a failed abort.
      });
    }

    resetTranscriptState();
    // Invalidate the hydration marker in the same batch. Without it, switching
    // A -> B -> A before B's fetch lands would leave the marker on A while
    // `messages` is empty, and the mirror effect would write that empty
    // transcript over A's cache — the only copy when persistence is off.
    setHydratedTranscript(null);
    setSessionPersistence(null);
    // Async delete/model operations consult these refs before React commits
    // the state update. Move them with the transition so two completions in
    // the same task cannot both act on the conversation we just left.
    activeSessionIdRef.current = nextSessionId;
    sessionPersistenceRef.current = null;
    typingRef.current = false;
    // The pointer records the alias's most recently selected conversation, so a
    // deep link or a fresh workspace resumes there. With the same agent open in
    // two panes the last switch wins, which is why a pane that has an owner
    // also reports upward — the owner, not the pointer, is what restores each
    // pane to its own conversation.
    setActiveSessionId(agentAlias, nextSessionId);
    setSessionId(nextSessionId);
    onSessionChange?.(nextSessionId);
    return true;
  }, [agentAlias, onSessionChange, resetTranscriptState]);

  const goToSession = useCallback((nextSessionId: string): boolean => (
    transitionToSession(nextSessionId)
  ), [transitionToSession]);

  /** Start an additional conversation, leaving the current one intact. */
  const startNewSession = useCallback((): boolean => {
    // One conversation per socket: a new one is the next socket.
    if (perSocket) {
      clearAllMessages();
      return true;
    }
    // Do not even mint an unreachable id until the shared transition gate is
    // open. goToSession rechecks the capability before mutating state.
    if (sessionPersistenceRef.current !== true) return false;
    return transitionToSession(sessionRuntimeRef.current.mintId());
  }, [transitionToSession, perSocket, clearAllMessages]);

  /**
   * Drop a stored conversation. Deleting the one on screen leaves nothing to
   * display, so the agent moves to a fresh conversation rather than showing a
   * transcript the gateway no longer has.
   */
  const removeSession = useCallback(async (targetSessionId: string) => {
    if (sessionPersistenceRef.current !== true) {
      throw new Error('Session persistence is not available');
    }
    try {
      await sessionRuntimeRef.current.delete(targetSessionId);
    } catch (err) {
      // 404 means the gateway has nothing stored for this conversation, which
      // is already the outcome the operator asked for: a row another client
      // deleted, or one the picker still shows as "Not saved yet". The session
      // endpoints answer with a plain `{"error": ...}` body rather than the
      // structured envelope, so read the status from either error shape.
      // Anything else is a real failure — the transcript is still on the
      // server, so say so instead of quietly dropping the row.
      const status = err instanceof ApiError || err instanceof HttpError ? err.status : undefined;
      if (status !== 404) throw err;
    }
    // The browser cache is a second copy of the same transcript; a delete that
    // leaves it behind is not a delete.
    removeChatHistory(targetSessionId);
    // Decide at completion, not at invocation. The target may have become
    // active while the request was in flight (B delete -> select B), or may
    // have become active again (A -> B -> A). In either case the deleted
    // conversation must be replaced even though its hydration capability is
    // currently unknown. Conversely, A -> B must leave B alone.
    if (targetSessionId === activeSessionIdRef.current) {
      transitionToSession(sessionRuntimeRef.current.mintId(), true);
    }
  }, [transitionToSession]);

  const renameConversation = useCallback(async (targetSessionId: string, name: string) => {
    if (sessionPersistence !== true) {
      throw new Error('Session persistence is not available');
    }
    await sessionRuntime.rename(targetSessionId, name);
  }, [sessionPersistence, sessionRuntime]);

  const respondToApproval = useCallback((decision: ApprovalDecision) => {
    setPendingApproval((current) => {
      if (!current) return null;
      try {
        wsRef.current?.sendApprovalResponse(current.requestId, decision);
      } catch {
        // Socket closed mid-prompt; backend will auto-deny on its side.
      }
      return null;
    });
  }, []);

  const shakeHistory = useCallback((): 'sent' | 'busy' | 'offline' => {
    if (typing) return 'busy';
    return wsRef.current?.sendShake() ? 'sent' : 'offline';
  }, [typing]);

  const respondToQuestion = useCallback((requestId: string, answers: string[] | null) => {
    try {
      wsRef.current?.sendQuestionResponse(requestId, answers);
    } catch {
      // Socket closed mid-question; the gateway fails the question itself.
    }
    setPendingQuestions((queue) => dropQuestion(queue, requestId));
  }, []);

  // Turns are dense from 1, so a loaded transcript whose oldest turn is past 1
  // has earlier turns on the server; no server flag is needed.
  const oldestLoadedTurn = useMemo(() => {
    let oldest: number | null = null;
    for (const m of messages) {
      if (m.turn !== undefined && m.turn > 0 && (oldest === null || m.turn < oldest)) {
        oldest = m.turn;
      }
    }
    return oldest;
  }, [messages]);
  const hasEarlierTurns =
    sessionPersistence === true
    && oldestLoadedTurn !== null
    && oldestLoadedTurn > 1
    && !earlierExhausted;

  const loadEarlierTurns = useCallback(async () => {
    if (!hasEarlierTurns || loadingEarlier || oldestLoadedTurn === null) return;
    const sid = activeSessionIdRef.current;
    setLoadingEarlier(true);
    try {
      const res = await sessionRuntimeRef.current.getMessages(sid, {
        beforeTurn: oldestLoadedTurn,
        turns: HISTORY_PAGE_TURNS,
      });
      if (activeSessionIdRef.current !== sid) return;
      if (res.messages.length === 0) {
        setEarlierExhausted(true);
        return;
      }
      const earlier = persistedToUiMessages(mapServerMessagesToPersisted(res.messages));
      localMessageMutationVersionRef.current += 1;
      setMessages((prev) => [...earlier, ...prev]);
    } catch {
      if (activeSessionIdRef.current === sid) setError(t('agent.history_load_failed'));
    } finally {
      setLoadingEarlier(false);
    }
  }, [hasEarlierTurns, loadingEarlier, oldestLoadedTurn]);

  const loadToolOutputs = useCallback(async (messageIds: readonly number[]) => {
    if (messageIds.length === 0) return;
    const sid = activeSessionIdRef.current;
    const results = await Promise.allSettled(
      messageIds.map((id) => sessionRuntimeRef.current.getMessage(sid, id)),
    );
    if (activeSessionIdRef.current !== sid) return;
    const outcome = new Map<number, string | null>();
    results.forEach((result, index) => {
      outcome.set(
        messageIds[index]!,
        result.status === 'fulfilled' ? (result.value.message.content ?? '') : null,
      );
    });
    localMessageMutationVersionRef.current += 1;
    setMessages((prev) =>
      prev.map((m) => {
        const stored = m.toolCall?.storedOutput;
        if (!stored || !outcome.has(stored.messageId)) return m;
        const output = outcome.get(stored.messageId);
        return {
          ...m,
          toolCall: output == null
            ? { ...m.toolCall!, storedOutput: { ...stored, failed: true } }
            : { ...m.toolCall!, output, storedOutput: { ...stored, failed: undefined } },
        };
      }),
    );
  }, []);

  const takeUnsentMessage = useCallback(() => setUnsentMessage(null), []);

  const retryConnection = useCallback(() => {
    setConversationLimited(false);
    wsRef.current?.connect();
  }, []);

  const value: AgentContextValue = {
    messages,
    sendMessage,
    connected,
    conversationLimited,
    retryConnection,
    conversationPerSocket: perSocket,
    startsConversationOnSend,
    unsentMessage,
    takeUnsentMessage,
    error,
    typing,
    currentModel,
    availableModels,
    switchModel,
    modelLoading,
    refreshModels: () => setModelInfoVersion((v) => v + 1),
    deleteMessage,
    deleteTurn,
    clearAllMessages,
    sessionId,
    hydrated,
    sessionPersistence,
    reservedSessionIds: reservedSessionIds ?? NO_RESERVED_SESSIONS,
    startNewSession,
    goToSession,
    removeSession,
    renameConversation,
    addLocalMessage,
    shakeHistory,
    abortSession: async () => {
      // Clear local approval state immediately — the in-flight request_id
      // belongs to the turn we're cancelling and will be rejected by the
      // backend on a late click anyway. Don't wait for the `aborted` frame
      // to round-trip; the user clicked Stop and expects the UI to follow.
      setPendingApproval(null);
      setPendingQuestions([]);
      const target = perSocket ? conversationIdRef.current : sessionId;
      if (!target) return;
      const watched = watchedTurnRef.current;
      let status: string | undefined;
      try {
        status = (await abortSession(target))?.status;
      } catch {
        // Best-effort abort
      }
      // The gateway runs no turn for a page that only watches one. Either the
      // turn has just ended, and the watch's next check sees it leave
      // `running`, or its stored state is stale, and that check ends the watch.
      // A turn without an id cannot be told apart from the next one, so it
      // is never suspected.
      if (
        status === 'no_active_response'
        && watched
        && watched.turnId !== ''
        && detachedTurnWatchRef.current === watched.watch
        && stopRefusedRef.current?.watch !== watched.watch
      ) {
        stopRefusedRef.current = { watch: watched.watch, turnId: watched.turnId, confirmations: 0 };
      }
    },
    pendingApproval,
    respondToApproval,
    pendingQuestions,
    respondToQuestion,
    // Context window tracking (from "done" WS frames). See #7311.
    contextEffectiveWindow,
    contextTrimBudgetTokens,
    contextInputTokens,
    contextInputSource,
    effortLevels: effortState.info.levels,
    effort: effortState.effort,
    setEffort,
    liveStats,
    liveTurn,
    toolPreviews,
    hasEarlierTurns,
    loadingEarlier,
    loadEarlierTurns,
    loadToolOutputs,
  };

  return <AgentContext.Provider value={value}>{children}</AgentContext.Provider>;
}
