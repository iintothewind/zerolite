import assert from 'node:assert/strict';
import test, { afterEach, beforeEach, mock } from 'node:test';
import React, { createElement } from 'react';
import { Check } from 'lucide-react';
import {
  act,
  create,
  type ReactTestInstance,
  type ReactTestRenderer,
} from 'react-test-renderer';
import type {
  ApprovalDecision,
  SessionMessageResponse,
  SessionMessageRow,
  SessionMessagesResponse,
  SessionStateResponse,
  WsMessage,
} from '../types/api.ts';
import type {
  AgentContextValue,
  AgentSessionRuntime,
  SessionSocket,
} from '@/contexts/AgentContext';

class MemoryStorage implements Storage {
  private readonly values = new Map<string, string>();

  get length(): number { return this.values.size; }
  clear(): void { this.values.clear(); }
  getItem(key: string): string | null { return this.values.get(key) ?? null; }
  key(index: number): string | null { return [...this.values.keys()][index] ?? null; }
  removeItem(key: string): void { this.values.delete(key); }
  setItem(key: string, value: string): void { this.values.set(key, value); }
}

const storage = new MemoryStorage();
const fakeWindow = {
  location: { protocol: 'http:', host: 'localhost' },
  dispatchEvent: () => true,
  addEventListener: () => {},
  removeEventListener: () => {},
};
// Document listeners are kept so a test can dispatch a key press to them, and the
// focused element is tracked so the composer can be told it still holds focus.
type DocumentListener = (event: { key?: string; defaultPrevented?: boolean; isComposing?: boolean }) => void;
const documentListeners = new Map<string, Set<DocumentListener>>();
function dispatchDocumentEvent(type: string, event: Parameters<DocumentListener>[0]): void {
  for (const listener of [...(documentListeners.get(type) ?? [])]) listener(event);
}
const fakeDocument: { activeElement?: unknown } & Record<string, unknown> = {
  activeElement: null,
  addEventListener: (type: string, listener: DocumentListener) => {
    const listeners = documentListeners.get(type) ?? new Set<DocumentListener>();
    listeners.add(listener);
    documentListeners.set(type, listeners);
  },
  removeEventListener: (type: string, listener: DocumentListener) => {
    documentListeners.get(type)?.delete(listener);
  },
  createElement: () => ({
    style: {},
    focus: () => {},
    select: () => {},
    value: '',
  }),
  body: { appendChild: () => {}, removeChild: () => {} },
  execCommand: () => true,
};

Object.assign(globalThis, {
  React,
  localStorage: storage,
  window: fakeWindow,
  document: fakeDocument,
});
// The chat pane re-pins its scroll position on the frame after a content
// growth, so `requestAnimationFrame` must exist for a mount to complete. Run
// the callback on a microtask: these tests assert what is rendered, not where
// the pane scrolled, and a synchronous call would make the effect re-enter
// mid-commit.
Object.assign(globalThis, {
  requestAnimationFrame: (cb: FrameRequestCallback): number =>
    Number(setTimeout(() => cb(Date.now()), 0)),
  cancelAnimationFrame: (handle: number): void => clearTimeout(handle),
});
// Observed rather than exercised: jsdom-less react-test-renderer has no layout,
// so the callback never fires. It only has to be constructible for the pane to
// mount.
class NoopResizeObserver implements ResizeObserver {
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
}
Object.assign(globalThis, { ResizeObserver: NoopResizeObserver });
Object.defineProperty(globalThis, 'navigator', {
  configurable: true,
  value: { language: 'en-US', clipboard: { writeText: async () => {} } },
});
(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT: boolean })
  .IS_REACT_ACT_ENVIRONMENT = true;

// The composer textarea's node mock: counts focus() calls, and reports no
// client rects while `composerVisible` is false (a `display: none` pane).
let composerFocusCalls = 0;
let composerVisible = true;

let listedSessions: Array<Record<string, unknown>> = [];
type SessionsResponder = () => Promise<Array<Record<string, unknown>>>;
let sessionsResponder: SessionsResponder | null = null;
interface ConfigPutRequest {
  path: string;
  value: unknown;
  comment?: string;
}
let configPutCalls: ConfigPutRequest[] = [];
/** Every `/api/sessions*` request the tree makes. The composer's telemetry is
 *  built from WebSocket frames only, so a turn must add none of these. */
let sessionRequests: string[] = [];
// Session ids the mocked gateway reports as already gone / failing on DELETE.
let missingSessions = new Set<string>();
let deleteFailures = new Set<string>();
let configPutHandler: ((request: ConfigPutRequest) => Promise<Response>) | null = null;
// Config entries the mocked `/api/config/list` returns; the model picker
// derives its choices from `providers.models.<family>.<alias>.model` paths.
let configListEntries: Array<{ path: string }> = [];
// The element whose node mock last received `focus()`. Read it through
// `focusedNode()` so TypeScript doesn't narrow it after a reset.
let lastFocused: { type: unknown; props: Record<string, unknown> } | null = null;
const focusedNode = () => lastFocused;
// Nodes a test treats as inside a mounted element: every node mock's
// `contains()` answers from this set, so it shows a containment check ran,
// not which element it ran on.
const containedNodes = new Set<unknown>();

// The `status` the abort route answers with; unset, it answers 404.
let abortReply: string | null = null;

// Every request URL, for tests that check what was (not) asked of the gateway.
const requestedUrls: string[] = [];

globalThis.fetch = async (input, init) => {
  const url = typeof input === 'string'
    ? input
    : input instanceof URL
      ? input.toString()
      : input.url;
  if (url.includes('/api/sessions')) sessionRequests.push(url);
  requestedUrls.push(`${init?.method ?? 'GET'} ${url.replace(/^.*?(\/api\/)/, '/api/')}`);
  let body: unknown;
  if (url.includes('/api/config/catalog')) body = { providers: [] };
  else if (url.includes('/api/status')) body = { model: 'test-model' };
  else if (url.includes('/api/config/prop') && init?.method === 'PUT') {
    const request = JSON.parse(String(init.body)) as ConfigPutRequest;
    configPutCalls.push(request);
    if (configPutHandler) return configPutHandler(request);
    body = { path: request.path, value: request.value };
  } else if (url.includes('/api/config/prop')) body = { path: '', value: '<unset>' };
  else if (url.includes('/api/config/list')) body = { entries: configListEntries };
  else if (/\/api\/sessions\/[^/]+\/abort$/.test(url) && init?.method === 'POST' && abortReply) {
    body = { status: abortReply };
  }
  else if (url.endsWith('/api/sessions')) {
    // `sessionsResponder` lets a test control when each listing resolves, so
    // out-of-order list responses can be reproduced deterministically.
    body = { sessions: sessionsResponder ? await sessionsResponder() : listedSessions };
  }
  else if (/\/api\/sessions\/[^/]+$/.test(url) && init?.method === 'DELETE') {
    // The gateway's real DELETE contract: a plain `{"error": ...}` body, not
    // the structured ConfigApiError envelope, on a missing row.
    const id = decodeURIComponent(url.slice(url.lastIndexOf('/') + 1));
    if (deleteFailures.has(id)) {
      return new Response('{"error":"backend failure"}', { status: 500 });
    }
    if (missingSessions.has(id)) {
      return new Response('{"error":"Session not found"}', { status: 404 });
    }
    body = { deleted: true, session_id: id };
  }
  else return new Response('{"error":"not found"}', { status: 404 });
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { 'content-type': 'application/json' },
  });
};

// Import through `@/` so jiti resolves the same module identity as AgentChat
// (which also uses the alias). Relative vs alias paths otherwise load two
// copies of AgentContext / api, breaking Provider identity and `instanceof`.
const { AgentProvider, useAgent, DETACHED_TURN_POLL_MS, STATE_CHECK_TIMEOUT_MS } = await import(
  '@/contexts/AgentContext'
);
const { deleteSession, HttpError, ApiError } = await import('@/lib/api');
const { DraftContext } = await import('@/hooks/useDraft');
const { AgentChatInner } = await import('@/pages/AgentChat');
const { MemoryRouter } = await import('react-router-dom');
const { setOidcSession } = await import('@/lib/auth');
const { loadChatHistory, saveChatHistory } = await import('@/lib/chatHistoryStorage');

class Deferred<T> {
  readonly promise: Promise<T>;
  private resolvePromise!: (value: T) => void;
  private rejectPromise!: (reason: unknown) => void;

  constructor() {
    this.promise = new Promise<T>((resolve, reject) => {
      this.resolvePromise = resolve;
      this.rejectPromise = reject;
    });
  }

  resolve(value: T): void { this.resolvePromise(value); }
  reject(reason: unknown): void { this.rejectPromise(reason); }
}

class FakeSocket implements SessionSocket {
  onMessage: ((msg: WsMessage) => void) | null = null;
  onOpen: (() => void) | null = null;
  onClose: ((ev: CloseEvent) => void) | null = null;
  onError: ((ev: Event) => void) | null = null;
  connectCalls = 0;
  disconnectCalls = 0;
  sent: string[] = [];
  sentEfforts: Array<string | undefined> = [];
  approvalResponses: Array<{ requestId: string; decision: ApprovalDecision }> = [];
  questionResponses: Array<{ requestId: string; answers: string[] | null }> = [];
  shakes = 0;
  private open = false;

  constructor(
    readonly agentAlias: string,
    readonly sessionId: string,
    readonly autoReconnect: boolean | undefined = undefined,
  ) {}

  connect(): void { this.connectCalls += 1; }
  disconnect(): void { this.disconnectCalls += 1; this.open = false; }
  get connected(): boolean { return this.open; }
  sendMessage(content: string, effort?: string): void {
    if (!this.open) throw new Error('closed');
    this.sent.push(content);
    this.sentEfforts.push(effort);
  }
  sendApprovalResponse(requestId: string, decision: ApprovalDecision): void {
    this.approvalResponses.push({ requestId, decision });
  }
  sendQuestionResponse(requestId: string, answers: string[] | null): void {
    this.questionResponses.push({ requestId, answers });
  }
  sendShake(): boolean {
    if (!this.open) return false;
    this.shakes += 1;
    return true;
  }
  emitOpen(): void { this.open = true; this.onOpen?.(); }
  /** The close frame arrived, but its event hasn't been delivered yet. */
  beginClosing(): void { this.open = false; }
  emitClose(code = 1006): void {
    this.open = false;
    this.onClose?.({ code } as CloseEvent);
  }
  emitMessage(message: WsMessage): void { this.onMessage?.(message); }
}

type MessageFactory = () => Promise<SessionMessagesResponse>;
type StateFactory = () => Promise<SessionStateResponse>;
type DeleteFactory = () => Promise<{ deleted: boolean }>;

class FakeSessionRuntime implements AgentSessionRuntime {
  readonly sockets: FakeSocket[] = [];
  readonly deleteCalls: string[] = [];
  readonly renameCalls: Array<{ id: string; name: string }> = [];
  readonly messageCalls: string[] = [];
  readonly messageOptions: Array<{
    sessionId: string;
    options: { beforeTurn?: number; turns?: number } | undefined;
  }> = [];
  readonly getMessageCalls: Array<{ sessionId: string; messageId: number }> = [];
  readonly storedRows = new Map<number, SessionMessageRow>();
  readonly stateCalls: Array<{ id: string; signal: AbortSignal | undefined }> = [];
  readonly messagePlans = new Map<string, MessageFactory[]>();
  readonly statePlans = new Map<string, StateFactory[]>();
  readonly deletePlans = new Map<string, DeleteFactory[]>();
  readonly deleteTurnCalls: Array<{ sessionId: string; turn: number }> = [];
  readonly deleteTurnPlans = new Map<string, DeleteFactory[]>();
  readonly renameDeferred = new Map<string, Deferred<{ session_id: string; name: string }>>();
  mintedIds: string[] = [];

  createSocket({ agentAlias, sessionId, autoReconnect }: {
    agentAlias: string;
    sessionId: string;
    autoReconnect?: boolean;
  }): FakeSocket {
    const socket = new FakeSocket(agentAlias, sessionId, autoReconnect);
    this.sockets.push(socket);
    return socket;
  }

  getMessages(
    sessionId: string,
    options?: { beforeTurn?: number; turns?: number },
  ): Promise<SessionMessagesResponse> {
    this.messageCalls.push(sessionId);
    this.messageOptions.push({ sessionId, options });
    const plan = this.messagePlans.get(sessionId)?.shift();
    return plan ? plan() : Promise.resolve(messagesResponse(sessionId, true));
  }

  getMessage(sessionId: string, messageId: number): Promise<SessionMessageResponse> {
    this.getMessageCalls.push({ sessionId, messageId });
    const message = this.storedRows.get(messageId);
    return message
      ? Promise.resolve({ session_id: sessionId, message })
      : Promise.reject(new Error('Message not found'));
  }

  // Unplanned, a conversation has no turn running.
  getState(sessionId: string, signal?: AbortSignal): Promise<SessionStateResponse> {
    this.stateCalls.push({ id: sessionId, signal });
    const plan = this.statePlans.get(sessionId)?.shift();
    return plan ? plan() : Promise.resolve(sessionState(sessionId, 'idle'));
  }

  delete(sessionId: string): Promise<{ deleted: boolean }> {
    this.deleteCalls.push(sessionId);
    const plan = this.deletePlans.get(sessionId)?.shift();
    return plan ? plan() : Promise.resolve({ deleted: true });
  }

  deleteTurn(sessionId: string, turn: number): Promise<{ deleted: boolean }> {
    this.deleteTurnCalls.push({ sessionId, turn });
    const plan = this.deleteTurnPlans.get(`${sessionId}:${turn}`)?.shift();
    return plan ? plan() : Promise.resolve({ deleted: true });
  }

  rename(sessionId: string, name: string): Promise<{ session_id: string; name: string }> {
    this.renameCalls.push({ id: sessionId, name });
    return this.renameDeferred.get(sessionId)?.promise
      ?? Promise.resolve({ session_id: sessionId, name });
  }

  mintId(): string {
    const id = this.mintedIds.shift();
    if (!id) throw new Error('No deterministic session id queued');
    return id;
  }

  queueMessages(sessionId: string, plan: MessageFactory): void {
    const plans = this.messagePlans.get(sessionId) ?? [];
    plans.push(plan);
    this.messagePlans.set(sessionId, plans);
  }

  queueStates(sessionId: string, ...states: string[]): void {
    const plans = this.statePlans.get(sessionId) ?? [];
    for (const state of states) plans.push(() => Promise.resolve(sessionState(sessionId, state)));
    this.statePlans.set(sessionId, plans);
  }

  queueStatePlan(sessionId: string, plan: StateFactory): void {
    const plans = this.statePlans.get(sessionId) ?? [];
    plans.push(plan);
    this.statePlans.set(sessionId, plans);
  }

  queueDelete(sessionId: string, plan: DeleteFactory): void {
    const plans = this.deletePlans.get(sessionId) ?? [];
    plans.push(plan);
    this.deletePlans.set(sessionId, plans);
  }

  queueDeleteTurn(sessionId: string, turn: number, plan: DeleteFactory): void {
    const key = `${sessionId}:${turn}`;
    const plans = this.deleteTurnPlans.get(key) ?? [];
    plans.push(plan);
    this.deleteTurnPlans.set(key, plans);
  }
}

function row(fields: Partial<SessionMessageRow> & Pick<SessionMessageRow, 'id' | 'kind'>): SessionMessageRow {
  return {
    turn: 1,
    role: fields.kind === 'tool_result' ? 'tool' : fields.kind === 'user' ? 'user' : 'assistant',
    content: '',
    content_bytes: 0,
    tool_name: null,
    tool_call_id: null,
    created_at: null,
    ...fields,
  };
}

function messagesResponse(
  sessionId: string,
  sessionPersistence: boolean,
  contents: string[] = [],
): SessionMessagesResponse {
  return {
    session_id: sessionId,
    session_persistence: sessionPersistence,
    messages: contents.map((content, index) =>
      row({ id: index + 1, turn: index + 1, kind: 'user', content })),
  };
}

function sessionState(sessionId: string, state: string, turnId?: string): SessionStateResponse {
  return turnId ? { session_id: sessionId, state, turn_id: turnId } : { session_id: sessionId, state };
}

interface MountedChat {
  renderer: ReactTestRenderer;
  context(): AgentContextValue;
  drafts: Map<string, string>;
  /// A sample host node, so tests can assert the mock's surface.
  hostProbe(): Record<string, unknown>;
}

/// The stand-in host node for one rendered element.
///
/// Host nodes in this renderer are not DOM nodes, so the tree can only read
/// what this returns. The contract test below walks the mounted pane and
/// asserts nothing it touches is missing here — without that, a component
/// adopting a new DOM surface (e.g. geometry for the follow-the-tail
/// decision) throws during mount and takes the whole file down at once.
function hostNodeMock(type: string, element?: unknown): Record<string, unknown> {
  if (type === 'textarea') {
    return {
      style: {},
      focus: () => { composerFocusCalls += 1; },
      scrollHeight: 24,
      getClientRects: () => (composerVisible ? [{}] : []),
    };
  }
  return {
    focus: () => { lastFocused = (element ?? null) as typeof lastFocused; },
    scrollIntoView: () => {},
    contains: (node: unknown) => containedNodes.has(node),
    querySelector: () => null,
    addEventListener: () => {},
    removeEventListener: () => {},
    scrollTop: 0,
    scrollHeight: 0,
    clientHeight: 0,
    // The transcript re-pins by observing the content wrapper, and it reads
    // its height before the observer ever fires. Height 0 is honest here:
    // this renderer has no layout, so the pane never grows and the callback
    // never re-pins.
    getBoundingClientRect: () => ({
      width: 0,
      height: 0,
      top: 0,
      left: 0,
      bottom: 0,
      right: 0,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    }),
  };
}

async function mountChat(
  runtime: FakeSessionRuntime,
  includeChat = false,
  reservedSessionIds?: readonly string[],
): Promise<MountedChat> {
  let currentContext: AgentContextValue | null = null;
  const drafts = new Map<string, string>();
  const draftStore = {
    getDraft: (key: string) => drafts.get(key) ?? '',
    setDraft: (key: string, value: string) => { drafts.set(key, value); },
    clearDraft: (key: string) => { drafts.delete(key); },
  };

  function Probe() {
    currentContext = useAgent();
    return null;
  }

  let renderer!: ReactTestRenderer;
  await act(async () => {
    renderer = create(
      createElement(
        MemoryRouter,
        null,
        createElement(
          AgentProvider,
          {
            agentAlias: 'ops',
            sessionRuntime: runtime,
            reservedSessionIds,
            children: createElement(
              React.Fragment,
              null,
              createElement(Probe),
              includeChat
                ? createElement(
                  DraftContext.Provider,
                  { value: draftStore },
                  createElement(AgentChatInner, { agentAlias: 'ops' }),
                )
                : null,
            ),
          },
        ),
      ),
      {
        // Host nodes in this renderer are stand-ins, so they must expose every
        // DOM surface the tree touches: the composer textarea, the transcript
        // scroller (scroll listeners + geometry for the follow-the-tail
        // decision), and the generic node API used by the remaining widgets.
        createNodeMock: (element) =>
          hostNodeMock(typeof element.type === 'string' ? element.type : 'div', element),
      },
    );
    await Promise.resolve();
  });

  return {
    renderer,
    context: () => {
      if (!currentContext) throw new Error('Probe did not render');
      return currentContext;
    },
    drafts,
    hostProbe: () => ({ ...hostNodeMock('div'), ...hostNodeMock('textarea') }),
  };
}

async function settle(): Promise<void> {
  await act(async () => {
    await Promise.resolve();
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
  });
}

function nodeText(node: ReactTestInstance): string {
  return node.children
    .map((child) => typeof child === 'string' ? child : nodeText(child))
    .join('');
}

function textarea(renderer: ReactTestRenderer): ReactTestInstance {
  return renderer.root.findByType('textarea');
}

async function typeInComposer(renderer: ReactTestRenderer, value: string): Promise<void> {
  await act(async () => {
    textarea(renderer).props.onChange({
      target: { value, style: {}, scrollHeight: 24 },
    });
  });
}

async function openSocket(runtime: FakeSessionRuntime, index: number): Promise<void> {
  await act(async () => { runtime.sockets[index]!.emitOpen(); });
}

async function goToSession(mounted: MountedChat, sessionId: string): Promise<boolean> {
  let accepted = false;
  await act(async () => {
    accepted = mounted.context().goToSession(sessionId);
  });
  return accepted;
}

async function unmount(renderer: ReactTestRenderer): Promise<void> {
  await act(async () => { renderer.unmount(); });
}

beforeEach(() => {
  storage.clear();
  requestedUrls.length = 0;
  configPutCalls = [];
  missingSessions = new Set();
  deleteFailures = new Set();
  configPutHandler = null;
  configListEntries = [];
  lastFocused = null;
  documentListeners.clear();
  delete fakeDocument.activeElement;
  containedNodes.clear();
  sessionsResponder = null;
  abortReply = null;
  storage.setItem('zeroclaw_active_session.ops', 'A');
  listedSessions = [
    {
      session_id: 'A', session_key: 'gw_A', name: 'First', message_count: 0,
      last_activity: '2026-08-05T00:00:00Z', created_at: '2026-08-05T00:00:00Z',
      agent_alias: 'ops', channel_id: null,
    },
    {
      session_id: 'B', session_key: 'gw_B', name: 'Second', message_count: 0,
      last_activity: '2026-08-04T00:00:00Z', created_at: '2026-08-04T00:00:00Z',
      agent_alias: 'ops', channel_id: null,
    },
  ];
});

// Mock timers are process-wide: restore them after every test so the next one
// starts with real clocks, even when a test fails mid-way.
afterEach(() => {
  mock.timers.reset();
});

for (const scenario of ['unknown', 'disabled'] as const) {
  test(`picker and /new fail closed when persistence is ${scenario}`, async () => {
    const runtime = new FakeSessionRuntime();
    runtime.queueMessages('A', scenario === 'unknown'
      ? () => Promise.reject(new Error('hydration failed'))
      : () => Promise.resolve(messagesResponse('A', false)));
    const mounted = await mountChat(runtime, true);
    await openSocket(runtime, 0);
    await settle();

    assert.equal(mounted.context().hydrated, true);
    assert.equal(mounted.context().sessionPersistence, scenario === 'unknown' ? null : false);

    const trigger = mounted.renderer.root.findAllByType('button')
      .find((button) => button.props.title === 'Conversations');
    assert.ok(trigger);
    await act(async () => { trigger.props.onClick(); });
    await settle();

    const buttons = mounted.renderer.root.findAllByType('button');
    assert.equal(buttons.some((button) => nodeText(button).includes('New conversation')), false);
    // Unknown storage must not be reported as confirmed-disabled storage.
    const notice = mounted.renderer.root.findAllByType('p').map(nodeText).join(' | ');
    assert.equal(notice.includes('does not store conversations'), scenario === 'disabled');
    assert.equal(notice.includes('session storage is confirmed'), scenario === 'unknown');
    const second = buttons.find((button) => nodeText(button).includes('Second'));
    assert.equal(second?.props.disabled, true);

    await typeInComposer(mounted.renderer, '/new');
    const send = mounted.renderer.root.findAllByType('button')
      .find((button) => button.props['aria-label'] === 'Send');
    assert.ok(send);
    await act(async () => { send.props.onClick(); });

    assert.equal(mounted.context().sessionId, 'A');
    assert.equal(storage.getItem('zeroclaw_active_session.ops'), 'A');
    assert.equal(runtime.sockets.length, 1);
    assert.ok(mounted.context().messages.some((message) =>
      message.content.includes('session storage is confirmed')));
    await unmount(mounted.renderer);
  });
}

// The mount's `createNodeMock` is the contract between this harness and the
// pane: host nodes are stand-ins, so every DOM surface the tree touches must
// be listed there. A component that starts reading a new one (e.g. geometry
// via `getBoundingClientRect`) throws during mount, which fails *every* test
// in this file at once — a confusing blast radius for a one-line omission.
// This asserts the mock keeps pace by rendering the pane and walking its host
// instances against the mock's own key set.
test('the mount mock covers every host surface the pane touches', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const mounted = await mountChat(runtime, true);
  await openSocket(runtime, 0);
  await settle();

  const mockKeys = new Set(Object.keys(mounted.hostProbe()));
  const missing = new Set<string>();
  for (const node of mounted.renderer.root.findAll(() => true)) {
    if (typeof node.type !== 'string') continue;
    for (const key of Object.keys(node.instance ?? {})) {
      // `style` is written by the pane, not read from the host node.
      if (key === 'style') continue;
      if (!mockKeys.has(key)) missing.add(`${node.type}.${key}`);
    }
  }
  assert.deepEqual([...missing], [], 'the mount mock must expose every host surface the pane touches');
  await unmount(mounted.renderer);
});
test('selecting the active picker row closes the menu', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const mounted = await mountChat(runtime, true);
  await openSocket(runtime, 0);
  await settle();

  const trigger = mounted.renderer.root.findAllByType('button')
    .find((button) => button.props.title === 'Conversations');
  assert.ok(trigger);
  await act(async () => { trigger.props.onClick(); });
  await settle();
  assert.equal(
    mounted.renderer.root.findAllByType('button')
      .find((button) => button.props.title === 'Conversations')?.props['aria-expanded'],
    true,
  );

  const activeRow = mounted.renderer.root.findAllByType('button')
    .find((button) => button.props.title !== 'Conversations' && nodeText(button).includes('First'));
  assert.ok(activeRow);
  await act(async () => { activeRow.props.onClick(); });

  assert.equal(mounted.context().sessionId, 'A');
  assert.equal(
    mounted.renderer.root.findAllByType('button')
      .find((button) => button.props.title === 'Conversations')?.props['aria-expanded'],
    false,
  );
  await unmount(mounted.renderer);
});

test('a conversation another pane owns can be neither opened nor deleted here', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  // A sibling pane of the same agent is live on conversation B.
  const mounted = await mountChat(runtime, true, ['B']);
  await openSocket(runtime, 0);
  await settle();

  assert.deepEqual([...mounted.context().reservedSessionIds], ['B']);

  const trigger = mounted.renderer.root.findAllByType('button')
    .find((button) => button.props.title === 'Conversations');
  assert.ok(trigger);
  await act(async () => { trigger.props.onClick(); });
  await settle();

  const buttons = () => mounted.renderer.root.findAllByType('button');
  const reservedRow = buttons()
    .find((button) => button.props.title === 'Open in another tab' && nodeText(button).includes('Second'));
  assert.ok(reservedRow, 'the sibling-owned row must render');
  assert.equal(reservedRow.props.disabled, true);

  // Clicking it anyway must not move this pane onto the sibling's conversation:
  // two sockets on one gateway session diverge and can abort each other.
  await act(async () => { reservedRow.props.onClick(); });
  await settle();
  assert.equal(mounted.context().sessionId, 'A');
  assert.equal(runtime.sockets.length, 1);

  const reservedDelete = buttons()
    .find((button) => button.props['aria-label'] === 'Delete conversation: Second');
  assert.ok(reservedDelete, 'the sibling-owned row must still offer a delete affordance');
  assert.equal(reservedDelete.props.disabled, true);
  await act(async () => { reservedDelete.props.onClick(); });
  await settle();
  assert.deepEqual(runtime.deleteCalls, []);

  // A conversation no sibling holds stays fully operable from this pane.
  const freeRow = buttons()
    .find((button) => button.props.title !== 'Conversations' && nodeText(button).includes('First'));
  assert.ok(freeRow);
  assert.equal(freeRow.props.disabled, false);
  const freeDelete = buttons()
    .find((button) => button.props['aria-label'] === 'Delete conversation: First');
  assert.equal(freeDelete?.props.disabled, false);

  await unmount(mounted.renderer);
});

test('switch resets capability, hydrates the target, and ignores the old socket', async () => {
  const runtime = new FakeSessionRuntime();
  const bHydration = new Deferred<SessionMessagesResponse>();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true, ['from A'])));
  runtime.queueMessages('B', () => bHydration.promise);
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();

  assert.equal(await goToSession(mounted, 'B'), true);
  await settle();
  assert.equal(mounted.context().sessionId, 'B');
  assert.deepEqual(mounted.context().messages, []);
  assert.equal(mounted.context().hydrated, false);
  assert.equal(mounted.context().sessionPersistence, null);
  assert.equal(runtime.sockets[0]?.disconnectCalls, 1);
  assert.equal(runtime.sockets[1]?.sessionId, 'B');

  await openSocket(runtime, 1);
  await act(async () => {
    runtime.sockets[0]!.emitMessage({ type: 'message', content: 'late A' });
    runtime.sockets[0]!.emitOpen();
    bHydration.resolve(messagesResponse('B', true, ['from B']));
  });
  await settle();

  assert.equal(mounted.context().sessionId, 'B');
  assert.equal(mounted.context().sessionPersistence, true);
  assert.equal(mounted.context().hydrated, true);
  assert.deepEqual(mounted.context().messages.map((message) => message.content), ['from B']);
  await unmount(mounted.renderer);
});

test('a deferred model PUT rebuilds the latest selected session socket', async () => {
  const runtime = new FakeSessionRuntime();
  const configPut = new Deferred<Response>();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  runtime.queueMessages('B', () => Promise.resolve(messagesResponse('B', true)));
  configPutHandler = () => configPut.promise;
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();

  let pendingSwitch!: Promise<void>;
  await act(async () => {
    pendingSwitch = mounted.context().switchModel('kilo.new-model');
    await Promise.resolve();
  });
  assert.deepEqual(configPutCalls, [{
    path: 'agents.ops.model_provider',
    value: 'kilo.new-model',
  }]);
  assert.equal(mounted.context().modelLoading, true);

  assert.equal(await goToSession(mounted, 'B'), true);
  await settle();
  assert.equal(runtime.sockets[1]?.sessionId, 'B');
  await openSocket(runtime, 1);
  await settle();
  // This socket was constructed before the config write committed, so merely
  // opening it must not claim the model switch succeeded.
  assert.equal(mounted.context().modelLoading, true);

  await act(async () => {
    configPut.resolve(new Response(JSON.stringify({
      path: 'agents.ops.model_provider',
      value: 'kilo.new-model',
    }), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    }));
    await pendingSwitch;
  });
  await settle();

  assert.deepEqual(runtime.sockets.map((socket) => socket.sessionId), ['A', 'B', 'B']);
  assert.ok(runtime.sockets[1]!.disconnectCalls > 0);
  assert.equal(runtime.sockets[2]!.connectCalls, 1);
  assert.equal(mounted.context().sessionId, 'B');
  assert.equal(mounted.context().modelLoading, true);

  await openSocket(runtime, 2);
  assert.equal(mounted.context().modelLoading, false);
  await unmount(mounted.renderer);
});

test('manual rename is the only name write when the first message is sent', async () => {
  const runtime = new FakeSessionRuntime();
  const rename = new Deferred<{ session_id: string; name: string }>();
  runtime.renameDeferred.set('A', rename);
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();

  const pendingRename = mounted.context().renameConversation('A', 'Release planning');
  await act(async () => { mounted.context().sendMessage('Draft the rollout'); });
  assert.deepEqual(runtime.renameCalls, [{ id: 'A', name: 'Release planning' }]);
  assert.deepEqual(runtime.sockets[0]?.sent, ['Draft the rollout']);

  await act(async () => {
    rename.resolve({ session_id: 'A', name: 'Release planning' });
    await pendingRename;
  });
  assert.equal(runtime.renameCalls.length, 1);
  await unmount(mounted.renderer);
});

test('a message carries the chosen reasoning effort until the endpoint refuses it', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();
  const socket = runtime.sockets[0];
  assert.ok(socket);

  await act(async () => {
    socket.emitMessage({
      type: 'session_start',
      session_id: 'A',
      reasoning: { key: 'a.b:m', levels: ['auto', 'low', 'medium', 'high'] },
    });
  });
  assert.equal(mounted.context().effort, 'auto');
  await act(async () => { mounted.context().sendMessage('default'); });
  await act(async () => { socket.emitMessage({ type: 'done', full_response: 'ok' }); });

  await act(async () => { mounted.context().setEffort('high'); });
  await act(async () => { mounted.context().sendMessage('chosen'); });
  // The endpoint refused the effort mid-turn: the level stays on offer.
  await act(async () => {
    socket.emitMessage({
      type: 'done',
      full_response: 'ok',
      reasoning: { key: 'a.b:m', levels: ['auto', 'low', 'medium', 'high'], rejected: true },
    });
  });
  assert.equal(mounted.context().effort, 'auto');
  await act(async () => { mounted.context().sendMessage('after'); });

  // `auto` sends no effort at all.
  assert.deepEqual(socket.sentEfforts, [undefined, 'high', undefined]);
  await unmount(mounted.renderer);
});

test('/shake asks the open socket, refuses mid-reply, and shows the answer', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();
  const socket = runtime.sockets[0];
  assert.ok(socket);

  let outcome = '';
  await act(async () => { outcome = mounted.context().shakeHistory(); });
  assert.equal(outcome, 'sent');
  assert.equal(socket.shakes, 1);
  await act(async () => {
    socket.emitMessage({ type: 'shaken', removed: 4, tokens_before: 9000, tokens_after: 1200 });
  });
  const lastMessage = () => {
    const list = mounted.context().messages;
    return list[list.length - 1];
  };
  const notice = lastMessage();
  assert.ok(notice?.ephemeral);
  assert.match(notice?.content ?? '', /removed 4 tool messages.*9000 → 1200/);

  await act(async () => { socket.emitMessage({ type: 'shaken', removed: 0 }); });
  assert.match(lastMessage()?.content ?? '', /No tool messages/);

  // A reply is streaming: nothing is sent.
  await act(async () => { mounted.context().sendMessage('go'); });
  await act(async () => { socket.emitMessage({ type: 'chunk', content: 'par' }); });
  await act(async () => { outcome = mounted.context().shakeHistory(); });
  assert.equal(outcome, 'busy');
  assert.equal(socket.shakes, 1);
  await act(async () => { socket.emitMessage({ type: 'done', full_response: 'partial' }); });

  await act(async () => { socket.beginClosing(); });
  await act(async () => { outcome = mounted.context().shakeHistory(); });
  assert.equal(outcome, 'offline');
  await unmount(mounted.renderer);
});

test('a listing that lands after an active delete cannot resurrect the deleted row', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.mintedIds.push('C');
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  runtime.queueMessages('C', () => Promise.resolve(messagesResponse('C', true)));
  const mounted = await mountChat(runtime, true);
  await openSocket(runtime, 0);
  await settle();

  const buttons = () => mounted.renderer.root.findAllByType('button');
  const trigger = buttons().find((button) => button.props.title === 'Conversations');
  assert.ok(trigger);
  await act(async () => { trigger.props.onClick(); });
  await settle();

  // Hold the listing open so it settles only after the delete has moved the
  // pane onto a new conversation. Both loads an active delete issues (the
  // trailing reload, and the one the sessionId change fires) observe this
  // post-delete server state, in which A no longer exists.
  const pending: Array<Deferred<Array<Record<string, unknown>>>> = [];
  sessionsResponder = () => {
    const deferred = new Deferred<Array<Record<string, unknown>>>();
    pending.push(deferred);
    return deferred.promise;
  };
  const afterDelete = listedSessions.filter((s) => s.session_id !== 'A');

  const deleteA = buttons().find((button) => button.props['aria-label'] === 'Delete conversation: First');
  assert.ok(deleteA);
  await act(async () => { deleteA.props.onClick(); });
  const confirm = buttons().find((button) => nodeText(button) === 'Delete');
  assert.ok(confirm);
  await act(async () => { void confirm.props.onClick(); });
  await settle();

  assert.equal(mounted.context().sessionId, 'C');
  assert.ok(pending.length >= 1, 'the delete must trigger a list refresh');

  await act(async () => {
    for (const deferred of pending) deferred.resolve(afterDelete);
    await Promise.resolve();
  });
  await settle();

  const rendered = buttons().map((button) => nodeText(button)).join('|');
  assert.equal(
    rendered.includes('First'),
    false,
    `the deleted conversation must not return under its old name: ${rendered}`,
  );
  assert.equal(
    rendered.includes('Conversation A'),
    false,
    `the deleted conversation must not be re-synthesized as the active row: ${rendered}`,
  );
  // The surviving conversation and the freshly minted active one are both shown.
  assert.ok(rendered.includes('Second'), `surviving conversation missing: ${rendered}`);
  assert.ok(rendered.includes('Conversation C'), `new active conversation missing: ${rendered}`);
  assert.equal(runtime.deleteCalls.filter((id) => id === 'A').length, 1);

  await unmount(mounted.renderer);
});

test('delete preserves inactive state and moves an active session exactly once', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.mintedIds.push('C');
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const cHydration = new Deferred<SessionMessagesResponse>();
  runtime.queueMessages('C', () => cHydration.promise);
  storage.setItem('zeroclaw_chat_history_v1:B', '{"messages":[]}');
  storage.setItem('zeroclaw_chat_history_v1:A', '{"messages":[]}');
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();

  await act(async () => { await mounted.context().removeSession('B'); });
  assert.equal(mounted.context().sessionId, 'A');
  assert.equal(runtime.sockets.length, 1);
  assert.equal(storage.getItem('zeroclaw_chat_history_v1:B'), null);

  await act(async () => { await mounted.context().removeSession('A'); });
  await settle();
  assert.equal(mounted.context().sessionId, 'C');
  assert.equal(mounted.context().hydrated, false);
  assert.equal(mounted.context().sessionPersistence, null);
  assert.equal(storage.getItem('zeroclaw_chat_history_v1:A'), null);
  assert.equal(runtime.sockets[1]?.sessionId, 'C');
  await unmount(mounted.renderer);
});

test('the gateway\'s plain 404 on DELETE surfaces as a status-bearing HttpError', async () => {
  missingSessions.add('gone');
  await assert.rejects(deleteSession('gone'), (err: unknown) => (
    err instanceof HttpError
    && !(err instanceof ApiError)
    && err.status === 404
    && err.message === 'API 404: {"error":"Session not found"}'
  ));
  assert.deepEqual(await deleteSession('present'), { deleted: true, session_id: 'present' });
});

test('deleting an active row the gateway no longer has is treated as deleted', async () => {
  // The picker lists the active conversation even when GET /api/sessions
  // lacks it (another client deleted it, or no turn is stored yet). Deleting
  // that row goes through the real wrapper and hits the real 404 contract.
  const runtime = new FakeSessionRuntime();
  runtime.mintedIds.push('C');
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  runtime.queueMessages('C', () => Promise.resolve(messagesResponse('C', true)));
  runtime.queueDelete('A', () => deleteSession('A'));
  missingSessions.add('A');
  storage.setItem('zeroclaw_chat_history_v1:A', '{"messages":[]}');
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();

  await act(async () => { await mounted.context().removeSession('A'); });
  await settle();
  assert.deepEqual(runtime.deleteCalls, ['A']);
  assert.equal(mounted.context().sessionId, 'C');
  assert.equal(storage.getItem('zeroclaw_chat_history_v1:A'), null);
  assert.equal(runtime.sockets[1]?.sessionId, 'C');
  await unmount(mounted.renderer);
});

test('a non-404 delete failure keeps the active row and its cache', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.mintedIds.push('C');
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  runtime.queueDelete('A', () => deleteSession('A'));
  deleteFailures.add('A');
  storage.setItem('zeroclaw_chat_history_v1:A', '{"messages":[]}');
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();

  await act(async () => {
    await assert.rejects(mounted.context().removeSession('A'), (err: unknown) => (
      err instanceof HttpError && err.status === 500
    ));
  });
  assert.equal(mounted.context().sessionId, 'A');
  assert.equal(storage.getItem('zeroclaw_chat_history_v1:A'), '{"messages":[]}');
  assert.equal(runtime.sockets.length, 1);
  await unmount(mounted.renderer);
});

test('a listing fetched before an active delete cannot resurrect the deleted row', async () => {
  // The picker refresh started by reopening the menu is still in flight when
  // the operator deletes the active row. The post-delete refresh must not
  // coalesce onto that pre-delete GET and report its rows as the newest.
  const runtime = new FakeSessionRuntime();
  runtime.mintedIds.push('C');
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  runtime.queueMessages('C', () => Promise.resolve(messagesResponse('C', true)));
  runtime.queueDelete('A', () => deleteSession('A'));
  const preDelete = new Deferred<Array<Record<string, unknown>>>();
  let listingCalls = 0;
  sessionsResponder = () => {
    listingCalls += 1;
    // 1: the mount-time load, resolved at once so rows A/B are on screen.
    // 2: the refresh started by reopening the picker, held open across the
    //    delete (the pre-delete snapshot). Later: the gateway's post-delete
    //    state.
    if (listingCalls === 1) return Promise.resolve(listedSessions);
    if (listingCalls === 2) return preDelete.promise;
    return Promise.resolve(listedSessions.filter((s) => s.session_id !== 'A'));
  };
  const mounted = await mountChat(runtime, true);
  await openSocket(runtime, 0);
  await settle();
  // Reopening the picker starts the refresh that is still in flight during
  // the delete, while the rows from the mount-time load remain clickable.
  const trigger = mounted.renderer.root.findAllByType('button')
    .find((button) => button.props.title === 'Conversations');
  assert.ok(trigger);
  await act(async () => { trigger.props.onClick(); });
  await settle();

  const deleteButton = mounted.renderer.root.findAllByType('button')
    .find((button) => button.props['aria-label'] === 'Delete conversation: First');
  assert.ok(deleteButton, 'active row A ("First") should expose a delete action');
  await act(async () => { deleteButton.props.onClick(); });
  const confirm = mounted.renderer.root.findAllByType('button')
    .find((button) => nodeText(button) === 'Delete');
  assert.ok(confirm);
  await act(async () => { await confirm.props.onClick(); });
  await settle();
  assert.equal(mounted.context().sessionId, 'C');
  assert.deepEqual(runtime.deleteCalls, ['A']);

  // Now the pre-delete listing lands, carrying the deleted row. The menu is
  // still open from the delete, so no new refresh starts: whatever the rows
  // show here is what the operator sees.
  await act(async () => { preDelete.resolve(listedSessions); });
  await settle();
  const rows = mounted.renderer.root.findAllByType('button')
    .map(nodeText)
    .filter((text) => /^(First|Second|Conversation C)/.test(text));
  assert.equal(rows.some((text) => text.startsWith('First')), false,
    `deleted row resurrected: ${rows.join(' | ')}`);
  assert.ok(rows.some((text) => text.startsWith('Second')));
  assert.ok(rows.some((text) => text.startsWith('Conversation C')));
  assert.ok(listingCalls >= 3, `post-delete refresh must issue a fresh listing request (calls: ${listingCalls})`);
  await unmount(mounted.renderer);
});

test('a late active delete cannot replace a newer selected session', async () => {
  const runtime = new FakeSessionRuntime();
  const deleteA = new Deferred<{ deleted: boolean }>();
  runtime.queueDelete('A', () => deleteA.promise);
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  runtime.queueMessages('B', () => Promise.resolve(messagesResponse('B', true, ['B survives'])));
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();

  const pendingDelete = mounted.context().removeSession('A');
  assert.equal(await goToSession(mounted, 'B'), true);
  await settle();
  await openSocket(runtime, 1);
  await settle();
  await act(async () => {
    deleteA.resolve({ deleted: true });
    await pendingDelete;
  });
  await settle();

  assert.equal(mounted.context().sessionId, 'B');
  assert.deepEqual(mounted.context().messages.map((message) => message.content), ['B survives']);
  assert.deepEqual(runtime.sockets.map((socket) => socket.sessionId), ['A', 'B']);
  await unmount(mounted.renderer);
});

test('a deferred inactive delete replaces the target if it becomes active', async () => {
  const runtime = new FakeSessionRuntime();
  const deleteB = new Deferred<{ deleted: boolean }>();
  const bHydration = new Deferred<SessionMessagesResponse>();
  const cHydration = new Deferred<SessionMessagesResponse>();
  runtime.mintedIds.push('C');
  runtime.queueDelete('B', () => deleteB.promise);
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  runtime.queueMessages('B', () => bHydration.promise);
  runtime.queueMessages('C', () => cHydration.promise);
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();

  const pendingDelete = mounted.context().removeSession('B');
  assert.equal(await goToSession(mounted, 'B'), true);
  await settle();
  assert.equal(mounted.context().sessionId, 'B');
  assert.equal(mounted.context().sessionPersistence, null);

  await act(async () => {
    deleteB.resolve({ deleted: true });
    await pendingDelete;
  });
  await settle();

  assert.equal(mounted.context().sessionId, 'C');
  assert.equal(mounted.context().sessionPersistence, null);
  assert.equal(storage.getItem('zeroclaw_active_session.ops'), 'C');
  assert.deepEqual(runtime.sockets.map((socket) => socket.sessionId), ['A', 'B', 'C']);
  await unmount(mounted.renderer);
});

test('a deferred delete replaces its target after an A to B to A round trip', async () => {
  const runtime = new FakeSessionRuntime();
  const deleteA = new Deferred<{ deleted: boolean }>();
  const secondAHydration = new Deferred<SessionMessagesResponse>();
  const cHydration = new Deferred<SessionMessagesResponse>();
  runtime.mintedIds.push('C');
  runtime.queueDelete('A', () => deleteA.promise);
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  runtime.queueMessages('B', () => Promise.resolve(messagesResponse('B', true)));
  runtime.queueMessages('A', () => secondAHydration.promise);
  runtime.queueMessages('C', () => cHydration.promise);
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();

  const pendingDelete = mounted.context().removeSession('A');
  assert.equal(await goToSession(mounted, 'B'), true);
  await settle();
  assert.equal(mounted.context().sessionPersistence, true);
  assert.equal(await goToSession(mounted, 'A'), true);
  await settle();
  assert.equal(mounted.context().sessionId, 'A');
  assert.equal(mounted.context().sessionPersistence, null);

  await act(async () => {
    deleteA.resolve({ deleted: true });
    await pendingDelete;
  });
  await settle();

  assert.equal(mounted.context().sessionId, 'C');
  assert.equal(mounted.context().sessionPersistence, null);
  assert.equal(storage.getItem('zeroclaw_active_session.ops'), 'C');
  assert.deepEqual(runtime.sockets.map((socket) => socket.sessionId), ['A', 'B', 'A', 'C']);
  await unmount(mounted.renderer);
});

test('composer drafts follow agent and session without crossing conversations', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  runtime.queueMessages('B', () => Promise.resolve(messagesResponse('B', true)));
  runtime.queueMessages('B', () => Promise.resolve(messagesResponse('B', true)));
  const mounted = await mountChat(runtime, true);
  await openSocket(runtime, 0);
  await settle();

  await typeInComposer(mounted.renderer, 'draft-A');
  assert.equal(mounted.drafts.get('agent-chat.ops.A'), 'draft-A');

  assert.equal(await goToSession(mounted, 'B'), true);
  await settle();
  await openSocket(runtime, 1);
  await settle();
  assert.equal(textarea(mounted.renderer).props.value, '');
  await typeInComposer(mounted.renderer, 'draft-B');

  assert.equal(await goToSession(mounted, 'A'), true);
  await settle();
  await openSocket(runtime, 2);
  await settle();
  assert.equal(textarea(mounted.renderer).props.value, 'draft-A');

  assert.equal(await goToSession(mounted, 'B'), true);
  await settle();
  await openSocket(runtime, 3);
  await settle();
  assert.equal(textarea(mounted.renderer).props.value, 'draft-B');
  await unmount(mounted.renderer);
});

test('the composer takes focus back when a turn ends, unless hidden or focus moved', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const mounted = await mountChat(runtime, true);
  await openSocket(runtime, 0);
  await settle();

  async function runTurn(reply: string): Promise<number> {
    await act(async () => { mounted.context().sendMessage(`ask ${reply}`); });
    assert.equal(textarea(mounted.renderer).props.disabled, true, 'locked during the turn');
    const before = composerFocusCalls;
    await act(async () => {
      runtime.sockets[0]!.emitMessage({ type: 'done', full_response: reply });
    });
    assert.equal(textarea(mounted.renderer).props.disabled, false, 'unlocked after the turn');
    return composerFocusCalls - before;
  }

  assert.equal(await runTurn('first'), 1, 'focus returns to the composer');

  fakeDocument.activeElement = { tagName: 'BUTTON' };
  try {
    assert.equal(await runTurn('second'), 0, 'focus the user moved elsewhere is kept');
  } finally {
    fakeDocument.activeElement = null;
  }

  composerVisible = false;
  try {
    assert.equal(await runTurn('third'), 0, 'a hidden pane does not take focus');
  } finally {
    composerVisible = true;
  }

  assert.equal(await runTurn('fourth'), 1);
  await unmount(mounted.renderer);
});

test('a per-socket conversation closed mid-turn gives the enabled composer its focus back', async () => {
  await withSession(scopedSession, async () => {
    const runtime = new FakeSessionRuntime();
    const mounted = await mountChat(runtime, true);
    const socket = await startConversation(mounted, runtime, 'hello', 'core-1');
    assert.equal(textarea(mounted.renderer).props.disabled, true, 'locked during the turn');
    const before = composerFocusCalls;

    await act(async () => { socket.emitClose(1006); });
    await settle();

    assert.equal(mounted.context().connected, false);
    assert.equal(mounted.context().startsConversationOnSend, true);
    assert.equal(textarea(mounted.renderer).props.disabled, false, 'usable without a socket');
    assert.equal(composerFocusCalls - before, 1, 'focus returns without reconnecting');
    assert.equal(runtime.sockets.length, 1, 'no new socket was opened for the focus');
    assert.equal(socket.connectCalls, 1);
    await unmount(mounted.renderer);
  });
});

test('a late close from the previous session socket cannot clear the active approval', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  runtime.queueMessages('B', () => Promise.resolve(messagesResponse('B', true)));
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();

  // A parks an approval, then the operator switches to B. The switch resets
  // A's transcript state, so A's approval is already gone before B is current.
  await act(async () => {
    runtime.sockets[0]!.emitMessage({
      type: 'approval_request', request_id: 'req-A', tool: 'shell', timeout_secs: 120,
    });
  });
  assert.equal(mounted.context().pendingApproval?.requestId, 'req-A');
  assert.equal(await goToSession(mounted, 'B'), true);
  await settle();
  assert.equal(mounted.context().pendingApproval, null);
  assert.equal(runtime.sockets[0]?.disconnectCalls, 1);

  await openSocket(runtime, 1);
  await act(async () => {
    runtime.sockets[1]!.emitMessage({
      type: 'approval_request', request_id: 'req-B', tool: 'shell', timeout_secs: 120,
    });
  });
  assert.equal(mounted.context().pendingApproval?.requestId, 'req-B');

  // The browser delivers A's close asynchronously, after B is current and has
  // its own approval parked. A owns nothing live any more; B's banner stays.
  await act(async () => { runtime.sockets[0]!.emitClose(1000); });
  assert.equal(mounted.context().pendingApproval?.requestId, 'req-B');

  // B's own close still drops B's approval: the gateway auto-denies the parked
  // request when the socket that carried it goes away.
  await act(async () => { runtime.sockets[1]!.emitClose(1006); });
  assert.equal(mounted.context().pendingApproval, null);
  await unmount(mounted.renderer);
});

test('questions queue, an answer goes out and the next one shows, the socket\'s close clears them', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();
  const socket = runtime.sockets[0]!;

  await act(async () => {
    socket.emitMessage({
      type: 'question_request',
      request_id: 'req-1',
      question: 'Which color?',
      choices: ['Red', 'Green'],
      timeout_secs: 300,
    });
    socket.emitMessage({ type: 'question_request', request_id: 'req-2', question: 'Name?' });
  });
  assert.deepEqual(mounted.context().pendingQuestions.map((q) => q.requestId), ['req-1', 'req-2']);

  await act(async () => { mounted.context().respondToQuestion('req-1', ['Green']); });
  assert.deepEqual(socket.questionResponses, [{ requestId: 'req-1', answers: ['Green'] }]);
  assert.deepEqual(mounted.context().pendingQuestions.map((q) => q.requestId), ['req-2']);

  await act(async () => { socket.emitClose(1006); });
  assert.deepEqual(mounted.context().pendingQuestions, []);
  await unmount(mounted.renderer);
});

test('session switch disconnects both the effect-owned and replacement sockets', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  runtime.queueMessages('B', () => Promise.resolve(messagesResponse('B', true)));
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();

  await act(async () => { mounted.context().clearAllMessages(); });
  await settle();
  assert.deepEqual(runtime.sockets.map((socket) => socket.sessionId), ['A', 'A']);

  assert.equal(await goToSession(mounted, 'B'), true);
  await settle();
  assert.ok(runtime.sockets[0]!.disconnectCalls > 0);
  assert.ok(runtime.sockets[1]!.disconnectCalls > 0);
  assert.equal(runtime.sockets[2]?.sessionId, 'B');

  await openSocket(runtime, 2);
  await act(async () => {
    runtime.sockets[1]!.emitOpen();
    runtime.sockets[1]!.emitMessage({ type: 'message', content: 'stale replacement' });
  });
  assert.equal(mounted.context().messages.some((message) =>
    message.content === 'stale replacement'), false);
  await unmount(mounted.renderer);
});

// ── Live composer telemetry and the message-flow group ──────────────────────
//
// This file owns the headless chat integration harness (a real AgentProvider
// over a fake socket, with AgentChatInner mounted), so the composer and
// message-flow wiring is exercised here rather than re-built elsewhere. The
// pure rules live in `lib/sessionStats.logic.test.ts` and
// `lib/messageFlow.logic.test.ts`; these cases pin the seam between them and
// the WebSocket handler, which no pure test can reach.

/** Every frame a gateway turn emits, in the order it emits them. */
function emitLiveTurn(
  socket: FakeSocket,
  options: { input: number; cached: number; output: number; tools: number },
): void {
  socket.emitMessage({ type: 'agent_start', session_id: socket.sessionId });
  socket.emitMessage({ type: 'thinking', content: 'let me look' });
  socket.emitMessage({ type: 'chunk', content: 'checking the file' });
  // `usage` closes the step, so the tool calls below attach to it.
  socket.emitMessage({
    type: 'usage',
    input_tokens: options.input,
    cached_input_tokens: options.cached,
    output_tokens: options.output,
  });
  for (let i = 0; i < options.tools; i++) {
    socket.emitMessage({ type: 'tool_call', id: `call_${i}`, name: 'shell', args: { i } });
    socket.emitMessage({ type: 'tool_result', id: `call_${i}`, name: 'shell', output: `out ${i}` });
  }
  socket.emitMessage({ type: 'chunk', content: 'the answer' });
  socket.emitMessage({ type: 'usage', input_tokens: options.input, output_tokens: options.output });
  socket.emitMessage({
    type: 'done',
    full_response: 'the answer',
    input_tokens: options.input * 2,
    output_tokens: options.output * 2,
    last_input_tokens: options.input,
    max_context_tokens: 1000,
    steps: 2,
    cached_input_tokens: options.cached,
  });
}

/**
 * Mount a chat with one open socket and a hydrated empty conversation.
 *
 * `toolActivity` stands in for the toolbar's Wrench toggle. The component reads
 * it from `localStorage` once, in a `useState` initializer, so the key is
 * written before the mount and cleared right after — otherwise the choice would
 * leak into the next case in this file.
 */
async function mountLiveChat(
  options: { toolActivity?: boolean } = {},
): Promise<{
  runtime: FakeSessionRuntime;
  mounted: MountedChat;
  socket: FakeSocket;
}> {
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  if (options.toolActivity) storage.setItem('zeroclaw_show_tool_activity', '1');
  const mounted = await mountChat(runtime, true);
  storage.removeItem('zeroclaw_show_tool_activity');
  await openSocket(runtime, 0);
  await settle();
  return { runtime, mounted, socket: runtime.sockets[0]! };
}

function renderedText(mounted: MountedChat): string {
  return nodeText(mounted.renderer.root);
}

/** The collapsed tool-group headers on screen — one per folded turn.
 *  Read as buttons, not as text: `nodeText` flattens the tree, so the count is
 *  the only thing that tells a folded turn from loose cards. */
function groupHeaders(mounted: MountedChat): ReactTestInstance[] {
  return mounted.renderer.root
    .findAllByType('button')
    .filter((button) => /tool calls · \d+ messages/.test(nodeText(button)));
}

function expandGroupButton(mounted: MountedChat): ReactTestInstance | undefined {
  return mounted.renderer.root
    .findAllByType('button')
    .find((button) => button.props['aria-label'] === 'Expand the tool-call trajectory');
}

test('the stats row recounts the message list and keeps token totals live', async () => {
  const { mounted, socket } = await mountLiveChat();
  assert.equal(mounted.context().liveStats.turns, 0);
  assert.equal(mounted.context().liveStats.steps, 0);
  assert.match(renderedText(mounted), /0 turns 0 steps/);

  // Tokens move on `usage` during the turn; turns/steps wait for bubbles in
  // the message list (user send + committed answer).
  await act(async () => {
    mounted.context().sendMessage('analyze this');
  });
  assert.equal(mounted.context().liveStats.turns, 1);
  assert.equal(mounted.context().liveStats.steps, 0);

  await act(async () => {
    socket.emitMessage({ type: 'agent_start', session_id: socket.sessionId });
    socket.emitMessage({
      type: 'usage',
      input_tokens: 17214,
      output_tokens: 32,
      cached_input_tokens: 1536,
    });
  });
  assert.equal(mounted.context().liveStats.turns, 1);
  assert.equal(mounted.context().liveStats.steps, 0);
  // No cumulative token segment: the row's rate needs streamed evidence
  // (≥200 tokens over ≥2s), and one `usage` frame supplies neither, so the
  // row carries counts and cache hit only.
  assert.equal(mounted.context().liveStats.rate, null);
  assert.doesNotMatch(renderedText(mounted), /17\.2K tok/);
  assert.doesNotMatch(renderedText(mounted), /tok\/s/);
  assert.match(renderedText(mounted), /cache hit 9%/);

  await act(async () => {
    socket.emitMessage({
      type: 'done',
      full_response: 'the answer',
      last_input_tokens: 17214,
      max_context_tokens: 1000,
      steps: 1,
      cached_input_tokens: 1536,
    });
  });
  const stats = mounted.context().liveStats;
  assert.deepEqual(
    {
      turns: stats.turns,
      steps: stats.steps,
      input: stats.input,
      output: stats.output,
      cached: stats.cached,
    },
    { turns: 1, steps: 1, input: 17214, output: 32, cached: 1536 },
  );
  // No text streamed, so the `usage` frame has no decode span to bill and the
  // meter keeps its (empty) reading; `done` snapshots it muted.
  assert.equal(stats.rateBilled, false);
  assert.equal(stats.rateMuted, true);
  assert.equal(stats.rate, null, 'no streamed evidence, so no rate to mute');
  assert.match(renderedText(mounted), /1 turns 1 steps/);
  await unmount(mounted.renderer);
});

test('a turn is built from frames alone: it adds no session request', async () => {
  // Composer acceptance 5, restated as message-flow acceptance 8. The row and
  // the trajectory are both derived from WebSocket frames the client already
  // receives, so the whole feature has to cost zero requests — measured here
  // rather than asserted by inspection.
  const { mounted, socket } = await mountLiveChat();

  // Proves the counter is wired: without this, a broken counter would let the
  // assertion below pass for the wrong reason.
  assert.equal(
    sessionRequests.length > 0,
    true,
    'opening a conversation lists sessions, as it does today',
  );

  sessionRequests = [];
  await act(async () => {
    mounted.context().sendMessage('analyze this');
  });
  await act(async () => {
    emitLiveTurn(socket, { input: 100, cached: 80, output: 10, tools: 3 });
  });
  await settle();

  assert.deepEqual(
    sessionRequests,
    [],
    'a full turn must not touch the REST surface',
  );
  await unmount(mounted.renderer);
});

test('a step with no tool calls stays its own step', async () => {
  // The step boundary is the `usage` frame (message-flow §8.5). If the view
  // instead waited for the next `tool_call` to close a step — the fallback the
  // plan calls unreliable — this turn would collapse into one step: the
  // intermediate reply would be welded onto the answer, and the turn would have
  // no trajectory to group at all.
  const { mounted, socket } = await mountLiveChat();
  await act(async () => {
    mounted.context().sendMessage('summarize');
  });
  await act(async () => {
    socket.emitMessage({ type: 'agent_start', session_id: socket.sessionId });
    socket.emitMessage({ type: 'chunk', content: 'let me think' });
    socket.emitMessage({ type: 'usage', input_tokens: 10, output_tokens: 2 });
    socket.emitMessage({ type: 'chunk', content: 'the answer' });
    socket.emitMessage({ type: 'usage', input_tokens: 20, output_tokens: 3 });
    socket.emitMessage({
      type: 'done',
      full_response: 'the answer',
      last_input_tokens: 20,
      max_context_tokens: 1000,
      steps: 2,
    });
  });
  await settle();

  const committed = mounted.context().messages.find((message) => message.segments);
  assert.ok(committed, 'two steps is a trajectory worth rendering');
  assert.equal(committed.segments!.steps.length, 1, 'the intermediate step survives');
  assert.equal(committed.segments!.steps[0]!.text, 'let me think');
  assert.equal(committed.content, 'the answer');
  await unmount(mounted.renderer);
});

test('the trajectory renders while the turn streams, expanded, and collapses on commit', async () => {
  // message-flow §5.4 / D1: the streaming view *is* the trajectory group, not a
  // flat bubble beside it. Expanded while the turn runs, collapsed once the
  // committed message takes over.
  const { mounted, socket } = await mountLiveChat({ toolActivity: true });
  await act(async () => {
    mounted.context().sendMessage('analyze this');
  });
  await act(async () => {
    socket.emitMessage({ type: 'agent_start', session_id: socket.sessionId });
    socket.emitMessage({ type: 'chunk', content: 'checking the file' });
    socket.emitMessage({ type: 'usage', input_tokens: 100, output_tokens: 10 });
    socket.emitMessage({ type: 'tool_call', id: 'call_1', name: 'shell', args: { i: 1 } });
  });
  await settle();

  const streaming = renderedText(mounted);
  assert.match(streaming, /1 tool calls · 1 messages/, `the live group has a header: ${streaming}`);
  // Expanded, so the body is in the tree at all — `ToolCallGroup` renders it
  // conditionally rather than hiding it with CSS.
  assert.match(streaming, /checking the file/, `the step is open: ${streaming}`);
  assert.equal(
    (streaming.match(/shell/g) ?? []).length,
    1,
    `the call renders once, not once in the group and once as a loose card: ${streaming}`,
  );

  await act(async () => {
    socket.emitMessage({ type: 'tool_result', id: 'call_1', name: 'shell', output: 'out 1' });
    socket.emitMessage({ type: 'chunk', content: 'the answer' });
    socket.emitMessage({ type: 'usage', input_tokens: 200, output_tokens: 20 });
    socket.emitMessage({
      type: 'done',
      full_response: 'the answer',
      last_input_tokens: 200,
      max_context_tokens: 1000,
      steps: 2,
    });
  });
  await settle();

  const committed = renderedText(mounted);
  assert.match(committed, /1 tool calls · 1 messages/, 'the header survives the commit');
  assert.equal(committed.includes('checking the file'), false, 'collapsed on commit');
  assert.match(committed, /the answer/);
  await unmount(mounted.renderer);
});

test('a tool-free turn streams without ever growing a group', async () => {
  // The answer-in-progress sits below the group, so the commonest turn of all
  // must not flash a `0 次工具调用` header on its way through.
  const { mounted, socket } = await mountLiveChat({ toolActivity: true });
  await act(async () => {
    mounted.context().sendMessage('hi');
  });
  await act(async () => {
    socket.emitMessage({ type: 'agent_start', session_id: socket.sessionId });
    socket.emitMessage({ type: 'chunk', content: 'hello' });
  });
  await settle();
  assert.match(renderedText(mounted), /hello/, 'the text streams in the bubble');
  assert.equal(/tool calls/.test(renderedText(mounted)), false, 'and no empty group');
  await unmount(mounted.renderer);
});

test('the composer carries the ring, and the linear context bar is gone', async () => {
  // P4 check 1. The ring is the bar's replacement, so "one is present" and
  // "the other is absent" are two readings of the same fact.
  const { mounted, socket } = await mountLiveChat();
  const findRing = () => mounted.renderer.root
    .findAllByType('button')
    .find((button) => button.props['aria-label'] === 'Context usage')!;

  assert.equal(findRing().findAllByType('circle').length, 1, 'track only');

  await act(async () => {
    findRing().props.onClick();
  });
  assert.equal(findRing().props['aria-expanded'], true, 'opens on click');
  const empty = renderedText(mounted);
  assert.match(empty, /used 0/);
  assert.match(empty, /limit —/, 'an unreported window says so instead of guessing');
  assert.equal(/% used/.test(empty), false, 'and no percentage without a window');

  // Let the gateway report a window: the ring fills and the panel gains the
  // percentage it withheld. The values are the `done` frame's, which the ring
  // shares with the rest of the context meter rather than fetching its own.
  await act(async () => {
    socket.emitMessage({
      type: 'done',
      full_response: 'hi',
      last_input_tokens: 250,
      max_context_tokens: 1000,
      steps: 1,
    });
  });
  const filled = renderedText(mounted);
  assert.equal(findRing().findAllByType('circle').length, 2, 'track plus fill');
  assert.match(filled, /used 250/);
  assert.match(filled, /limit 1,000/);
  assert.match(filled, /25% used/);
  await unmount(mounted.renderer);
});

test('the row never renders a dollar figure or NaN', async () => {
  const { mounted, socket } = await mountLiveChat();
  await act(async () => {
    mounted.context().sendMessage('hi');
  });
  await act(async () => {
    socket.emitMessage({ type: 'agent_start', session_id: socket.sessionId });
    // A step whose provider reported nothing at all.
    socket.emitMessage({ type: 'usage' });
    socket.emitMessage({ type: 'done', full_response: 'hi', steps: 1 });
  });
  const text = renderedText(mounted);
  assert.match(text, /1 turns 1 steps/);
  assert.equal(text.includes('$'), false, 'production models are unpriced — no cost segment');
  assert.equal(/NaN|Infinity/.test(text), false);
  assert.match(text, /cache hit 0%/, 'no input reported still shows 0%, not a hidden segment');
  await unmount(mounted.renderer);
});

test('a cancelled turn still keeps tokens; turns/steps follow the list', async () => {
  const { mounted, socket } = await mountLiveChat();
  await act(async () => {
    mounted.context().sendMessage('cancel me');
  });
  await act(async () => {
    socket.emitMessage({ type: 'agent_start', session_id: socket.sessionId });
    socket.emitMessage({
      type: 'usage',
      input_tokens: 120,
      output_tokens: 7,
      cached_input_tokens: 64,
    });
    socket.emitMessage({
      type: 'aborted',
      input_tokens: 120,
      output_tokens: 7,
      cached_input_tokens: 64,
      steps: 1,
    });
  });
  const stats = mounted.context().liveStats;
  // Abort commits the interrupted-marker bubble (the gateway persists the same
  // marker), so it counts as a step; the user bubble remains.
  assert.equal(stats.turns, 1);
  assert.equal(stats.steps, 1);
  assert.match(renderedText(mounted), /\[interrupted by user\]/);
  assert.equal(stats.input, 120);
  assert.equal(stats.cached, 64);
  await unmount(mounted.renderer);
});

test('a trim resets tokens; turns/steps follow the cut list', async () => {
  const { runtime, mounted, socket } = await mountLiveChat();
  await act(async () => {
    mounted.context().sendMessage('keep me');
  });
  await act(async () => {
    socket.emitMessage({ type: 'agent_start', session_id: socket.sessionId });
    socket.emitMessage({ type: 'usage', input_tokens: 100, output_tokens: 5 });
    socket.emitMessage({ type: 'done', full_response: 'ok', steps: 1 });
  });
  assert.equal(mounted.context().liveStats.turns, 1);
  assert.equal(mounted.context().liveStats.steps, 1);
  assert.equal(mounted.context().liveStats.input, 100);

  // Trim clears live token totals and cuts the list locally by user-turn
  // boundary. No response is queued on purpose: a frame that re-read the store
  // would land on the empty default and drop the kept answer with it, so the
  // turn/step counts below are what tell the two implementations apart.
  await act(async () => {
    socket.emitMessage({
      type: 'history_trimmed',
      dropped_messages: 4,
      kept_turns: 1,
      reason: 'budget',
    });
  });
  await settle();
  assert.equal(mounted.context().liveStats.input, 0);
  assert.equal(mounted.context().liveStats.turns, 1, 'kept user bubble still counts');
  assert.equal(mounted.context().liveStats.steps, 1, 'and the kept turn keeps its answer');
  assert.match(renderedText(mounted), /1 turns 1 steps/);

  runtime.queueMessages('B', () => Promise.resolve(messagesResponse('B', true)));
  assert.equal(await goToSession(mounted, 'B'), true);
  await settle();
  assert.equal(mounted.context().liveStats.turns, 0);
  assert.equal(mounted.context().liveStats.steps, 0);
  await unmount(mounted.renderer);
});

test('a trim cuts the transcript locally, so committed turns stay folded', async () => {
  const { runtime, mounted, socket } = await mountLiveChat({ toolActivity: true });

  // Two turns watched live: each commits with a trajectory, so each folds.
  for (const prompt of ['first turn', 'second turn']) {
    await act(async () => { mounted.context().sendMessage(prompt); });
    await act(async () => {
      emitLiveTurn(socket, { input: 100, cached: 80, output: 10, tools: 2 });
    });
    await settle();
  }
  assert.equal(groupHeaders(mounted).length, 2, 'both committed turns fold');

  // The trap: this response carries no tool data at all. A frame that rebuilt
  // the list from the store would therefore strip the surviving turn's
  // trajectory and turn its folded group back into loose cards.
  const callsBefore = runtime.messageCalls.length;
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true, ['the answer'])));

  await act(async () => {
    socket.emitMessage({
      type: 'history_trimmed',
      dropped_messages: 4,
      kept_turns: 1,
      reason: 'budget',
      tokens_after: 4200,
    });
  });
  await settle();

  assert.equal(
    runtime.messageCalls.length,
    callsBefore,
    'the frame cuts locally — it must not re-read the store',
  );
  assert.equal(mounted.context().contextInputTokens, 4200, 'tokens_after still lands');
  assert.equal(
    mounted.context().contextInputSource,
    'estimate',
    'the post-trim number is a fresh raw estimate, not the anchor that priced the dropped rows',
  );
  assert.equal(
    groupHeaders(mounted).length,
    1,
    'the kept turn is still folded; the dropped one took its group with it',
  );

  const text = renderedText(mounted);
  assert.equal(text.includes('first turn'), false, 'the dropped turn is off the screen');
  assert.match(text, /2 tool calls · 1 messages/, 'and the kept turn kept its own header');
  assert.equal(text.includes('out 0'), false, 'still collapsed, so its body is not rendered');
  assert.match(text, /History trimmed/);

  // Expanding proves the group holds the live trajectory, not a rebuilt shadow.
  const expand = expandGroupButton(mounted);
  assert.ok(expand, 'the folded group still offers to expand');
  await act(async () => { expand!.props.onClick(); });
  const expanded = renderedText(mounted);
  for (const piece of ['let me look', 'checking the file', 'out 0', 'out 1']) {
    assert.ok(expanded.includes(piece), `expanded group holds ${piece}`);
  }
  await unmount(mounted.renderer);
});

test('the meter follows the assembled estimate, then the provider measurement', async () => {
  const { mounted, socket } = await mountLiveChat();
  await act(async () => {
    mounted.context().sendMessage('hello');
  });

  // Pre-dispatch: the assembled request size moves the meter before any call
  // returns, so a long turn does not sit on the previous turn's number.
  await act(async () => {
    socket.emitMessage({
      type: 'context_usage',
      input_tokens: 9000,
      input_tokens_source: 'estimate',
      max_context_tokens: 8000,
      effective_context_window: 10000,
    });
  });
  await settle();
  assert.equal(mounted.context().contextInputTokens, 9000, 'the assembled estimate lands');
  assert.equal(mounted.context().contextInputSource, 'estimate', 'pre-dispatch size is labelled estimate');

  // The provider's own count replaces it mid-turn, without waiting for `done`.
  await act(async () => {
    socket.emitMessage({ type: 'usage', input_tokens: 8123, output_tokens: 12 });
  });
  await settle();
  assert.equal(
    mounted.context().contextInputTokens,
    8123,
    'a provider measurement supersedes the estimate',
  );
  assert.equal(
    mounted.context().contextInputSource,
    'provider',
    'the usage frame re-labels the meter provider',
  );

  // The next turn starts from the last provider measurement anchored on the
  // unchanged prefix: the meter moves UP, and the label says `calibrated`.
  await act(async () => {
    socket.emitMessage({
      type: 'context_usage',
      input_tokens: 26033,
      input_tokens_source: 'calibrated',
    });
  });
  await settle();
  assert.equal(mounted.context().contextInputTokens, 26033, 'the anchored number moves the meter');
  assert.equal(
    mounted.context().contextInputSource,
    'calibrated',
    'a provider-anchored number never renders as provider',
  );

  // The billing numbers stay provider-driven: a calibrated meter number
  // moves the ring, not the cost stats.
  assert.equal(
    mounted.context().liveStats.input,
    8123,
    'the meter label change must not feed the billing stats',
  );

  // `done` stays authoritative for the turn and reports the same number here.
  await act(async () => {
    socket.emitMessage({ type: 'done', full_response: 'ok', last_input_tokens: 8123 });
  });
  await settle();
  assert.equal(mounted.context().contextInputTokens, 8123);
  await unmount(mounted.renderer);
});

test('a frame with no label reads as estimate', async () => {
  const { mounted, socket } = await mountLiveChat();
  await act(async () => {
    mounted.context().sendMessage('hello');
  });
  await act(async () => {
    socket.emitMessage({ type: 'context_usage', input_tokens: 1200, max_context_tokens: 8000 });
  });
  await settle();
  assert.equal(mounted.context().contextInputTokens, 1200);
  assert.equal(
    mounted.context().contextInputSource,
    'estimate',
    'a frame without a label reads as estimate, not provider',
  );
  await unmount(mounted.renderer);
});

test('a live turn renders one group holding its trajectory, answer outside it', async () => {
  const { mounted, socket } = await mountLiveChat({ toolActivity: true });
  await act(async () => {
    mounted.context().sendMessage('analyze this');
  });
  await act(async () => {
    emitLiveTurn(socket, { input: 100, cached: 80, output: 10, tools: 3 });
  });
  await settle();

  const text = renderedText(mounted);
  // One step made all three calls, and that step carries the turn's thinking
  // and text — so the group holds one message. The final step is the answer, so
  // it sits outside the group and is not counted.
  assert.match(text, /3 tool calls · 1 messages/, 'one collapsed group for the whole turn');
  assert.match(text, /the answer/, 'the final answer renders below the group');

  // The group carries the trajectory, so the turn's calls appear once, not
  // twice: the loose cards are absorbed by it.
  const committed = mounted.context().messages.find((message) => message.segments);
  assert.ok(committed, 'the committed turn carries its trajectory');
  assert.equal(committed.segments!.steps.length, 1, 'one step made all three calls');
  assert.equal(committed.segments!.steps[0]!.toolCalls.length, 3);
  assert.deepEqual(
    committed.segments!.steps[0]!.toolCalls.map((call) => call.output),
    ['out 0', 'out 1', 'out 2'],
  );
  assert.equal(committed.content, 'the answer');

  // P4 check 3's ordering claim: expanding shows each step's thinking, then its
  // text, then its cards — the order the frames arrived in.
  const header = mounted.renderer.root
    .findAllByType('button')
    .find((button) => button.props['aria-label'] === 'Expand the tool-call trajectory');
  assert.ok(header, 'the collapsed group offers to expand');
  await act(async () => {
    header!.props.onClick();
  });
  const expanded = renderedText(mounted);
  const order = ['let me look', 'checking the file', 'out 0', 'out 1', 'out 2', 'the answer']
    .map((needle) => expanded.indexOf(needle));
  assert.equal(order.includes(-1), false, `every piece renders once expanded: ${expanded}`);
  assert.deepEqual(order, [...order].sort((a, b) => a - b), 'thinking, text and cards in order');
  await unmount(mounted.renderer);
});

test('with tool activity hidden the group goes with it, and the answer stays', async () => {
  // The toolbar toggle is the product's existing call — "tool execution is
  // plumbing, not chat" — and the group *is* tool activity: its header counts
  // calls and its body holds the cards. So it follows the toggle. What must
  // survive is the answer, which is the turn's record.
  const { mounted, socket } = await mountLiveChat();
  await act(async () => {
    mounted.context().sendMessage('analyze this');
  });
  await act(async () => {
    emitLiveTurn(socket, { input: 100, cached: 80, output: 10, tools: 3 });
  });
  await settle();

  const text = renderedText(mounted);
  assert.equal(/tool calls/.test(text), false, 'no header while tool activity is off');
  assert.equal(text.includes('out 0'), false, 'and no loose cards standing in for it');
  assert.match(text, /the answer/);
  // The trajectory is still captured — the toggle is a render-time filter, so
  // turning it on reveals this turn's steps retroactively.
  assert.ok(mounted.context().messages.some((message) => message.segments));
  await unmount(mounted.renderer);
});

test('a turn with no tool calls renders as a plain bubble, with no empty group', async () => {
  const { mounted, socket } = await mountLiveChat();
  await act(async () => {
    mounted.context().sendMessage('hi');
  });
  await act(async () => {
    socket.emitMessage({ type: 'agent_start', session_id: socket.sessionId });
    socket.emitMessage({ type: 'chunk', content: 'hello' });
    socket.emitMessage({ type: 'usage', input_tokens: 10, output_tokens: 2 });
    socket.emitMessage({ type: 'done', full_response: 'hello', steps: 1 });
  });
  await settle();
  assert.equal(/tool calls/.test(renderedText(mounted)), false);
  assert.equal(mounted.context().messages.some((message) => message.segments), false);
  await unmount(mounted.renderer);
});

test('a hydrated conversation folds each tool turn into one collapsed group', async () => {
  // Reloaded rows carry no live trajectory: the group is derived from the
  // bubbles, and the cards never render loose.
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () =>
    Promise.resolve({
      session_id: 'A',
      session_persistence: true,
      messages: [
        row({ id: 1, turn: 1, kind: 'user', content: 'earlier prompt' }),
        row({ id: 2, turn: 1, kind: 'step', content: 'looking around' }),
        row({ id: 3, turn: 1, kind: 'tool_call', content: '{}', tool_name: 'shell', tool_call_id: 'c1' }),
        row({ id: 4, turn: 1, kind: 'tool_result', content: null, content_bytes: 8, tool_name: 'shell', tool_call_id: 'c1' }),
        row({ id: 5, turn: 1, kind: 'assistant', content: 'the final answer' }),
      ],
    }),
  );
  runtime.storedRows.set(4, row({ id: 4, turn: 1, kind: 'tool_result', content: 'tool out', content_bytes: 8 }));
  storage.setItem('zeroclaw_show_tool_activity', '1');
  const mounted = await mountChat(runtime, true);
  storage.removeItem('zeroclaw_show_tool_activity');
  await openSocket(runtime, 0);
  await settle();

  const collapsed = renderedText(mounted);
  assert.match(collapsed, /1 tool calls · 1 messages/);
  assert.match(collapsed, /the final answer/);
  assert.equal(collapsed.includes('looking around'), false, 'narration sits inside the group');
  assert.deepEqual(runtime.getMessageCalls, [], 'no output is fetched while the group is folded');

  // Expanding the group fetches the output its card only references.
  const expand = expandGroupButton(mounted);
  assert.ok(expand);
  await act(async () => { expand!.props.onClick(); });
  await settle();
  assert.deepEqual(runtime.getMessageCalls, [{ sessionId: 'A', messageId: 4 }]);
  assert.match(renderedText(mounted), /tool out/);
  await unmount(mounted.renderer);
});

// ── Deleting a committed turn ───────────────────────────────────────────────

/** Turn 1 used a tool; `answered` decides whether it ended with an answer
 *  (a `turn` block) or without one (a `group` block). Turn 2 is tool-free. */
function twoTurnTranscript(answered: boolean): SessionMessagesResponse {
  return {
    session_id: 'A',
    session_persistence: true,
    messages: [
      row({ id: 1, turn: 1, kind: 'user', content: 'first prompt' }),
      row({ id: 2, turn: 1, kind: 'step', content: 'looking around' }),
      row({ id: 3, turn: 1, kind: 'tool_call', content: '{}', tool_name: 'shell', tool_call_id: 'c1' }),
      row({ id: 4, turn: 1, kind: 'tool_result', content: null, content_bytes: 3, tool_name: 'shell', tool_call_id: 'c1' }),
      ...(answered ? [row({ id: 5, turn: 1, kind: 'assistant', content: 'first answer' })] : []),
      row({ id: 6, turn: 2, kind: 'user', content: 'second prompt' }),
      row({ id: 7, turn: 2, kind: 'assistant', content: 'second answer' }),
    ],
  };
}

async function mountTranscript(
  runtime: FakeSessionRuntime,
  transcript: SessionMessagesResponse,
): Promise<MountedChat> {
  runtime.queueMessages('A', () => Promise.resolve(transcript));
  storage.setItem('zeroclaw_show_tool_activity', '1');
  const mounted = await mountChat(runtime, true);
  storage.removeItem('zeroclaw_show_tool_activity');
  await openSocket(runtime, 0);
  await settle();
  return mounted;
}

function labelled(mounted: MountedChat, label: string): ReactTestInstance[] {
  return mounted.renderer.root
    .findAllByType('button')
    .filter((button) => button.props['aria-label'] === label);
}

async function click(button: ReactTestInstance | undefined): Promise<void> {
  assert.ok(button);
  await act(async () => { button.props.onClick(); });
  await settle();
}

const turnsLeft = (mounted: MountedChat) =>
  [...new Set(mounted.context().messages.map((m) => m.turn))];

test('deleting a tool turn from its group removes the whole turn here and on the server', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountTranscript(runtime, twoTurnTranscript(false));
  // Block order: turn 1's prompt, its group, turn 2's prompt, its answer.
  const buttons = labelled(mounted, 'Delete turn');
  assert.equal(buttons.length, 4, 'every committed block offers the turn delete');
  assert.equal(labelled(mounted, 'Delete message').length, 0);

  await click(buttons[1]);

  assert.deepEqual(runtime.deleteTurnCalls, [{ sessionId: 'A', turn: 1 }]);
  assert.deepEqual(
    mounted.context().messages.map((m) => m.content),
    ['second prompt', 'second answer'],
  );
  const text = renderedText(mounted);
  assert.equal(/first prompt|tool calls/.test(text), false, `no residue: ${text}`);
  await unmount(mounted.renderer);
});

test('deleting a tool-free turn from its answer removes the prompt too', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountTranscript(runtime, twoTurnTranscript(true));
  // Block order: turn 1's prompt, its turn block, turn 2's prompt, its answer.
  const buttons = labelled(mounted, 'Delete turn');
  assert.equal(buttons.length, 4);

  await click(buttons[3]);

  assert.deepEqual(runtime.deleteTurnCalls, [{ sessionId: 'A', turn: 2 }]);
  assert.deepEqual(turnsLeft(mounted), [1]);
  assert.equal(/second (prompt|answer)/.test(renderedText(mounted)), false);
  await unmount(mounted.renderer);
});

test('deleting from a prompt bubble removes its whole turn; an unnumbered prompt deletes alone', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountTranscript(runtime, twoTurnTranscript(true));

  await click(labelled(mounted, 'Delete turn')[0]);

  assert.deepEqual(runtime.deleteTurnCalls, [{ sessionId: 'A', turn: 1 }]);
  assert.deepEqual(turnsLeft(mounted), [2]);

  // A turn the gateway did not number: its bubbles delete one at a time,
  // locally.
  const socket = runtime.sockets[0]!;
  await act(async () => { mounted.context().sendMessage('unsaved prompt'); });
  await act(async () => {
    socket.emitMessage({ type: 'agent_start', session_id: 'A' });
    socket.emitMessage({ type: 'chunk', content: 'unsaved answer' });
    socket.emitMessage({ type: 'done', full_response: 'unsaved answer' });
  });
  await settle();
  const bubbleDeletes = labelled(mounted, 'Delete message');
  assert.equal(bubbleDeletes.length, 2, 'the unnumbered prompt and answer');

  await click(bubbleDeletes[0]);

  assert.deepEqual(runtime.deleteTurnCalls, [{ sessionId: 'A', turn: 1 }]);
  assert.deepEqual(
    mounted.context().messages.map((m) => m.content),
    ['second prompt', 'second answer', 'unsaved answer'],
  );
  await unmount(mounted.renderer);
});

test('a failed turn delete keeps the turn and says so; a 404 counts as deleted', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountTranscript(runtime, twoTurnTranscript(true));
  const before = mounted.context().messages;
  runtime.queueDeleteTurn('A', 1, () =>
    Promise.reject(new HttpError(500, '{"error":"boom"}')));

  await click(labelled(mounted, 'Delete turn')[0]);

  assert.equal(mounted.context().messages, before, 'nothing removed');
  assert.equal(mounted.context().error, 'Failed to delete the turn.');

  runtime.queueDeleteTurn('A', 1, () =>
    Promise.reject(new HttpError(404, '{"error":"Turn not found"}')));
  await click(labelled(mounted, 'Delete turn')[0]);

  assert.deepEqual(turnsLeft(mounted), [2]);
  await unmount(mounted.renderer);
});

test('the streaming turn offers no delete; once committed with a number it deletes whole', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountTranscript(runtime, {
    session_id: 'A',
    session_persistence: true,
    messages: [
      row({ id: 1, turn: 1, kind: 'user', content: 'first prompt' }),
      row({ id: 2, turn: 1, kind: 'assistant', content: 'first answer' }),
    ],
  });
  const socket = runtime.sockets[0]!;
  await act(async () => { mounted.context().sendMessage('analyze this'); });
  await act(async () => {
    socket.emitMessage({ type: 'agent_start', session_id: 'A' });
    socket.emitMessage({ type: 'chunk', content: 'checking the file' });
    socket.emitMessage({ type: 'tool_call', id: 'call_1', name: 'shell', args: {} });
  });
  await settle();

  assert.equal(labelled(mounted, 'Delete turn').length, 2, 'only the committed turn');
  assert.equal(labelled(mounted, 'Delete message').length, 0, 'nothing on the streaming one');
  const streaming = mounted.context().messages.filter((m) => m.turn === undefined);
  assert.ok(streaming.length > 0);
  for (const message of streaming) {
    await act(async () => { await mounted.context().deleteTurn(message.id); });
  }
  assert.deepEqual(runtime.deleteTurnCalls, []);

  await act(async () => {
    socket.emitMessage({ type: 'tool_result', id: 'call_1', name: 'shell', output: 'out' });
    socket.emitMessage({ type: 'done', full_response: '', turn: 2 });
  });
  await settle();
  const buttons = labelled(mounted, 'Delete turn');
  assert.equal(buttons.length, 4, 'the committed live turn now offers it too');

  await click(buttons[3]);

  assert.deepEqual(runtime.deleteTurnCalls, [{ sessionId: 'A', turn: 2 }]);
  assert.deepEqual(
    mounted.context().messages.map((m) => m.content),
    ['first prompt', 'first answer'],
    'the loose cards and the trajectory carrier went with it',
  );
  await unmount(mounted.renderer);
});

test('without stored transcripts a committed turn offers no delete', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountTranscript(runtime, messagesResponse('A', false));
  const socket = runtime.sockets[0]!;
  await act(async () => { mounted.context().sendMessage('analyze this'); });
  await act(async () => {
    socket.emitMessage({ type: 'agent_start', session_id: 'A' });
    socket.emitMessage({ type: 'tool_call', id: 'call_1', name: 'shell', args: {} });
    socket.emitMessage({ type: 'tool_result', id: 'call_1', name: 'shell', output: 'out' });
    socket.emitMessage({ type: 'chunk', content: 'the answer' });
    socket.emitMessage({ type: 'done', full_response: 'the answer', turn: 1 });
  });
  await settle();

  assert.match(renderedText(mounted), /1 tool calls/, 'the turn committed as a turn block');
  assert.equal(labelled(mounted, 'Delete turn').length, 0);
  assert.equal(labelled(mounted, 'Delete message').length, 1, 'the prompt bubble only');
  await unmount(mounted.renderer);
});

test('hydration loads twenty turns and offers earlier ones only past turn 1', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () =>
    Promise.resolve({
      session_id: 'A',
      session_persistence: true,
      messages: [
        row({ id: 10, turn: 3, kind: 'user', content: 'third' }),
        row({ id: 11, turn: 3, kind: 'assistant', content: 'answer three' }),
        row({ id: 12, turn: 4, kind: 'user', content: 'fourth' }),
        row({ id: 13, turn: 4, kind: 'assistant', content: 'answer four' }),
      ],
    }),
  );
  runtime.queueMessages('A', () =>
    Promise.resolve({
      session_id: 'A',
      session_persistence: true,
      messages: [
        row({ id: 1, turn: 1, kind: 'user', content: 'first' }),
        row({ id: 2, turn: 1, kind: 'assistant', content: 'answer one' }),
      ],
    }),
  );
  const mounted = await mountChat(runtime, true);
  await openSocket(runtime, 0);
  await settle();

  assert.deepEqual(runtime.messageOptions[0], { sessionId: 'A', options: { turns: 20 } });
  assert.equal(mounted.context().hasEarlierTurns, true);
  assert.ok(
    mounted.renderer.root.findAllByType('button')
      .some((button) => button.props['aria-label'] === 'Load earlier turns'),
  );

  await act(async () => { await mounted.context().loadEarlierTurns(); });
  await settle();
  assert.deepEqual(runtime.messageOptions[1], {
    sessionId: 'A',
    options: { beforeTurn: 3, turns: 20 },
  });
  assert.deepEqual(
    mounted.context().messages.map((m) => m.content),
    ['first', 'answer one', 'third', 'answer three', 'fourth', 'answer four'],
  );
  // Turn 1 is on screen: there is nothing earlier, so no button either.
  assert.equal(mounted.context().hasEarlierTurns, false);
  assert.equal(
    mounted.renderer.root.findAllByType('button')
      .some((button) => button.props['aria-label'] === 'Load earlier turns'),
    false,
  );
  await unmount(mounted.renderer);
});

test('terminal frames stamp the turn onto the finished turn', async () => {
  const { mounted, socket } = await mountLiveChat();
  await act(async () => {
    mounted.context().sendMessage('numbered');
  });
  await act(async () => {
    socket.emitMessage({ type: 'chunk', content: 'the answer' });
    socket.emitMessage({ type: 'done', full_response: 'the answer', turn: 7 });
  });
  await settle();
  const messages = mounted.context().messages;
  const user = messages.find((m) => m.role === 'user' && m.content === 'numbered');
  const answer = messages.find((m) => m.role === 'agent' && m.content === 'the answer');
  assert.equal(user?.turn, 7);
  assert.equal(answer?.turn, 7);
  await unmount(mounted.renderer);
});

// ── Live throughput meter ───────────────────────────────────────────────────
//
// The composer row's `X tok/s` segment comes only from WebSocket frames. The
// meter's evidence gate (≥1s of arrivals in a 3s window) and the 1Hz publisher
// both key on wall time, so the fake clock owns `Date` and the ticker's
// `setInterval` together: one `tick()` advances the stream, the gate, and the
// publish cycle. `setTimeout` stays real, so `settle()` keeps working.

const RATE_CHUNK = 'word '.repeat(24); // ~30 estimated tokens per frame.

function rateReading(mounted: MountedChat): { rate: number | null; rateMuted: boolean; rateBilled: boolean } {
  const { rate, rateMuted, rateBilled } = mounted.context().liveStats;
  return { rate, rateMuted, rateBilled };
}

/** The rendered rate segment's own props: its dimming and its `est` flag. */
function rateSegment(mounted: MountedChat): { style?: { color?: string; opacity?: number } | undefined; title?: string } | undefined {
  const matches = mounted.renderer.root
    .findAllByType('span')
    .filter((instance) => /tok\/s/.test(nodeText(instance)));
  // Tree order is outermost-first, so the last match is the segment span itself.
  return matches.length > 0
    ? matches[matches.length - 1]!.props as { style?: { color?: string; opacity?: number } | undefined; title?: string }
    : undefined;
}

/** `frames` content frames, `spacingMs` of faked clock between each. */
async function streamFrames(
  socket: FakeSocket,
  type: 'chunk' | 'thinking',
  frames: number,
  spacingMs: number,
): Promise<void> {
  for (let i = 0; i < frames; i += 1) {
    await act(async () => {
      mock.timers.tick(spacingMs);
      socket.emitMessage({ type, content: RATE_CHUNK });
    });
  }
}

/** One cycle of the 1Hz ticker: the fake clock fires the mocked `setInterval`. */
async function publishOnce(): Promise<void> {
  await act(async () => {
    mock.timers.tick(1000);
  });
}

test('the composer rate ignores silent prefill, bills decode speed on usage, holds, and mutes at the terminal', async () => {
  const { mounted, socket } = await mountLiveChat();
  mock.timers.enable({ apis: ['Date', 'setInterval'] });

  await act(async () => {
    mounted.context().sendMessage('analyze this');
  });
  await act(async () => {
    socket.emitMessage({ type: 'agent_start', session_id: socket.sessionId });
  });
  assert.deepEqual(
    rateReading(mounted),
    { rate: null, rateMuted: false, rateBilled: false },
    'a new turn starts the meter clean',
  );

  // A minute of silent prefill (an expired prompt cache) yields no reading.
  await act(async () => {
    mock.timers.tick(60_000);
  });
  await publishOnce();
  assert.equal(mounted.context().liveStats.rate, null, 'silence is not a reading');

  // Two frames 500ms apart span less than the 1s gate: no segment, and no
  // `0 tok/s` placeholder.
  await streamFrames(socket, 'chunk', 2, 500);
  assert.equal(mounted.context().liveStats.rate, null, 'below the gate there is no reading');
  assert.doesNotMatch(renderedText(mounted), /tok\/s/);

  // Past the gate the 1Hz ticker publishes the windowed speed: 30 tokens per
  // 500ms, undragged by the prefill.
  await streamFrames(socket, 'chunk', 6, 500);
  await publishOnce();
  const live = mounted.context().liveStats.rate;
  assert.ok(live !== null && live > 55 && live < 65, `the streamed speed reads ${live}`);
  assert.equal(rateSegment(mounted)?.style?.color, 'var(--pc-meter-sky)', 'the band colors the reading');
  assert.equal(rateSegment(mounted)?.style?.opacity, undefined, 'an active reading is not dimmed');

  await act(async () => {
    mock.timers.tick(200);
    socket.emitMessage({ type: 'usage', input_tokens: 900, output_tokens: 300 });
  });
  const billed = mounted.context().liveStats;
  assert.equal(billed.rateBilled, true, 'the usage frame bills the reading');
  // First streamed token at prefill + 500ms; usage 4.7s later.
  assert.ok(billed.rate !== null && Math.abs(billed.rate - 300 / 4.7) < 0.5,
    `usage bills output tokens over the decode span (${billed.rate})`);
  assert.equal(rateSegment(mounted)?.title, undefined, 'a billed reading carries no est flag');
  assert.match(renderedText(mounted), /cache hit \d+% · \d+(?:\.\d+)? tok\/s/,
    'the rate sits after cache hit, so the counts prefix never shifts');

  // A stall holds the reading instead of decaying it.
  await act(async () => {
    mock.timers.tick(10_000);
  });
  await publishOnce();
  const held = mounted.context().liveStats;
  assert.equal(held.rate, billed.rate, 'silence holds the reading');
  assert.equal(held.rateMuted, false);

  await act(async () => {
    mock.timers.tick(100);
    socket.emitMessage({ type: 'done', full_response: 'the answer', steps: 1 });
  });
  const terminal = mounted.context().liveStats;
  assert.equal(terminal.rateMuted, true);
  assert.ok(terminal.rate !== null && Math.abs(terminal.rate - (billed.rate ?? 0)) < 0.01,
    'the terminal keeps the last reading on screen');
  assert.equal(rateSegment(mounted)?.style?.color, 'var(--pc-meter-sky)',
    'the retained reading keeps its band color');
  assert.equal(rateSegment(mounted)?.style?.opacity, 0.6, 'the retained reading is dimmed');
  assert.match(renderedText(mounted), /cache hit \d+% · \d+(?:\.\d+)? tok\/s/,
    'the retained reading keeps its tail position after cache hit');

  await unmount(mounted.renderer);
});

test('reasoning-only streams count toward the rate and stay flagged as estimated', async () => {
  const { mounted, socket } = await mountLiveChat();
  mock.timers.enable({ apis: ['Date', 'setInterval'] });

  await act(async () => {
    mounted.context().sendMessage('think first');
  });
  await act(async () => {
    socket.emitMessage({ type: 'agent_start', session_id: socket.sessionId });
  });
  await streamFrames(socket, 'thinking', 8, 500);
  await publishOnce();
  const live = mounted.context().liveStats;
  assert.ok(live.rate !== null && live.rate > 40 && live.rate < 65,
    `reasoning text feeds the meter (${live.rate})`);
  assert.equal(live.rateBilled, false);
  assert.equal(rateSegment(mounted)?.title, 'est', 'an unbilled reading is flagged est');

  await act(async () => {
    mock.timers.tick(100);
    socket.emitMessage({ type: 'done', full_response: 'the answer', steps: 1 });
  });
  const terminal = mounted.context().liveStats;
  assert.equal(terminal.rateMuted, true);
  assert.equal(terminal.rateBilled, false, 'a reasoning-only turn never gets billed');
  assert.equal(rateSegment(mounted)?.title, 'est');

  await unmount(mounted.renderer);
});

test('tool-only steps leave no reading; a streamed step bills; a post-hoc answer does not move it', async () => {
  const { mounted, socket } = await mountLiveChat();
  mock.timers.enable({ apis: ['Date', 'setInterval'] });

  await act(async () => {
    mounted.context().sendMessage('search around');
  });
  await act(async () => {
    socket.emitMessage({ type: 'agent_start', session_id: socket.sessionId });
  });
  // Five requests that stream no text, then a 2s tool each. Each tool result
  // opens the next request's span.
  for (let i = 0; i < 5; i += 1) {
    await act(async () => {
      mock.timers.tick(3000);
      socket.emitMessage({ type: 'usage', input_tokens: 900, output_tokens: 120 });
      socket.emitMessage({ type: 'tool_call', name: 'shell', args: { i }, id: `call-${i}` });
    });
    await act(async () => {
      mock.timers.tick(2000);
      socket.emitMessage({ type: 'tool_result', name: 'shell', id: `call-${i}`, output: 'ok' });
    });
  }
  const tools = mounted.context().liveStats;
  assert.equal(tools.rate, null, 'a request with no streamed text has no decode span');
  assert.equal(tools.rateBilled, false);
  assert.doesNotMatch(renderedText(mounted), /tok\/s/);

  // A streamed step: first token 500ms after the tool result, usage 3.7s later.
  await streamFrames(socket, 'chunk', 8, 500);
  await act(async () => {
    mock.timers.tick(200);
    socket.emitMessage({ type: 'usage', input_tokens: 900, output_tokens: 300 });
  });
  const billed = mounted.context().liveStats;
  assert.ok(billed.rate !== null && Math.abs(billed.rate - 300 / 3.7) < 0.5,
    `the streamed step bills its decode span (${billed.rate})`);
  assert.equal(billed.rateBilled, true);

  // A non-streamed final answer delivered after its usage: one post-hoc chunk
  // that carries no timing.
  await act(async () => {
    socket.emitMessage({ type: 'chunk', content: '合'.repeat(2000) });
    mock.timers.tick(5);
    socket.emitMessage({ type: 'done', full_response: '合'.repeat(2000), steps: 6 });
  });
  const terminal = mounted.context().liveStats;
  assert.equal(terminal.rateMuted, true);
  assert.ok(terminal.rate !== null && Math.abs(terminal.rate - (billed.rate ?? 0)) < 0.01,
    `the post-hoc chunk leaves the reading alone (${billed.rate} → ${terminal.rate})`);

  await unmount(mounted.renderer);
});

test('a cancelled turn keeps its muted reading; a switch or a clear zeroes the meter', async () => {
  const { runtime, mounted, socket } = await mountLiveChat();
  mock.timers.enable({ apis: ['Date', 'setInterval'] });

  await act(async () => {
    mounted.context().sendMessage('cancel me');
  });
  await act(async () => {
    socket.emitMessage({ type: 'agent_start', session_id: socket.sessionId });
  });
  await streamFrames(socket, 'chunk', 9, 500);
  await act(async () => {
    mock.timers.tick(200);
    socket.emitMessage({ type: 'usage', input_tokens: 900, output_tokens: 300 });
  });
  const billed = mounted.context().liveStats;
  assert.ok(billed.rate !== null && billed.rate > 50, `the usage frame publishes the reading (${billed.rate})`);

  await act(async () => {
    mock.timers.tick(100);
    socket.emitMessage({
      type: 'aborted',
      input_tokens: 900,
      output_tokens: 300,
      cached_input_tokens: 0,
      steps: 1,
    });
  });
  const cancelled = mounted.context().liveStats;
  assert.equal(cancelled.rateMuted, true, 'a cancel mutes the reading like any terminal');
  assert.ok(cancelled.rate !== null && Math.abs(cancelled.rate - (billed.rate ?? 0)) < 2);
  assert.ok(/tok\/s/.test(renderedText(mounted)), 'the cancelled turn still shows its rate');

  // Session switch: the outgoing conversation's meter must not follow it.
  runtime.queueMessages('B', () => Promise.resolve(messagesResponse('B', true)));
  assert.equal(await goToSession(mounted, 'B'), true);
  await settle();
  assert.deepEqual(rateReading(mounted), { rate: null, rateMuted: false, rateBilled: false });
  assert.doesNotMatch(renderedText(mounted), /tok\/s/);

  // Clearing the conversation zeroes it the same way.
  assert.equal(await goToSession(mounted, 'A'), true);
  await settle();
  const liveSocket = runtime.sockets[runtime.sockets.length - 1]!;
  await openSocket(runtime, runtime.sockets.length - 1);
  await streamFrames(liveSocket, 'chunk', 10, 500);
  await act(async () => {
    mock.timers.tick(200);
    liveSocket.emitMessage({ type: 'usage', input_tokens: 900, output_tokens: 300 });
  });
  assert.ok(mounted.context().liveStats.rate !== null, 'the new socket feeds the meter again');
  await act(async () => {
    mounted.context().clearAllMessages();
  });
  await settle();
  assert.deepEqual(rateReading(mounted), { rate: null, rateMuted: false, rateBilled: false });

  await unmount(mounted.renderer);
});

// A signed-in account without the operator dashboard (scoped dashboard chat).
const scopedSession = {
  kind: 'oidc' as const,
  provider: 'oidc.corp',
  principal_id: 'principal-a',
  display_name: 'Ada',
  admin: false,
  expires_at: 4_102_444_800,
  csrf_token: 'csrf-1',
  features: { chat: true, operator_pages: false },
};

function chatControls(renderer: ReactTestRenderer) {
  const buttons = renderer.root.findAllByType('button');
  return {
    attach: buttons.some((button) => button.props['aria-label'] === 'Attach file'),
    // Files opens a panel over the pane (webui R5), so it is a button.
    workspaceLink: buttons.some((button) =>
      button.props['aria-label'] === 'Open agent file workspace'),
    modelReadOnly: renderer.root.findAll((node) =>
      node.type === 'span' && node.props['data-model-readonly'] !== undefined),
  };
}

async function openPicker(renderer: ReactTestRenderer): Promise<void> {
  const trigger = renderer.root.findAllByType('button')
    .find((button) => button.props.title === 'Conversations');
  assert.ok(trigger);
  await act(async () => { trigger.props.onClick(); });
  await settle();
}

test('a paired browser keeps model switching, upload and the workspace link', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountChat(runtime, true);
  await openSocket(runtime, 0);
  await settle();
  const controls = chatControls(mounted.renderer);
  assert.equal(controls.attach, true);
  assert.equal(controls.workspaceLink, true);
  assert.equal(controls.modelReadOnly.length, 0);
  await unmount(mounted.renderer);
});

test('a scoped account chats without model switching, upload or the workspace link', async () => {
  setOidcSession(scopedSession);
  try {
    const runtime = new FakeSessionRuntime();
    const mounted = await mountChat(runtime, true);
    await settle();

    const controls = chatControls(mounted.renderer);
    assert.equal(controls.attach, false);
    assert.equal(controls.workspaceLink, false);
    assert.equal(controls.modelReadOnly.length, 1);
    assert.ok(nodeText(controls.modelReadOnly[0]!).includes('test-model'));
    // Model info comes from the agent's status only, with no config reads.
    assert.deepEqual(mounted.context().availableModels, []);

    await typeInComposer(mounted.renderer, '/model other');
    const send = mounted.renderer.root.findAllByType('button')
      .find((button) => button.props['aria-label'] === 'Send');
    assert.ok(send);
    await act(async () => { send.props.onClick(); });
    assert.ok(mounted.context().messages.some((message) =>
      message.content === 'Not available for your account'));
    assert.equal(configPutCalls.length, 0);
    await unmount(mounted.renderer);
  } finally {
    setOidcSession(null);
  }
});

test('a paired browser still keeps terminal sessions out of the picker', async () => {
  listedSessions = [
    {
      session_id: 'R1', session_key: 'rpc_R1', name: 'Terminal chat', message_count: 2,
      last_activity: '2026-10-19T00:00:00Z', created_at: '2026-10-19T00:00:00Z',
      agent_alias: 'ops', channel_id: null,
    },
  ];
  const runtime = new FakeSessionRuntime();
  const mounted = await mountChat(runtime, true);
  await openSocket(runtime, 0);
  await settle();
  await openPicker(mounted.renderer);
  const labels = mounted.renderer.root.findAllByType('button').map(nodeText);
  assert.equal(labels.some((label) => label.includes('Terminal chat')), false);
  await unmount(mounted.renderer);
});

test('CAPABILITY_MISSING refuses the request but keeps the running turn', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();
  await act(async () => { mounted.context().sendMessage('hello'); });
  assert.equal(mounted.context().typing, true);

  await act(async () => {
    runtime.sockets[0]!.emitMessage({
      type: 'error', code: 'CAPABILITY_MISSING', message: 'Steering is not available here',
    } as WsMessage);
  });
  assert.equal(mounted.context().typing, true);
  assert.ok(mounted.context().messages.some((message) =>
    message.content.includes('Steering is not available here')));

  await act(async () => {
    runtime.sockets[0]!.emitMessage({
      type: 'error', code: 'AGENT_ERROR', message: 'The turn failed',
    } as WsMessage);
  });
  assert.equal(mounted.context().typing, false);
  await unmount(mounted.renderer);
});


function seedLocalTranscript(sessionId: string): void {
  saveChatHistory(sessionId, [
    { id: 'm1', role: 'user', content: 'an earlier question', timestamp: '2026-10-18T00:00:00Z', local: true },
    { id: 'm2', role: 'agent', content: 'an earlier answer', timestamp: '2026-10-18T00:00:01Z' },
  ]);
}

test('a paired browser falls back to its local transcript when the gateway has none', async () => {
  seedLocalTranscript('A');
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.reject(new Error('Session not found')));
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();
  assert.ok(mounted.context().messages.some((m) => m.content === 'an earlier answer'));
  await unmount(mounted.renderer);
});

test('a socket closed mid-turn stops the turn and reloads the transcript when it reopens', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();
  await act(async () => { mounted.context().sendMessage('hello'); });
  assert.equal(mounted.context().typing, true);

  // The session ends mid-turn (4401); the turn finishes on the server.
  runtime.queueMessages('A', () => Promise.resolve({
    session_id: 'A',
    session_persistence: true,
    messages: [
      row({ id: 1, kind: 'user', content: 'hello' }),
      row({ id: 2, kind: 'assistant', content: 'finished while away' }),
    ],
  }));
  const callsBefore = runtime.messageCalls.length;
  await act(async () => { runtime.sockets[0]!.emitClose(4401); });
  assert.equal(mounted.context().typing, false);
  // A session close code is the auth layer's to explain, not a config error.
  assert.equal(mounted.context().error, null);

  // The client reconnects (after re-auth) and the transcript catches up.
  await openSocket(runtime, 0);
  await settle();
  assert.equal(runtime.messageCalls.length, callsBefore + 1);
  assert.ok(mounted.context().messages.some((m) => m.content === 'finished while away'));
  await unmount(mounted.renderer);
});

test('a socket closed while idle reconnects without reloading the transcript', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();
  const callsBefore = runtime.messageCalls.length;
  await act(async () => { runtime.sockets[0]!.emitClose(1001); });
  await openSocket(runtime, 0);
  await settle();
  assert.equal(runtime.messageCalls.length, callsBefore);
  await unmount(mounted.renderer);
});

/** Lets promise chains finish without timers. The suite's `settle()` waits on
 * a real `setTimeout`, which never fires while timers are mocked. */
async function flushPromises(): Promise<void> {
  await act(async () => {
    for (let i = 0; i < 50; i += 1) await Promise.resolve();
  });
}

/** One poll interval of a detached-turn watch, with timers mocked. */
async function advancePoll(): Promise<void> {
  await act(async () => { mock.timers.tick(DETACHED_TURN_POLL_MS); });
  await flushPromises();
}

const answered = (...contents: string[]): SessionMessagesResponse => ({
  session_id: 'A',
  session_persistence: true,
  messages: contents.map((content, i) =>
    row({ id: i + 1, turn: Math.floor(i / 2) + 1, kind: i % 2 === 0 ? 'user' : 'assistant', content })),
});

const stateCallsFor = (runtime: FakeSessionRuntime, id: string) =>
  runtime.stateCalls.filter((call) => call.id === id).length;

test('a socket that reopens while its turn still runs shows the turn and loads the answer once it ends', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountChat(runtime, true);
  await openSocket(runtime, 0);
  await settle();
  await act(async () => { mounted.context().sendMessage('hello'); });

  // The socket drops mid-turn and the gateway keeps running the turn. It
  // stores a turn only when the turn ends, so the reload on reopen has no
  // answer yet, and the state route still reports the turn running.
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  runtime.queueStates('A', 'running', 'running', 'idle');
  const answer = new Deferred<SessionMessagesResponse>();
  runtime.queueMessages('A', () => answer.promise);
  await act(async () => { runtime.sockets[0]!.emitClose(1006); });
  assert.equal(mounted.context().typing, false);

  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const messageCallsBefore = runtime.messageCalls.length;
    const focusBefore = composerFocusCalls;
    await openSocket(runtime, 0);
    await flushPromises();
    assert.equal(mounted.context().hydrated, true);
    assert.equal(mounted.context().typing, true, 'the page shows the turn as running');
    assert.equal(
      mounted.context().messages.filter((m) => m.content === 'hello').length,
      1,
      'the prompt shows once while the turn runs',
    );
    assert.ok(!mounted.context().messages.some((m) => m.content === 'finished while away'));
    assert.equal(runtime.messageCalls.length, messageCallsBefore + 1);

    await advancePoll();
    assert.equal(mounted.context().typing, true, 'still running');
    assert.equal(runtime.messageCalls.length, messageCallsBefore + 1);

    await advancePoll();
    assert.equal(mounted.context().typing, false);
    assert.equal(runtime.messageCalls.length, messageCallsBefore + 2);
    assert.equal(textarea(mounted.renderer).props.disabled, true);
    assert.equal(composerFocusCalls, focusBefore, 'focus waits while the finished turn loads');

    await act(async () => { answer.resolve(answered('hello', 'finished while away')); });
    assert.ok(
      mounted.context().messages.some((m) => m.content === 'finished while away'),
      'the answer appears without a page reload',
    );
    assert.equal(textarea(mounted.renderer).props.disabled, false);
    assert.equal(composerFocusCalls - focusBefore, 1, 'focus returns once the answer arrives');
    // The prompt shows once, and the page never sent it again: the gateway
    // ran it once, so no tool action can repeat from this page.
    assert.equal(
      mounted.context().messages.filter((m) => m.content === 'hello').length,
      1,
    );
    assert.deepEqual(runtime.sockets.flatMap((socket) => socket.sent), ['hello']);

    // The watch ended with the turn.
    const stateCalls = runtime.stateCalls.length;
    await advancePoll();
    await advancePoll();
    assert.equal(runtime.stateCalls.length, stateCalls);
    assert.equal(runtime.messageCalls.length, messageCallsBefore + 2);
  } finally {
    mock.timers.reset();
  }
  await unmount(mounted.renderer);
});

test('a page that loads while its turn runs shows the turn and loads the outcome once it ends', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.resolve(answered('earlier', 'reply')));
  // A turn that ends in an error is stored too, before the state leaves `running`.
  runtime.queueStates('A', 'running', 'error');
  runtime.queueMessages('A', () => Promise.resolve(answered('earlier', 'reply', 'long task')));

  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime, true);
    await flushPromises();
    assert.equal(mounted.context().typing, true);
    await openSocket(runtime, 0);
    await flushPromises();
    assert.equal(mounted.context().typing, true, 'a socket opening does not end the watch');
    assert.equal(
      textarea(mounted.renderer).props.disabled,
      true,
      'the chat page offers no composer into the running turn',
    );

    await advancePoll();
    assert.equal(mounted.context().typing, false);
    assert.equal(runtime.messageCalls.length, 2);
    assert.ok(mounted.context().messages.some((m) => m.content === 'long task'));
    await flushPromises();
    assert.equal(textarea(mounted.renderer).props.disabled, false);
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('Stop aborts a detached turn the page is watching', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueStates('A', 'running', 'idle');
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await flushPromises();
    assert.equal(mounted.context().typing, true);
    await act(async () => { await mounted.context().abortSession(); });
    assert.ok(requestedUrls.includes('POST /api/sessions/A/abort'));
    await advancePoll();
    assert.equal(mounted.context().typing, false);
    assert.equal(runtime.messageCalls.length, 2, 'the stored outcome is loaded');
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

// A state write that fails leaves `running` stored for a turn the gateway no
// longer runs. Its abort route says so, and Stop must not stay a no-op.
for (const [label, reloadTurn, locksAgain] of [
  ['the same stale turn', 'turn-1', false],
  ['a new turn', 'turn-2', true],
] as const) {
  test(`Stop on a turn the gateway is not running ends the watch; a reload showing ${label} ${locksAgain ? 'locks again' : 'stays unlocked'}`, async () => {
    const runtime = new FakeSessionRuntime();
    abortReply = 'no_active_response';
    // On load, the first poll, two polls after Stop, then the reload's check.
    for (const turn of ['turn-1', 'turn-1', 'turn-1', 'turn-1', reloadTurn]) {
      runtime.queueStatePlan('A', () => Promise.resolve(sessionState('A', 'running', turn)));
    }
    mock.timers.enable({ apis: ['setTimeout'] });
    try {
      const mounted = await mountChat(runtime, true);
      await flushPromises();
      assert.equal(mounted.context().typing, true);
      await openSocket(runtime, 0);
      await flushPromises();
      await advancePoll();
      assert.equal(mounted.context().typing, true, 'a stale running state keeps the watch on its own');
      assert.equal(runtime.messageCalls.length, 1);

      await act(async () => { await mounted.context().abortSession(); });
      await flushPromises();
      assert.ok(requestedUrls.includes('POST /api/sessions/A/abort'));
      assert.equal(mounted.context().typing, true, 'one answer is not proof: the turn may just have ended');
      assert.equal(runtime.messageCalls.length, 1);
      await advancePoll();
      await flushPromises();
      assert.equal(mounted.context().typing, true, 'one check after the refusal is not enough');
      await advancePoll();
      await flushPromises();
      assert.equal(runtime.messageCalls.length, 2, 'the second check ends the watch and reloads');
      assert.equal(mounted.context().typing, locksAgain);
      await flushPromises();
      assert.equal(textarea(mounted.renderer).props.disabled, locksAgain);
      if (!locksAgain) {
        const checks = runtime.stateCalls.length;
        await advancePoll();
        assert.equal(runtime.stateCalls.length, checks, 'nothing is watched any more');
      }
      await unmount(mounted.renderer);
    } finally {
      mock.timers.reset();
    }
  });
}

test('Stop in the moment a turn ends, before its idle write, still loads the answer', async () => {
  const runtime = new FakeSessionRuntime();
  abortReply = 'no_active_response';
  runtime.queueStatePlan('A', () => Promise.resolve(sessionState('A', 'running', 'turn-1')));
  runtime.queueStatePlan('A', () => Promise.resolve(sessionState('A', 'idle')));
  runtime.queueMessages('A', () => Promise.resolve(answered('earlier', 'reply')));
  runtime.queueMessages('A', () => Promise.resolve(answered('earlier', 'reply', 'just finished')));
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await flushPromises();
    await act(async () => { await mounted.context().abortSession(); });
    await advancePoll();
    await flushPromises();
    assert.equal(mounted.context().typing, false);
    assert.ok(mounted.context().messages.some((m) => m.content === 'just finished'));
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

/** Mounts a page watching a detached turn and presses Stop, which the gateway
 * refuses with `no_active_response`. */
async function refusedStop(runtime: FakeSessionRuntime): Promise<MountedChat> {
  abortReply = 'no_active_response';
  const mounted = await mountChat(runtime);
  await flushPromises();
  assert.equal(mounted.context().typing, true);
  await act(async () => { await mounted.context().abortSession(); });
  return mounted;
}

test('a state check already out when Stop is refused cannot confirm it', async () => {
  const runtime = new FakeSessionRuntime();
  const outCheck = new Deferred<SessionStateResponse>();
  runtime.queueStatePlan('A', () => Promise.resolve(sessionState('A', 'running', 'turn-1')));
  runtime.queueStatePlan('A', () => outCheck.promise);
  for (const turn of ['turn-1', 'turn-1']) {
    runtime.queueStatePlan('A', () => Promise.resolve(sessionState('A', 'running', turn)));
  }
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    abortReply = 'no_active_response';
    const mounted = await mountChat(runtime);
    await flushPromises();
    await advancePoll();
    assert.equal(runtime.stateCalls.length, 2, 'a check is out');
    await act(async () => { await mounted.context().abortSession(); });
    await act(async () => { outCheck.resolve(sessionState('A', 'running', 'turn-1')); });
    await flushPromises();
    await advancePoll();
    assert.equal(mounted.context().typing, true, 'only one check started after the refusal');
    assert.equal(runtime.messageCalls.length, 1);
    await advancePoll();
    await flushPromises();
    assert.equal(mounted.context().typing, false);
    assert.equal(runtime.messageCalls.length, 2);
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('a refused Stop followed by another running turn keeps watching it', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueStatePlan('A', () => Promise.resolve(sessionState('A', 'running', 'turn-1')));
  for (const turn of ['turn-2', 'turn-2', 'turn-2']) {
    runtime.queueStatePlan('A', () => Promise.resolve(sessionState('A', 'running', turn)));
  }
  runtime.queueStates('A', 'idle');
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await refusedStop(runtime);
    for (let i = 0; i < 3; i += 1) await advancePoll();
    assert.equal(mounted.context().typing, true, 'the new turn is not disowned');
    assert.equal(runtime.messageCalls.length, 1);
    await advancePoll();
    await flushPromises();
    assert.equal(mounted.context().typing, false);
    assert.equal(runtime.messageCalls.length, 2, 'its end loads the answer');
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('a refused Stop on a turn without an id never disowns it', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueStates('A', 'running', 'running', 'running', 'running', 'idle');
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await refusedStop(runtime);
    for (let i = 0; i < 3; i += 1) await advancePoll();
    assert.equal(mounted.context().typing, true);
    await advancePoll();
    await flushPromises();
    assert.equal(mounted.context().typing, false);
    assert.equal(runtime.messageCalls.length, 2);
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('a socket closing while the first state check is out still watches the running turn', async () => {
  const runtime = new FakeSessionRuntime();
  const firstCheck = new Deferred<SessionStateResponse>();
  runtime.queueStatePlan('A', () => firstCheck.promise);
  runtime.queueStates('A', 'idle');
  runtime.queueMessages('A', () => Promise.resolve(answered('earlier', 'reply')));
  runtime.queueMessages('A', () => Promise.resolve(answered('earlier', 'reply', 'done while away')));
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await openSocket(runtime, 0);
    await act(async () => { runtime.sockets[0]!.emitClose(1006); });
    await act(async () => { firstCheck.resolve(sessionState('A', 'running', 'turn-1')); });
    await flushPromises();
    assert.equal(mounted.context().typing, true, 'the turn is shown running');
    await advancePoll();
    await flushPromises();
    assert.equal(mounted.context().typing, false);
    assert.ok(mounted.context().messages.some((m) => m.content === 'done while away'));
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('Stop that the gateway accepts keeps watching until the turn leaves running', async () => {
  const runtime = new FakeSessionRuntime();
  abortReply = 'aborted';
  runtime.queueStates('A', 'running', 'idle');
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await flushPromises();
    await act(async () => { await mounted.context().abortSession(); });
    assert.equal(mounted.context().typing, true, 'the turn is still stopping');
    assert.equal(runtime.messageCalls.length, 1);
    await advancePoll();
    assert.equal(mounted.context().typing, false);
    assert.equal(runtime.messageCalls.length, 2);
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('switching conversation stops watching a detached turn without aborting it', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueStates('A', 'running');
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await flushPromises();
    assert.equal(mounted.context().typing, true);

    assert.equal(await goToSession(mounted, 'B'), true);
    await flushPromises();
    assert.equal(mounted.context().typing, false);
    assert.ok(
      !requestedUrls.some((url) => url.includes('/abort')),
      'the turn keeps running on the gateway',
    );

    const callsForA = stateCallsFor(runtime, 'A');
    await advancePoll();
    await advancePoll();
    assert.equal(stateCallsFor(runtime, 'A'), callsForA, 'no more questions about A');
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('a socket closing during the watch stops it, and the reopen asks again', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueStates('A', 'running');
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await flushPromises();
    await openSocket(runtime, 0);
    await flushPromises();
    assert.equal(mounted.context().typing, true);

    await act(async () => { runtime.sockets[0]!.emitClose(4401); });
    assert.equal(mounted.context().typing, false);
    await advancePoll();
    assert.equal(runtime.stateCalls.length, 1, 'no polling while the socket is closed');

    await openSocket(runtime, 0);
    await flushPromises();
    assert.equal(runtime.messageCalls.length, 2);
    assert.equal(runtime.stateCalls.length, 2, 'the reload asks again');
    assert.equal(mounted.context().typing, false);
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('a state route that answers 404 keeps the single transcript load', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueStatePlan('A', () => Promise.reject(
    new HttpError(404, '{"error":"Session persistence is disabled"}'),
  ));
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await flushPromises();
    assert.equal(mounted.context().typing, false);
    await advancePoll();
    await advancePoll();
    assert.equal(runtime.stateCalls.length, 1);
    assert.equal(runtime.messageCalls.length, 1);
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('a gateway that stores no transcripts keeps its single load', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', false)));
  // Asked before the load reveals that nothing is stored: the route answers 404.
  runtime.queueStatePlan('A', () => Promise.reject(
    new HttpError(404, '{"error":"Session persistence is disabled"}'),
  ));
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await flushPromises();
    assert.equal(runtime.stateCalls.length, 1);
    assert.equal(mounted.context().typing, false);
    await advancePoll();
    await advancePoll();
    assert.equal(runtime.stateCalls.length, 1);
    assert.equal(runtime.messageCalls.length, 1);
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('a turn that ends while the transcript loads still gets its answer loaded', async () => {
  const runtime = new FakeSessionRuntime();
  // The gateway as it orders things: the turn ends, and is stored, just after
  // this snapshot is read. Asked before the read, the state route still says
  // `running`; asked after it, it would already say `idle`.
  let turnEnded = false;
  runtime.queueMessages('A', () => {
    turnEnded = true;
    return Promise.resolve(answered('long task'));
  });
  runtime.queueStatePlan('A', () => Promise.resolve(sessionState('A', turnEnded ? 'idle' : 'running')));
  runtime.queueMessages('A', () => Promise.resolve(answered('long task', 'stored answer')));
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await flushPromises();
    assert.equal(mounted.context().typing, true);
    assert.ok(!mounted.context().messages.some((m) => m.content === 'stored answer'));
    await advancePoll();
    assert.equal(mounted.context().typing, false);
    assert.equal(runtime.messageCalls.length, 2);
    assert.ok(
      mounted.context().messages.some((m) => m.content === 'stored answer'),
      'the answer stored between the two reads is loaded',
    );
    const stateCalls = runtime.stateCalls.length;
    await advancePoll();
    await advancePoll();
    assert.equal(runtime.stateCalls.length, stateCalls, 'one extra load, no loop');
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

for (const [when, end] of [
  ['clearing the conversation', (ctx: ReturnType<typeof useAgent>) => { ctx.clearAllMessages(); }],
  ['a model switch', (ctx: ReturnType<typeof useAgent>) => { void ctx.switchModel('kilo.new-model'); }],
] as const) {
  test(`${when} while the first state check is out starts no watch`, async () => {
    const runtime = new FakeSessionRuntime();
    const lateCheck = new Deferred<SessionStateResponse>();
    runtime.queueStatePlan('A', () => lateCheck.promise);
    mock.timers.enable({ apis: ['setTimeout'] });
    try {
      const mounted = await mountChat(runtime);
      await openSocket(runtime, 0);
      await flushPromises();
      assert.equal(runtime.stateCalls.length, 1, 'the first check is out');
      await act(async () => { end(mounted.context()); });
      await flushPromises();
      assert.equal(runtime.stateCalls[0]!.signal?.aborted, true, 'the check is cancelled');
      await act(async () => { lateCheck.resolve(sessionState('A', 'running')); });
      await flushPromises();
      assert.equal(mounted.context().typing, false, 'a late `running` is ignored');
      await advancePoll();
      await advancePoll();
      assert.equal(runtime.stateCalls.length, 1, 'no polling after it');
      await unmount(mounted.renderer);
    } finally {
      mock.timers.reset();
    }
  });
}

test('clearing the conversation while its transcript loads starts no watch', async () => {
  const runtime = new FakeSessionRuntime();
  const lateLoad = new Deferred<SessionMessagesResponse>();
  runtime.queueStates('A', 'running');
  runtime.queueMessages('A', () => lateLoad.promise);
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await flushPromises();
    assert.equal(runtime.stateCalls.length, 1);
    assert.equal(runtime.messageCalls.length, 1, 'the check said running; the load is out');
    await act(async () => { mounted.context().clearAllMessages(); });
    await act(async () => { lateLoad.resolve(answered('earlier', 'reply')); });
    await flushPromises();
    assert.equal(mounted.context().typing, false);
    await advancePoll();
    await advancePoll();
    assert.equal(runtime.stateCalls.length, 1, 'no watch after the clear');
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('a failed state check during the watch ends it with one reload', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueStates('A', 'running');
  runtime.queueStatePlan('A', () => Promise.reject(new Error('network')));
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await flushPromises();
    assert.equal(mounted.context().typing, true);
    await advancePoll();
    assert.equal(mounted.context().typing, false);
    assert.equal(runtime.messageCalls.length, 2);
    const stateCalls = runtime.stateCalls.length;
    await advancePoll();
    await advancePoll();
    assert.equal(runtime.stateCalls.length, stateCalls, 'it does not retry in a loop');
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('clearing the conversation stops watching its detached turn', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueStates('A', 'running');
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await flushPromises();
    assert.equal(mounted.context().typing, true);
    await act(async () => { mounted.context().clearAllMessages(); });
    await flushPromises();
    assert.equal(mounted.context().typing, false);
    await advancePoll();
    await advancePoll();
    assert.equal(runtime.stateCalls.length, 1);
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('a model switch stops watching a detached turn', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueStates('A', 'running');
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await openSocket(runtime, 0);
    await flushPromises();
    assert.equal(mounted.context().typing, true);
    await act(async () => { await mounted.context().switchModel('kilo.new-model'); });
    await flushPromises();
    assert.equal(mounted.context().typing, false);
    await advancePoll();
    await advancePoll();
    assert.equal(runtime.stateCalls.length, 1);
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('a socket closing while a state check is out ends the watch without a reload', async () => {
  const runtime = new FakeSessionRuntime();
  const lateCheck = new Deferred<SessionStateResponse>();
  runtime.queueStates('A', 'running');
  runtime.queueStatePlan('A', () => lateCheck.promise);
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await openSocket(runtime, 0);
    await flushPromises();
    assert.equal(mounted.context().typing, true);
    await advancePoll();
    assert.equal(runtime.stateCalls.length, 2, 'a check is out');
    await act(async () => { runtime.sockets[0]!.emitClose(1006); });
    await act(async () => { lateCheck.resolve(sessionState('A', 'idle')); });
    await flushPromises();
    assert.equal(runtime.messageCalls.length, 1, 'the reopen reloads, not the stale check');
    assert.equal(mounted.context().typing, false);
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('a state check that never answers lets hydration finish by its deadline', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueStatePlan('A', () => new Promise<SessionStateResponse>(() => {}));
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await flushPromises();
    assert.equal(mounted.context().hydrated, false, 'the first check is still out');
    await act(async () => { mock.timers.tick(STATE_CHECK_TIMEOUT_MS); });
    await flushPromises();
    assert.equal(runtime.stateCalls[0]!.signal?.aborted, true, 'the stuck request is cancelled');
    assert.equal(mounted.context().hydrated, true);
    assert.equal(mounted.context().typing, false);
    await advancePoll();
    await advancePoll();
    assert.equal(runtime.stateCalls.length, 1, 'no watch starts');
    assert.equal(runtime.messageCalls.length, 1, 'the single load stays');
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('a state check that never answers during the watch ends it with one reload', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueStates('A', 'running');
  runtime.queueStatePlan('A', () => new Promise<SessionStateResponse>(() => {}));
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await flushPromises();
    assert.equal(mounted.context().typing, true);
    await advancePoll();
    assert.equal(runtime.stateCalls.length, 2, 'a check is out');
    assert.equal(mounted.context().typing, true);
    await act(async () => { mock.timers.tick(STATE_CHECK_TIMEOUT_MS - DETACHED_TURN_POLL_MS); });
    await flushPromises();
    assert.equal(mounted.context().typing, true, 'not before its deadline');
    await act(async () => { mock.timers.tick(DETACHED_TURN_POLL_MS); });
    await flushPromises();
    assert.equal(runtime.stateCalls[1]!.signal?.aborted, true, 'the stuck request is cancelled');
    assert.equal(mounted.context().typing, false);
    assert.equal(runtime.messageCalls.length, 2);
    // The reload asks once more, as every load does, and hears `idle`.
    const stateCalls = runtime.stateCalls.length;
    await advancePoll();
    await advancePoll();
    assert.equal(runtime.stateCalls.length, stateCalls, 'it does not retry in a loop');
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('switching conversation cancels a state check that is out', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueStates('A', 'running');
  runtime.queueStatePlan('A', () => new Promise<SessionStateResponse>(() => {}));
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await flushPromises();
    await advancePoll();
    assert.equal(runtime.stateCalls.length, 2, 'a check is out');
    assert.equal(await goToSession(mounted, 'B'), true);
    await flushPromises();
    assert.equal(runtime.stateCalls[1]!.signal?.aborted, true);
    assert.equal(mounted.context().typing, false);
    assert.ok(!requestedUrls.some((url) => url.includes('/abort')));
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('unmounting the page cancels the watch', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueStates('A', 'running');
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const mounted = await mountChat(runtime);
    await flushPromises();
    assert.equal(mounted.context().typing, true);
    await unmount(mounted.renderer);
    await advancePoll();
    assert.equal(runtime.stateCalls.length, 1);
  } finally {
    mock.timers.reset();
  }
});

test('a turn streaming on the page\'s own socket is not watched', async () => {
  const runtime = new FakeSessionRuntime();
  const firstLoad = new Deferred<SessionMessagesResponse>();
  runtime.queueMessages('A', () => firstLoad.promise);
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  // The first load asks before its live turn starts; the retry asks during
  // it, and the state route reports the page's own turn as running.
  runtime.queueStates('A', 'idle', 'running');
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  // The socket opens the conversation while the first load is still out, so
  // that load's failure triggers a second one, during the live turn below.
  await act(async () => { runtime.sockets[0]!.emitMessage(sessionStart(0)); });
  await act(async () => { mounted.context().sendMessage('live'); });
  assert.equal(mounted.context().typing, true);

  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    await act(async () => { firstLoad.reject(new Error('offline')); });
    await flushPromises();
    assert.equal(runtime.messageCalls.length, 2);
    assert.equal(runtime.stateCalls.length, 2);
    await act(async () => {
      runtime.sockets[0]!.emitMessage({ type: 'done', full_response: 'live answer' } as WsMessage);
    });
    assert.equal(mounted.context().typing, false);
    await advancePoll();
    await advancePoll();
    assert.equal(runtime.stateCalls.length, 2, 'the live turn needs no watch');
    assert.equal(runtime.messageCalls.length, 2, 'and no reload after it');
    await unmount(mounted.renderer);
  } finally {
    mock.timers.reset();
  }
});

test('F5 while a detached turn is still running keeps the prompt the browser already showed', async () => {
  // First page load: conversation A is empty on the server.
  const runtime1 = new FakeSessionRuntime();
  runtime1.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const first = await mountChat(runtime1, false);
  await openSocket(runtime1, 0);
  await settle();

  await act(async () => { first.context().sendMessage('long task'); });
  await act(async () => {
    runtime1.sockets[0]!.emitMessage({ type: 'chunk', content: 'partial' });
  });
  assert.ok(
    first.context().messages.some((m) => m.content === 'long task' && m.local === true),
    'the optimistic prompt is on screen before F5',
  );
  await settle();

  // F5: the React tree dies, localStorage survives, nothing is sent to the server.
  await unmount(first.renderer);
  assert.ok(
    storage.getItem('zeroclaw_chat_history_v1:A')?.includes('long task'),
    'the mirror effect saved the prompt before the reload',
  );

  // Second page load: the gateway is still running the turn, so its transcript
  // has not committed the prompt yet (ws.rs persists only when the turn ends).
  const runtime2 = new FakeSessionRuntime();
  runtime2.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const second = await mountChat(runtime2, false);
  await openSocket(runtime2, 0);
  await settle();

  assert.equal(second.context().hydrated, true);
  assert.ok(
    second.context().messages.some((m) => m.content === 'long task'),
    'hydration must not drop a locally-sent prompt the server has not committed yet',
  );
  assert.ok(
    storage.getItem('zeroclaw_chat_history_v1:A')?.includes('long task'),
    'the browser copy must not be overwritten by the stale snapshot',
  );
  await unmount(second.renderer);
});

test('F5 after the detached turn committed shows the prompt once, with its answer', async () => {
  const runtime1 = new FakeSessionRuntime();
  runtime1.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const first = await mountChat(runtime1, false);
  await openSocket(runtime1, 0);
  await settle();
  await act(async () => { first.context().sendMessage('long task'); });
  await settle();
  await unmount(first.renderer);

  const runtime2 = new FakeSessionRuntime();
  runtime2.queueMessages('A', () => Promise.resolve({
    session_id: 'A',
    session_persistence: true,
    messages: [
      row({ id: 1, kind: 'user', content: '[CURRENT DATE & TIME: 2026-10-01 10:00:00 UTC]\n\nlong task' }),
      row({ id: 2, kind: 'assistant', content: 'finished' }),
    ],
  }));
  const second = await mountChat(runtime2, false);
  await openSocket(runtime2, 0);
  await settle();

  const contents = second.context().messages.map((m) => m.content);
  assert.equal(
    contents.filter((c) => c.endsWith('long task')).length,
    1,
    `the committed prompt must appear once: ${JSON.stringify(contents)}`,
  );
  // `Array.prototype.at` is ES2022; web/tsconfig.app.json:6 has lib ES2020.
  assert.equal(contents[contents.length - 1], 'finished');
  await unmount(second.renderer);
});

test('an uncommitted prompt does not follow the operator into another conversation', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  runtime.queueMessages('B', () => Promise.resolve(messagesResponse('B', true, ['from B'])));
  // The turn in A is still running when the operator comes back: same snapshot.
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const mounted = await mountChat(runtime, false);
  await openSocket(runtime, 0);
  await settle();
  await act(async () => { mounted.context().sendMessage('long task'); });
  await settle();
  assert.ok(storage.getItem('zeroclaw_chat_history_v1:A')?.includes('long task'));

  assert.equal(await goToSession(mounted, 'B'), true);
  await openSocket(runtime, 1);
  await settle();

  assert.equal(mounted.context().sessionId, 'B');
  assert.deepEqual(mounted.context().messages.map((m) => m.content), ['from B']);
  assert.equal(
    storage.getItem('zeroclaw_chat_history_v1:B')?.includes('long task') ?? false,
    false,
    'conversation B must not inherit the prompt of conversation A',
  );

  // Back in A the turn is still uncommitted, so its prompt is still ours.
  assert.equal(await goToSession(mounted, 'A'), true);
  await openSocket(runtime, 2);
  await settle();
  assert.equal(mounted.context().sessionId, 'A');
  assert.ok(
    mounted.context().messages.some((m) => m.content === 'long task'),
    'returning to A must not drop its uncommitted prompt',
  );
  assert.ok(
    storage.getItem('zeroclaw_chat_history_v1:A')?.includes('long task'),
    'the browser copy of A must survive the round trip',
  );
  assert.equal(
    mounted.context().messages.some((m) => m.content === 'from B'),
    false,
    'A must not inherit the transcript of B',
  );
  await unmount(mounted.renderer);
});

test('returning to a conversation whose turn committed meanwhile shows the prompt once', async () => {
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  runtime.queueMessages('B', () => Promise.resolve(messagesResponse('B', true, ['from B'])));
  runtime.queueMessages('A', () => Promise.resolve({
    session_id: 'A',
    session_persistence: true,
    messages: [
      row({ id: 1, kind: 'user', content: '[CURRENT DATE & TIME: 2026-10-01 10:00:00 UTC]\n\nlong task' }),
      row({ id: 2, kind: 'assistant', content: 'finished' }),
    ],
  }));
  const mounted = await mountChat(runtime, false);
  await openSocket(runtime, 0);
  await settle();
  await act(async () => { mounted.context().sendMessage('long task'); });
  await settle();

  assert.equal(await goToSession(mounted, 'B'), true);
  await openSocket(runtime, 1);
  await settle();
  assert.equal(await goToSession(mounted, 'A'), true);
  await openSocket(runtime, 2);
  await settle();

  const contents = mounted.context().messages.map((m) => m.content);
  assert.equal(
    contents.filter((c) => c.endsWith('long task')).length,
    1,
    `the committed prompt must appear once: ${JSON.stringify(contents)}`,
  );
  assert.equal(contents[contents.length - 1], 'finished');
  await unmount(mounted.renderer);
});

test('reloading twice while the same detached turn is still running keeps the prompt each time', async () => {
  const runtime1 = new FakeSessionRuntime();
  runtime1.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const first = await mountChat(runtime1, false);
  await openSocket(runtime1, 0);
  await settle();
  await act(async () => { first.context().sendMessage('long task'); });
  await settle();
  await unmount(first.renderer);

  // Two reloads in a row; the gateway has committed nothing in between.
  for (const reload of [1, 2]) {
    const runtime = new FakeSessionRuntime();
    runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
    const mounted = await mountChat(runtime, false);
    await openSocket(runtime, 0);
    await settle();

    const kept = mounted.context().messages.filter((m) => m.content === 'long task');
    assert.equal(kept.length, 1, `reload ${reload}: the prompt must appear once`);
    assert.equal(kept[0]!.local, true, `reload ${reload}: it must still count as locally composed`);
    assert.ok(
      storage.getItem('zeroclaw_chat_history_v1:A')?.includes('long task'),
      `reload ${reload}: the browser copy must survive`,
    );
    await unmount(mounted.renderer);
  }
});

test('a second prompt queued behind a running turn does not displace the first one on the next reload', async () => {
  const runtime1 = new FakeSessionRuntime();
  runtime1.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const first = await mountChat(runtime1, false);
  await openSocket(runtime1, 0);
  await settle();
  await act(async () => { first.context().sendMessage('first'); });
  await settle();
  await unmount(first.renderer);

  // After the reload the composer is usable, so a follow-up can be sent while the
  // first turn is still running; the gateway queues it behind that turn.
  const runtime2 = new FakeSessionRuntime();
  runtime2.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const second = await mountChat(runtime2, false);
  await openSocket(runtime2, 0);
  await settle();
  await act(async () => { second.context().sendMessage('second'); });
  await settle();
  await unmount(second.renderer);

  // Neither prompt is committed yet when the page is reloaded again.
  const runtime3 = new FakeSessionRuntime();
  runtime3.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const third = await mountChat(runtime3, false);
  await openSocket(runtime3, 0);
  await settle();

  assert.deepEqual(third.context().messages.map((m) => m.content), ['first', 'second']);
  assert.ok(
    storage.getItem('zeroclaw_chat_history_v1:A')?.includes('first'),
    'the browser copy must keep the first prompt too',
  );
  await unmount(third.renderer);
});

test('known limit: a conversation deleted elsewhere keeps its last exchange in this browser', async () => {
  // The gateway answers 200 with no messages both for a turn it has not committed
  // yet and for a session that no longer exists, so the client cannot tell them
  // apart (`GET /state` can, but this path does not consult it). Only the last
  // exchange comes back, never the whole cached chat. Pinned so it is not changed
  // by accident.
  const runtime1 = new FakeSessionRuntime();
  runtime1.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const first = await mountChat(runtime1, false);
  await openSocket(runtime1, 0);
  await settle();
  await act(async () => { first.context().sendMessage('one'); });
  await settle();
  await act(async () => {
    runtime1.sockets[0]!.emitMessage({ type: 'done', full_response: 'answer one' });
  });
  await settle();
  await act(async () => { first.context().sendMessage('two'); });
  await settle();
  await act(async () => {
    runtime1.sockets[0]!.emitMessage({ type: 'done', full_response: 'answer two' });
  });
  await settle();
  assert.deepEqual(
    first.context().messages.map((m) => m.content),
    ['one', 'answer one', 'two', 'answer two'],
  );
  await unmount(first.renderer);

  const runtime2 = new FakeSessionRuntime();
  runtime2.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  const second = await mountChat(runtime2, false);
  await openSocket(runtime2, 0);
  await settle();
  assert.deepEqual(second.context().messages.map((m) => m.content), ['two', 'answer two']);
  await unmount(second.renderer);
});

test('at the conversation limit the chat says so, without a config error, and Retry reconnects', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountChat(runtime, true);
  await openSocket(runtime, 0);
  await settle();
  const socket = runtime.sockets[0]!;
  await act(async () => {
    socket.emitMessage({
      type: 'error', code: 'CONVERSATION_LIMIT', message: 'All your conversations are busy',
    } as WsMessage);
    socket.emitClose(4409);
  });
  assert.equal(mounted.context().conversationLimited, true);
  assert.equal(mounted.context().error, null);
  assert.ok(mounted.context().messages.some((m) => m.content.includes('All your conversations are busy')));
  const line = mounted.renderer.root.findAll((node) =>
    node.type === 'div' && node.props['data-conversation-limit'] !== undefined);
  assert.equal(line.length, 1);

  const connectsBefore = socket.connectCalls;
  const retry = line[0]!.findAllByType('button').find((b) => nodeText(b) === 'Retry');
  assert.ok(retry);
  await act(async () => { retry.props.onClick(); });
  assert.equal(socket.connectCalls, connectsBefore + 1);
  await openSocket(runtime, 0);
  assert.equal(mounted.context().conversationLimited, false);
  await unmount(mounted.renderer);
});

test('a conversation closed under the socket (4410) shows the frame, not a config error', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountChat(runtime);
  await openSocket(runtime, 0);
  await settle();
  await act(async () => {
    runtime.sockets[0]!.emitMessage({
      type: 'error', code: 'CONVERSATION_CLOSED', message: 'This conversation was closed',
    } as WsMessage);
    runtime.sockets[0]!.emitClose(4410);
  });
  assert.equal(mounted.context().error, null);
  assert.equal(mounted.context().conversationLimited, false);
  assert.ok(mounted.context().messages.some((m) => m.content.includes('This conversation was closed')));
  await unmount(mounted.renderer);
});

function sessionStart(messageCount: number): WsMessage {
  return {
    type: 'session_start',
    session_id: 'A',
    resumed: messageCount > 0,
    message_count: messageCount,
  } as WsMessage;
}

const notFound = () => Promise.reject(new HttpError(404, '{"error":"Session not found"}'));

async function startSocket(runtime: FakeSessionRuntime, messageCount: number): Promise<void> {
  await openSocket(runtime, 0);
  await act(async () => { runtime.sockets[0]!.emitMessage(sessionStart(messageCount)); });
  await settle();
}

async function assertConversationControls(mounted: MountedChat, runtime: FakeSessionRuntime): Promise<void> {
  assert.equal(mounted.context().sessionPersistence, true);
  await act(async () => { await mounted.context().renameConversation('A', 'Renamed'); });
  assert.deepEqual(runtime.renameCalls, [{ id: 'A', name: 'Renamed' }]);
  runtime.mintedIds = ['C'];
  let started = false;
  await act(async () => { started = mounted.context().startNewSession(); });
  assert.equal(started, true);
  assert.equal(mounted.context().sessionId, 'C');
}

test('a transcript that failed to load loads again when the socket opens its conversation', async () => {
  {
    const runtime = new FakeSessionRuntime();
    runtime.queueMessages('A', notFound);
    const mounted = await mountChat(runtime);
    await settle();
    assert.equal(mounted.context().sessionPersistence, null);

    await startSocket(runtime, 0);
    assert.deepEqual(runtime.messageCalls, ['A', 'A']);
    await assertConversationControls(mounted, runtime);
    await unmount(mounted.renderer);
  }
});

test('a transcript request that failed while the socket opened its conversation is retried', async () => {
  {
    const runtime = new FakeSessionRuntime();
    const first = new Deferred<SessionMessagesResponse>();
    runtime.queueMessages('A', () => first.promise);
    const mounted = await mountChat(runtime);
    await startSocket(runtime, 0);
    // The request was sent before the conversation existed, and answers after.
    await act(async () => { first.reject(new HttpError(404, '{"error":"Session not found"}')); });
    await settle();
    assert.deepEqual(runtime.messageCalls, ['A', 'A']);
    await assertConversationControls(mounted, runtime);
    await unmount(mounted.renderer);
  }
});

const earlier = ['an earlier question', 'an earlier answer'];

async function mountWithHistory(runtime: FakeSessionRuntime): Promise<MountedChat> {
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true, earlier)));
  const mounted = await mountChat(runtime);
  await startSocket(runtime, earlier.length);
  assert.ok(mounted.context().messages.some((m) => m.content === 'an earlier answer'));
  return mounted;
}

function assertStartedOver(mounted: MountedChat): void {
  const messages = mounted.context().messages;
  assert.equal(messages.some((m) => earlier.includes(m.content)), false);
  const notices = messages.filter((m) => m.notice);
  assert.equal(notices.length, 1);
  assert.ok(notices[0]!.content.includes('started over'));
  assert.equal(notices[0]!.ephemeral, true);
  assert.equal(mounted.context().error, null);
}

test('an idle reload that ended the conversation drops the old transcript on reconnect', async () => {
  {
    const runtime = new FakeSessionRuntime();
    const mounted = await mountWithHistory(runtime);
    await act(async () => { runtime.sockets[0]!.emitClose(1001); });
    await startSocket(runtime, 0);
    assertStartedOver(mounted);
    await unmount(mounted.renderer);
  }
});

const startedOverNotices = (mounted: MountedChat) =>
  mounted.context().messages.filter((m) => m.notice && m.content.includes('started over'));

for (const [label, beforeReload] of [
  ['while the reload asks for the turn state', false],
  ['before the reload starts', true],
] as const) {
  test(`a reopen during a first turn whose session_start arrives ${label} shows the turn, not a started-over notice`, async () => {
    const runtime = new FakeSessionRuntime();
    const mounted = await mountChat(runtime);
    await startSocket(runtime, 0);
    await act(async () => { mounted.context().sendMessage('hello'); });

    // The gateway stores a turn only when it ends, so during a conversation's
    // first turn it reports no stored messages, yet the turn is running.
    const check = new Deferred<SessionStateResponse>();
    runtime.queueStatePlan('A', () => check.promise);
    runtime.queueStates('A', 'idle');
    runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
    runtime.queueMessages('A', () => Promise.resolve(answered('hello', 'the answer')));
    await act(async () => { runtime.sockets[0]!.emitClose(1006); });

    mock.timers.enable({ apis: ['setTimeout'] });
    try {
      if (beforeReload) {
        // The frame arrives before the reload the reopen asked for has begun.
        await act(async () => {
          runtime.sockets[0]!.emitOpen();
          runtime.sockets[0]!.emitMessage(sessionStart(0));
        });
      } else {
        await openSocket(runtime, 0);
        await act(async () => { runtime.sockets[0]!.emitMessage(sessionStart(0)); });
      }
      assert.equal(startedOverNotices(mounted).length, 0, 'no notice before the state check answers');

      await act(async () => { check.resolve(sessionState('A', 'running', 'turn-1')); });
      await flushPromises();
      assert.equal(startedOverNotices(mounted).length, 0);
      assert.equal(mounted.context().typing, true, 'the page shows the turn as running');
      assert.equal(
        mounted.context().messages.filter((m) => m.content === 'hello').length,
        1,
        'the prompt stays while the turn runs',
      );

      await advancePoll();
      assert.equal(mounted.context().typing, false);
      assert.ok(mounted.context().messages.some((m) => m.content === 'the answer'));
      assert.equal(startedOverNotices(mounted).length, 0);
    } finally {
      mock.timers.reset();
    }
    await unmount(mounted.renderer);
  });
}

test('a first turn that ends while the reopen asks for its state loads the answer without a notice', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountChat(runtime);
  await startSocket(runtime, 0);
  await act(async () => { mounted.context().sendMessage('hello'); });
  const check = new Deferred<SessionStateResponse>();
  runtime.queueStatePlan('A', () => check.promise);
  // By the time the check answers, the turn has ended and the gateway has stored it.
  runtime.queueMessages('A', () => Promise.resolve(answered('hello', 'the answer')));
  await act(async () => { runtime.sockets[0]!.emitClose(1006); });

  await openSocket(runtime, 0);
  await act(async () => { runtime.sockets[0]!.emitMessage(sessionStart(0)); });
  await act(async () => { check.resolve(sessionState('A', 'idle')); });
  await flushPromises();
  assert.equal(startedOverNotices(mounted).length, 0);
  assert.ok(mounted.context().messages.some((m) => m.content === 'the answer'));
  assert.equal(mounted.context().messages.filter((m) => m.content === 'hello').length, 1);
  await unmount(mounted.renderer);
});

test('a reopen whose reload finds no running turn and nothing stored still shows the started-over notice', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountWithHistory(runtime);
  await act(async () => { mounted.context().sendMessage('hello'); });
  const check = new Deferred<SessionStateResponse>();
  runtime.queueStatePlan('A', () => check.promise);
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true)));
  await act(async () => { runtime.sockets[0]!.emitClose(1006); });

  await openSocket(runtime, 0);
  await act(async () => { runtime.sockets[0]!.emitMessage(sessionStart(0)); });
  assert.ok(
    mounted.context().messages.some((m) => m.content === 'an earlier answer'),
    'the transcript stays until the state check answers',
  );

  await act(async () => { check.resolve(sessionState('A', 'idle')); });
  await flushPromises();
  assertStartedOver(mounted);
  assert.equal(mounted.context().typing, false);
  await unmount(mounted.renderer);
});

test('a started-over notice deferred to a load that fails is not shown by a later reload', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountWithHistory(runtime);
  await act(async () => { mounted.context().sendMessage('hello'); });
  // The reopen's load fails; nothing retries it, since the socket's
  // `session_start` arrived before that load began.
  runtime.queueMessages('A', () => Promise.reject(new Error('network')));
  await act(async () => { runtime.sockets[0]!.emitClose(1006); });
  await act(async () => {
    runtime.sockets[0]!.emitOpen();
    runtime.sockets[0]!.emitMessage(sessionStart(0));
  });
  await flushPromises();
  assert.equal(startedOverNotices(mounted).length, 0);
  assert.ok(mounted.context().messages.some((m) => m.content === 'an earlier answer'));

  // A later reopen whose socket reports nothing new: no notice from the old frame.
  await act(async () => { mounted.context().sendMessage('again'); });
  await act(async () => { runtime.sockets[0]!.emitClose(1006); });
  await openSocket(runtime, 0);
  await flushPromises();
  assert.equal(startedOverNotices(mounted).length, 0);
  await unmount(mounted.renderer);
});

test('a started-over notice deferred to a load that fails is decided by its retry', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountWithHistory(runtime);
  const check = new Deferred<SessionStateResponse>();
  await act(async () => { mounted.context().sendMessage('hello'); });
  runtime.queueStatePlan('A', () => check.promise);
  runtime.queueMessages('A', () => Promise.reject(new Error('network')));
  await act(async () => { runtime.sockets[0]!.emitClose(1006); });

  await openSocket(runtime, 0);
  // Arrives while the reload's check is out, so the failed load retries.
  await act(async () => { runtime.sockets[0]!.emitMessage(sessionStart(0)); });
  await act(async () => { check.resolve(sessionState('A', 'idle')); });
  await flushPromises();
  // The retry finds no running turn and nothing stored: the gateway started over.
  assert.deepEqual(runtime.messageCalls, ['A', 'A', 'A'], 'mount, reload, retry');
  assertStartedOver(mounted);
  await unmount(mounted.renderer);
});

test('a session_start reporting no messages after a failed load waits for the retry', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountWithHistory(runtime);
  await act(async () => { mounted.context().sendMessage('hello'); });
  runtime.queueMessages('A', () => Promise.reject(new Error('network')));
  await act(async () => { runtime.sockets[0]!.emitClose(1006); });
  await openSocket(runtime, 0);
  await flushPromises();
  assert.ok(mounted.context().messages.some((m) => m.content === 'an earlier answer'));

  // A first turn is running on the gateway: nothing is stored yet. The
  // frame's retry asks for the turn state; until it answers, the transcript
  // stays and no notice shows.
  const retryCheck = new Deferred<SessionStateResponse>();
  runtime.queueStatePlan('A', () => retryCheck.promise);
  await act(async () => { runtime.sockets[0]!.emitMessage(sessionStart(0)); });
  assert.equal(startedOverNotices(mounted).length, 0, 'no notice while the retry asks');
  assert.ok(mounted.context().messages.some((m) => m.content === 'an earlier answer'));

  await act(async () => { retryCheck.resolve(sessionState('A', 'running')); });
  await flushPromises();
  assert.equal(startedOverNotices(mounted).length, 0);
  assert.equal(mounted.context().typing, true);
  await unmount(mounted.renderer);
});

test('a reload in the middle of a turn that ended the conversation keeps only the notice', async () => {
  {
    const runtime = new FakeSessionRuntime();
    const mounted = await mountWithHistory(runtime);
    await act(async () => { mounted.context().sendMessage('one more'); });
    const reload = new Deferred<SessionMessagesResponse>();
    runtime.queueMessages('A', () => reload.promise);
    await act(async () => { runtime.sockets[0]!.emitClose(1001); });
    // The reopen reloads the transcript; the conversation is new before that answers.
    await startSocket(runtime, 0);
    assertStartedOver(mounted);
    await act(async () => { reload.resolve(messagesResponse('A', true)); });
    await settle();
    assertStartedOver(mounted);
    assert.equal(mounted.context().messages.some((m) => m.content === 'one more'), false);
    assert.equal(mounted.context().sessionPersistence, true);
    await unmount(mounted.renderer);
  }
});

test('a reconnect that resumes the conversation keeps its transcript and loads nothing again', async () => {
  {
    const runtime = new FakeSessionRuntime();
    const mounted = await mountWithHistory(runtime);
    await act(async () => { runtime.sockets[0]!.emitClose(1001); });
    await startSocket(runtime, earlier.length);
    assert.deepEqual(mounted.context().messages.map((m) => m.content), earlier);
    assert.deepEqual(runtime.messageCalls, ['A']);
    await unmount(mounted.renderer);
  }
});

test('a gateway that stores no conversations keeps the local transcript on reconnect', async () => {
  seedLocalTranscript('A');
  const runtime = new FakeSessionRuntime();
  runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', false)));
  const mounted = await mountChat(runtime);
  await startSocket(runtime, 0);
  await act(async () => { runtime.sockets[0]!.emitClose(1006); });
  await startSocket(runtime, 0);
  assert.ok(mounted.context().messages.some((m) => m.content === 'an earlier answer'));
  assert.equal(mounted.context().messages.some((m) => m.notice), false);
  assert.deepEqual(runtime.messageCalls, ['A']);
  await unmount(mounted.renderer);
});

// ---------------------------------------------------------------------------
// One conversation per chat socket (a signed-in account chatting through the
// core): no socket until a message, no history, nothing to resume.
// ---------------------------------------------------------------------------

const coreAdminSession = {
  ...scopedSession,
  admin: true,
  features: { chat: true, operator_pages: true, core_sessions: true },
};

async function withSession<T>(session: typeof scopedSession, run: () => Promise<T>): Promise<T> {
  setOidcSession(session);
  try {
    return await run();
  } finally {
    setOidcSession(null);
  }
}

function conversationStart(id: string): WsMessage {
  return { type: 'session_start', session_id: id, resumed: false, message_count: 0 } as WsMessage;
}

/** Send the first message, open its socket and let the conversation start. */
async function startConversation(
  mounted: MountedChat,
  runtime: FakeSessionRuntime,
  content: string,
  conversationId: string,
): Promise<FakeSocket> {
  const before = runtime.sockets.length;
  await act(async () => { mounted.context().sendMessage(content); });
  assert.equal(runtime.sockets.length, before + 1);
  const socket = runtime.sockets[before]!;
  await act(async () => { socket.emitOpen(); });
  await act(async () => { socket.emitMessage(conversationStart(conversationId)); });
  return socket;
}

async function answer(socket: FakeSocket, text: string): Promise<void> {
  await act(async () => {
    socket.emitMessage({ type: 'done', full_response: text } as WsMessage);
  });
}

const endedNotice = (mounted: MountedChat) =>
  mounted.context().messages.filter((m) => m.notice && m.content.includes('This conversation has ended'));

test('a lost turn result leaves the scoped conversation available', async () => {
  await withSession(scopedSession, async () => {
    const runtime = new FakeSessionRuntime();
    const mounted = await mountChat(runtime, true);
    const socket = await startConversation(mounted, runtime, 'hello', 'chat-1');
    await act(async () => {
      socket.emitMessage({ type: 'error', code: 'TURN_RESULT_LOST', message: 'upstream text' } as WsMessage);
    });
    assert.ok(mounted.context().messages.some((msg) =>
      msg.content.includes('You can continue this conversation.')));
    await act(async () => { mounted.context().sendMessage('follow up'); });
    assert.equal(runtime.sockets.length, 1);
    assert.deepEqual(runtime.messageCalls, []);
    await unmount(mounted.renderer);
  });
});

for (const [label, session] of [['a scoped account', scopedSession], ['an administrator on the core path', coreAdminSession]] as const) {
  test(`${label}: no socket, history or conversation list until the first message`, async () => {
    await withSession(session, async () => {
      const runtime = new FakeSessionRuntime();
      const mounted = await mountChat(runtime, true);
      await settle();
      assert.equal(runtime.sockets.length, 0);
      assert.deepEqual(runtime.messageCalls, []);
      assert.equal(requestedUrls.some((u) => u.includes('/api/sessions')), false);
      assert.equal(
        mounted.renderer.root.findAllByType('button').some((b) => b.props.title === 'Conversations'),
        false,
      );
      // The composer is usable: the first message starts the conversation.
      assert.equal(mounted.context().startsConversationOnSend, true);
      assert.equal(textarea(mounted.renderer).props.disabled, false);
      // Said up front: the conversation ends with the page.
      const note = mounted.renderer.root.findAll((node) =>
        node.type === 'p' && node.props['data-conversation-scope-note'] !== undefined);
      assert.equal(note.length, 1);
      assert.ok(nodeText(note[0]!).includes('This conversation ends when you leave or reload this page, or sign out.'));
      await unmount(mounted.renderer);
    });
  });
}

test('the first message opens one socket, which never reconnects, and goes out once the conversation exists', async () => {
  await withSession(scopedSession, async () => {
    const runtime = new FakeSessionRuntime();
    const mounted = await mountChat(runtime);
    await act(async () => { mounted.context().sendMessage('hello'); });
    // Shown at once; nothing sent before the gateway says the conversation exists.
    assert.ok(mounted.context().messages.some((m) => m.content === 'hello' && m.local));
    assert.equal(runtime.sockets.length, 1);
    const socket = runtime.sockets[0]!;
    assert.equal(socket.autoReconnect, false);
    assert.equal(mounted.context().startsConversationOnSend, false);
    await act(async () => { socket.emitOpen(); });
    assert.deepEqual(socket.sent, []);
    await act(async () => { socket.emitMessage(conversationStart('core-1')); });
    assert.deepEqual(socket.sent, ['hello']);
    assert.equal(mounted.context().typing, true);

    // Stop aborts the conversation by the gateway's id, not the page's.
    await act(async () => { await mounted.context().abortSession(); });
    assert.ok(requestedUrls.includes('POST /api/sessions/core-1/abort'));
    assert.deepEqual(runtime.messageCalls, []);
    await unmount(mounted.renderer);
  });
});

for (const [label, session] of [['a scoped account', scopedSession], ['an administrator on the core path', coreAdminSession]] as const) {
  test(`${label}: transport open cannot send ahead of the pending first message`, async () => {
    await withSession(session, async () => {
      const runtime = new FakeSessionRuntime();
      const mounted = await mountChat(runtime, true);
      const sendButton = () => {
        const button = mounted.renderer.root.findAllByType('button')
          .find((item) => item.props['aria-label'] === 'Send');
        assert.ok(button);
        return button;
      };
      await typeInComposer(mounted.renderer, 'first');
      await act(async () => { sendButton().props.onClick(); });
      const socket = runtime.sockets[0]!;
      // The transport is open, but the initial application frame is delayed.
      await act(async () => { socket.emitOpen(); });
      // Even a draft update and submit handler invoked while disabled must
      // preserve the unsent text instead of sending it ahead or clearing it.
      await typeInComposer(mounted.renderer, 'second draft');
      const disabled = textarea(mounted.renderer).props.disabled;
      const sendDisabled = sendButton().props.disabled;
      await act(async () => { sendButton().props.onClick(); });
      assert.deepEqual({
        disabled,
        sendDisabled,
        sent: socket.sent,
        input: textarea(mounted.renderer).props.value,
        draft: mounted.drafts.get('agent-chat.ops.A'),
      }, {
        disabled: true,
        sendDisabled: true,
        sent: [],
        input: 'second draft',
        draft: 'second draft',
      });
      // Context callers cannot bypass the same pending-message boundary.
      await act(async () => { mounted.context().sendMessage('overtake'); });
      assert.deepEqual(socket.sent, []);
      assert.equal(mounted.context().messages.some((m) => m.content === 'overtake'), false);

      await act(async () => { socket.emitMessage(conversationStart('core-1')); });
      assert.deepEqual(socket.sent, ['first']);
      assert.equal(mounted.context().typing, true);
      assert.equal(textarea(mounted.renderer).props.value, 'second draft');
      await answer(socket, 'first answer');
      assert.equal(sendButton().props.disabled, false);
      await act(async () => { sendButton().props.onClick(); });
      assert.deepEqual(socket.sent, ['first', 'second draft']);
      assert.deepEqual(mounted.context().messages.filter((m) => m.local).map((m) => m.content), ['first', 'second draft']);
      await unmount(mounted.renderer);
    });
  });
}

test('a legacy socket still accepts a hydrated composer message on transport open', async () => {
  const runtime = new FakeSessionRuntime();
  const mounted = await mountChat(runtime, true);
  await openSocket(runtime, 0);
  assert.equal(textarea(mounted.renderer).props.disabled, false);
  await typeInComposer(mounted.renderer, 'legacy first');
  const send = mounted.renderer.root.findAllByType('button')
    .find((button) => button.props['aria-label'] === 'Send');
  assert.ok(send);
  await act(async () => { send.props.onClick(); });
  assert.deepEqual(runtime.sockets[0]!.sent, ['legacy first']);
  await unmount(mounted.renderer);
});

for (const code of [1001, 4410, 4401, 4403, 1006]) {
  test(`a close (${code}) ends the conversation: the transcript stays with a notice, and nothing reconnects`, async () => {
    await withSession(scopedSession, async () => {
      const runtime = new FakeSessionRuntime();
      const mounted = await mountChat(runtime, true);
      const socket = await startConversation(mounted, runtime, 'hello', 'core-1');
      await answer(socket, 'hi there');
      if (code === 4410) {
        await act(async () => {
          socket.emitMessage({
            type: 'error', code: 'CONVERSATION_CLOSED', message: 'This conversation was closed',
          } as WsMessage);
        });
      }
      await act(async () => { socket.emitClose(code); });
      await settle();

      const contents = mounted.context().messages.map((m) => m.content);
      assert.ok(contents.includes('hello'));
      assert.ok(contents.includes('hi there'));
      assert.equal(endedNotice(mounted).length, 1);
      const lastMessage = mounted.context().messages[mounted.context().messages.length - 1];
      assert.equal(lastMessage?.content.includes('This conversation has ended'), true);
      assert.equal(mounted.context().error, null);
      assert.equal(mounted.context().startsConversationOnSend, true);
      assert.equal(runtime.sockets.length, 1);
      assert.equal(socket.connectCalls, 1);
      assert.equal(textarea(mounted.renderer).props.disabled, false);
      await unmount(mounted.renderer);
    });
  });
}

test('after a conversation ends, the next message starts a new one on a new socket', async () => {
  await withSession(scopedSession, async () => {
    const runtime = new FakeSessionRuntime();
    const mounted = await mountChat(runtime);
    const first = await startConversation(mounted, runtime, 'hello', 'core-1');
    await answer(first, 'hi there');
    await act(async () => { first.emitClose(1001); });

    const second = await startConversation(mounted, runtime, 'again', 'core-2');
    assert.deepEqual(second.sent, ['again']);
    assert.deepEqual(first.sent, ['hello']);
    // The ended conversation stays above, marked, with the new one after it.
    const contents = mounted.context().messages.map((m) => m.content);
    const notice = contents.findIndex((c) => c.includes('This conversation has ended'));
    assert.ok(notice > contents.indexOf('hi there'));
    assert.ok(contents.indexOf('again') > notice);
    await act(async () => { await mounted.context().abortSession(); });
    assert.ok(requestedUrls.includes('POST /api/sessions/core-2/abort'));
    await unmount(mounted.renderer);
  });
});

test('a conversation refused at the limit keeps its message, and Retry sends it', async () => {
  await withSession(scopedSession, async () => {
    const runtime = new FakeSessionRuntime();
    const mounted = await mountChat(runtime, true);
    await act(async () => { mounted.context().sendMessage('hello'); });
    const socket = runtime.sockets[0]!;
    await act(async () => {
      socket.emitOpen();
      socket.emitMessage({
        type: 'error',
        code: 'CONVERSATION_LIMIT',
        message: 'This sign-in already has 4 conversations open; close one to start another',
      } as WsMessage);
      socket.emitClose(4409);
    });
    assert.equal(mounted.context().conversationLimited, true);
    assert.deepEqual(socket.sent, []);
    assert.equal(endedNotice(mounted).length, 0);
    // The limit line says it once; no chat bubble repeats it.
    assert.equal(mounted.context().messages.some((m) => m.content.startsWith('[Error]')), false);
    const line = mounted.renderer.root.findAll((node) =>
      node.type === 'div' && node.props['data-conversation-limit'] !== undefined);
    assert.equal(line.length, 1);
    assert.ok(nodeText(line[0]!).includes('All your conversations are open in other tabs or panes.'));

    const retry = line[0]!.findAllByType('button').find((b) => nodeText(b) === 'Retry');
    assert.ok(retry);
    await act(async () => { retry.props.onClick(); });
    assert.equal(socket.connectCalls, 2);
    await act(async () => { socket.emitOpen(); });
    assert.equal(textarea(mounted.renderer).props.disabled, true);
    await act(async () => { mounted.context().sendMessage('overtake retry'); });
    assert.deepEqual(socket.sent, []);
    await act(async () => { socket.emitMessage(conversationStart('core-1')); });
    assert.deepEqual(socket.sent, ['hello']);
    assert.equal(mounted.context().conversationLimited, false);
    await unmount(mounted.renderer);
  });
});

for (const code of [1006, 1001, 4410]) {
  test(`a close (${code}) before the conversation starts gives the message back to the composer`, async () => {
    await withSession(scopedSession, async () => {
      const runtime = new FakeSessionRuntime();
      const mounted = await mountChat(runtime, true);
      await typeInComposer(mounted.renderer, 'hello');
      const send = mounted.renderer.root.findAllByType('button')
        .find((button) => button.props['aria-label'] === 'Send');
      assert.ok(send);
      await act(async () => { send.props.onClick(); });
      assert.equal(textarea(mounted.renderer).props.value, '');
      const socket = runtime.sockets[0]!;
      await act(async () => { socket.emitOpen(); });
      await act(async () => { socket.emitClose(code); });
      await settle();

      // Never sent, so not shown as sent: it is back in the composer.
      assert.deepEqual(socket.sent, []);
      assert.equal(mounted.context().messages.some((m) => m.content === 'hello'), false);
      assert.equal(endedNotice(mounted).length, 0);
      assert.equal(textarea(mounted.renderer).props.value, 'hello');
      assert.equal(mounted.context().error, 'Failed to send message. Please try again.');
      assert.equal(mounted.context().startsConversationOnSend, true);
      assert.equal(socket.connectCalls, 1);

      // Sending it again starts a conversation on a new socket.
      const again = mounted.renderer.root.findAllByType('button')
        .find((button) => button.props['aria-label'] === 'Send');
      assert.ok(again);
      await act(async () => { again.props.onClick(); });
      assert.equal(runtime.sockets.length, 2);
      const second = runtime.sockets[1]!;
      await act(async () => { second.emitOpen(); });
      await act(async () => { second.emitMessage(conversationStart('core-1')); });
      assert.deepEqual(second.sent, ['hello']);
      assert.equal(mounted.context().error, null);
      await unmount(mounted.renderer);
    });
  });
}

test('a socket already closing when its conversation start is handled gives the message back', async () => {
  await withSession(scopedSession, async () => {
    const runtime = new FakeSessionRuntime();
    const mounted = await mountChat(runtime, true);
    await typeInComposer(mounted.renderer, 'hello');
    const send = mounted.renderer.root.findAllByType('button')
      .find((button) => button.props['aria-label'] === 'Send');
    assert.ok(send);
    await act(async () => { send.props.onClick(); });
    const socket = runtime.sockets[0]!;
    await act(async () => { socket.emitOpen(); });
    // The gateway's close is already in behind the queued start, so the
    // start's send throws, and the close is delivered after it.
    await act(async () => {
      socket.beginClosing();
      socket.emitMessage(conversationStart('core-1'));
    });
    assert.deepEqual(socket.sent, []);
    assert.equal(mounted.context().typing, false);
    await act(async () => { socket.emitClose(1006); });
    await settle();

    // Never sent, so not shown as sent: it is back in the composer.
    assert.equal(mounted.context().messages.some((m) => m.content === 'hello'), false);
    assert.equal(endedNotice(mounted).length, 0);
    assert.equal(textarea(mounted.renderer).props.value, 'hello');
    assert.equal(mounted.context().error, 'Failed to send message. Please try again.');
    assert.equal(mounted.context().startsConversationOnSend, true);
    await unmount(mounted.renderer);
  });
});

test('a new conversation closes this one, clears the page, and deletes nothing', async () => {
  await withSession(scopedSession, async () => {
    const runtime = new FakeSessionRuntime();
    const mounted = await mountChat(runtime);
    const socket = await startConversation(mounted, runtime, 'hello', 'core-1');
    await answer(socket, 'hi there');
    let started = false;
    await act(async () => { started = mounted.context().startNewSession(); });
    await settle();
    assert.equal(started, true);
    assert.deepEqual(mounted.context().messages, []);
    assert.equal(socket.disconnectCalls > 0, true);
    assert.equal(runtime.sockets.length, 1);
    assert.equal(mounted.context().startsConversationOnSend, true);
    assert.deepEqual(runtime.deleteCalls, []);
    assert.equal(requestedUrls.some((u) => u.startsWith('DELETE')), false);
    // The next message starts the next conversation.
    await startConversation(mounted, runtime, 'fresh', 'core-2');
    assert.equal(runtime.sockets.length, 2);
    await unmount(mounted.renderer);
  });
});

test('a scoped chat never shows or keeps a local transcript copy', async () => {
  seedLocalTranscript('A');
  await withSession(scopedSession, async () => {
    const runtime = new FakeSessionRuntime();
    const mounted = await mountChat(runtime);
    await settle();
    assert.equal(mounted.context().messages.some((m) => m.content === 'an earlier answer'), false);
    storage.clear();
    const socket = await startConversation(mounted, runtime, 'hello', 'core-1');
    await answer(socket, 'hi there');
    await settle();
    assert.ok(mounted.context().messages.some((m) => m.content === 'hi there'));
    assert.deepEqual(loadChatHistory('A'), []);
    await unmount(mounted.renderer);
  });
});

// The live Thinking box's `open` prop: controlled by the stream by default,
// handed to the reader (`undefined`) when "Keep thinking collapsed" is on.
const thinkingBoxCases = [
  { keepCollapsed: false, label: 'follows the stream', whileThinking: true, afterChunk: false },
  { keepCollapsed: true, label: 'is left to the reader', whileThinking: undefined, afterChunk: undefined },
];
for (const { keepCollapsed, label, whileThinking, afterChunk } of thinkingBoxCases) {
  test(`live Thinking box ${label} (keep collapsed ${keepCollapsed ? 'on' : 'off'})`, async () => {
    const runtime = new FakeSessionRuntime();
    runtime.queueMessages('A', () => Promise.resolve(messagesResponse('A', true, ['earlier'])));
    const mounted = await mountChat(runtime, true);
    await openSocket(runtime, 0);
    await settle();

    // ZeroLite (webui #9): the toggle is an icon button in the chat header's
    // icon group, named by its aria-label.
    const toggle = () => mounted.renderer.root.findAllByType('button')
      .find((button) => button.props['aria-label'] === 'Keep thinking collapsed');
    assert.equal(toggle()?.props['aria-pressed'], false);
    assert.equal(toggle()!.findAllByType(Check).length, 0);
    if (keepCollapsed) {
      await act(async () => { toggle()!.props.onClick(); });
      assert.equal(toggle()?.props['aria-pressed'], true);
      assert.equal(storage.getItem('zeroclaw_keep_thinking_collapsed'), '1');
      // The non-colour cue for the pressed state.
      assert.equal(toggle()!.findAllByType(Check).length, 1);
    }

    const liveOpen = () => {
      const boxes = mounted.renderer.root.findAllByType('details');
      assert.equal(boxes.length, 1);
      return boxes[0]!.props.open;
    };
    await act(async () => {
      runtime.sockets[0]!.emitMessage({ type: 'thinking', content: 'weighing it up' });
    });
    assert.equal(liveOpen(), whileThinking);
    await act(async () => {
      runtime.sockets[0]!.emitMessage({ type: 'chunk', content: 'The answer' });
    });
    assert.equal(liveOpen(), afterChunk);
    await unmount(mounted.renderer);
  });
}

// The model button is the header button with `aria-expanded` and no title
// (the conversation picker's trigger has one).
function isModelButton(props: Record<string, unknown>): boolean {
  return 'aria-expanded' in props && props.title === undefined;
}

function modelButtonIn(renderer: ReactTestRenderer): ReactTestInstance | undefined {
  return renderer.root.findAllByType('button').find((button) => isModelButton(button.props));
}

test('Escape closes the model menu and returns focus to its button', async () => {
  configListEntries = [
    { path: 'providers.models.openai.fast.model' },
    { path: 'providers.models.openai.smart.model' },
  ];
  const runtime = new FakeSessionRuntime();
  const mounted = await mountChat(runtime, true);
  await openSocket(runtime, 0);
  await settle();

  const modelButton = () => modelButtonIn(mounted.renderer);
  assert.ok(modelButton());
  assert.equal(modelButton()!.props['aria-expanded'], false);

  await act(async () => { modelButton()!.props.onClick(); });
  assert.equal(modelButton()!.props['aria-expanded'], true);
  const menuId = modelButton()!.props['aria-controls'];
  assert.equal(typeof menuId, 'string');
  const menus = () => mounted.renderer.root.findAllByProps({ id: menuId });
  assert.equal(menus().length, 1);

  // Another key, an Escape another handler already took, or one that ends an
  // IME composition leaves the menu open.
  for (const event of [
    { key: 'Tab' },
    { key: 'Escape', defaultPrevented: true },
    { key: 'Escape', isComposing: true },
  ]) {
    await act(async () => { dispatchDocumentEvent('keydown', event); });
    assert.equal(menus().length, 1);
  }

  lastFocused = null;
  await act(async () => { dispatchDocumentEvent('keydown', { key: 'Escape' }); });
  assert.equal(menus().length, 0);
  assert.equal(modelButton()!.props['aria-expanded'], false);
  assert.equal(modelButton()!.props['aria-controls'], undefined);
  // Focus was nowhere, so it went back to the model button.
  assert.equal(focusedNode()?.type, 'button');
  assert.ok(isModelButton(focusedNode()?.props ?? {}));

  // With focus elsewhere (the composer, say), Escape still closes the menu
  // but leaves focus where it is.
  await act(async () => { modelButton()!.props.onClick(); });
  assert.equal(modelButton()!.props['aria-expanded'], true);
  fakeDocument.activeElement = { type: 'textarea' };
  lastFocused = null;
  await act(async () => { dispatchDocumentEvent('keydown', { key: 'Escape' }); });
  assert.equal(modelButton()!.props['aria-expanded'], false);
  assert.ok(focusedNode() === null, 'Escape moved focus away from the composer');

  // With focus on a menu item, Escape returns it to the model button.
  await act(async () => { modelButton()!.props.onClick(); });
  const menuItem = { type: 'button' };
  containedNodes.add(menuItem);
  fakeDocument.activeElement = menuItem;
  lastFocused = null;
  await act(async () => { dispatchDocumentEvent('keydown', { key: 'Escape' }); });
  assert.equal(modelButton()!.props['aria-expanded'], false);
  assert.ok(isModelButton(focusedNode()?.props ?? {}), 'focus did not return to the model button');
  await unmount(mounted.renderer);
});

test('Escape in the composer closes the command hint, not the model menu', async () => {
  configListEntries = [
    { path: 'providers.models.openai.fast.model' },
    { path: 'providers.models.openai.smart.model' },
  ];
  const runtime = new FakeSessionRuntime();
  const mounted = await mountChat(runtime, true);
  await openSocket(runtime, 0);
  await settle();

  const modelButton = () => modelButtonIn(mounted.renderer);
  await act(async () => { modelButton()!.props.onClick(); });
  assert.equal(modelButton()!.props['aria-expanded'], true);

  // The command hint's rows are the buttons that apply a command on mousedown.
  const hintRows = () => mounted.renderer.root.findAll((node) =>
    node.type === 'button' && typeof node.props.onMouseDown === 'function');
  await typeInComposer(mounted.renderer, '/');
  assert.ok(hintRows().length > 0, 'the command hint did not open');

  // The browser runs the textarea's React handler first, then document
  // listeners with whatever it did to the event.
  let prevented = false;
  await act(async () => {
    textarea(mounted.renderer).props.onKeyDown({
      key: 'Escape',
      shiftKey: false,
      nativeEvent: { isComposing: false },
      preventDefault: () => { prevented = true; },
    });
    dispatchDocumentEvent('keydown', { key: 'Escape', defaultPrevented: prevented });
  });
  assert.equal(prevented, true);
  assert.equal(hintRows().length, 0);
  assert.equal(modelButton()!.props['aria-expanded'], true);
  await unmount(mounted.renderer);
});
