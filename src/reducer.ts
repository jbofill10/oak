// Turns a session's event log into the view model the UI renders.
//
// The log is the single source of truth: the same function handles replay
// from disk and live events, so a session looks identical either way.
// Items are replaced, never mutated, so React can memoize on identity.

import type {
  AgentInfo,
  AgentRun,
  AgentStatus,
  ArtifactVersion,
  BrainNote,
  ChecklistTask,
  Envelope,
  FileChange,
  HoldReason,
  Item,
  NoticeItem,
  PermissionReq,
  Queued,
  TextItem,
  ThinkingItem,
  ToolItem,
  Turn,
  UserItem,
  View,
} from './types';
import { partialJson } from './lib/partial';

export function emptyView(): View {
  return {
    items: [],
    turns: [],
    permissions: {},
    trust: null,
    artifacts: [],
    agents: [],
    scratch: {},
    summaries: {},
    checklists: {},
    queue: { items: [], held: null },
    meta: { tasks: [], toolsDone: 0 },
    lastSeq: 0,
    _: {
      tools: new Map(),
      parent: new Map(),
      blocks: new Map(),
      open: new Map(),
      tasks: new Map(),
      agentTasks: new Map(),
      interrupted: false,
      asked: new Map(),
      drafts: new Map(),
      late: new Set(),
    },
  };
}

let counter = 0;
const key = (prefix: string) => `${prefix}${++counter}`;

const EDIT_TOOLS = new Set(['Edit', 'Write', 'MultiEdit', 'NotebookEdit']);

/** The tools that start a subagent. `Task` is what older harnesses call it. */
const AGENT_TOOLS = new Set(['Agent', 'Task']);

/** Key of the prompt shown while its session's worktree is still being created. */
const WAITING = 'waiting-prompt';

function dropWaiting(v: View) {
  if (v.items.some((i) => i.key === WAITING)) v.items = v.items.filter((i) => i.key !== WAITING);
}

// ---- item plumbing -------------------------------------------------------

function findLast(items: Item[], k: string): number {
  for (let i = items.length - 1; i >= 0; i--) if (items[i].key === k) return i;
  return -1;
}

/** Append or replace an item, at top level or under a parent tool. */
function put(v: View, parent: string | null, item: Item, append: boolean) {
  const owner = parent ? v._.tools.get(parent) : undefined;
  if (owner) {
    let children: Item[];
    if (append) {
      children = [...owner.children, item];
    } else {
      const i = findLast(owner.children, item.key);
      if (i < 0) return;
      children = owner.children.slice();
      children[i] = item;
    }
    commitTool(v, { ...owner, children });
  } else if (append) {
    v.items = [...v.items, item];
  } else {
    const i = findLast(v.items, item.key);
    if (i < 0) return;
    const next = v.items.slice();
    next[i] = item;
    v.items = next;
  }
  if (item.kind === 'tool') {
    v._.tools.set(item.id, item);
    // What a call makes is an answer to the prompt it ran under.
    if (append && v._.prompt && !v._.asked.has(item.id)) v._.asked.set(item.id, v._.prompt);
    if (item.agent) listAgent(v, item);
  }
}

/** Keep the list of subagents on the objects the items hold. */
function listAgent(v: View, tool: ToolItem) {
  const i = v.agents.findIndex((a) => a.id === tool.id);
  if (i < 0) v.agents = [...v.agents, tool];
  else if (v.agents[i] !== tool) {
    const next = v.agents.slice();
    next[i] = tool;
    v.agents = next;
  }
}

function commitTool(v: View, tool: ToolItem) {
  v._.tools.set(tool.id, tool);
  put(v, v._.parent.get(tool.id) ?? null, tool, false);
}

function patchTool(v: View, id: string, patch: Partial<ToolItem>) {
  const tool = v._.tools.get(id);
  if (!tool) return;
  const next = { ...tool, ...patch };
  // A call that was refused or called off takes the subagent it was starting with it.
  if (tool.agent?.status === 'running' && (patch.status === 'cancelled' || patch.status === 'denied')) {
    next.agent = { ...tool.agent, ...agentEnd(tool.agent, 'stopped', patch.endTs ?? tool.ts) };
  }
  commitTool(v, next);
}

/**
 * Change what is known of a subagent, by the tool call that started it. The
 * call is read anew each time: storing one of its subagent's items replaces it.
 */
function patchAgent(v: View, id: string | undefined, change: (agent: AgentInfo, tool: ToolItem) => Partial<AgentInfo> | null) {
  const tool = id ? v._.tools.get(id) : undefined;
  if (!tool?.agent) return;
  const patch = change(tool.agent, tool);
  if (!patch) return;
  const keys = Object.keys(patch) as (keyof AgentInfo)[];
  // The harness repeats itself (an end is told twice); the same news is not a change.
  if (keys.every((k) => patch[k] === tool.agent![k])) return;
  commitTool(v, { ...tool, agent: { ...tool.agent, ...patch } });
}

function findItem(v: View, parent: string | null, k: string): Item | undefined {
  const list = (parent && v._.tools.get(parent)?.children) || v.items;
  const i = findLast(list, k);
  return i >= 0 ? list[i] : undefined;
}

function notice(v: View, ts: number, level: NoticeItem['level'], text: string, detail?: string, routine?: boolean) {
  put(v, null, { kind: 'notice', key: key('n'), ts, level, text, detail, routine }, true);
}

function currentTurn(v: View): Turn | undefined {
  const t = v.turns[v.turns.length - 1];
  return t && t.endTs === undefined ? t : undefined;
}

function patchTurn(v: View, n: number, patch: Partial<Turn>) {
  v.turns = v.turns.map((t) => (t.n === n ? { ...t, ...patch } : t));
}

/** Tools that were still in flight when their process went away. */
function settleTools(v: View, ts: number) {
  // A subagent the main agent did not wait for outlives its call, but not its process.
  // Before its calls are closed below, so that it ends when it was last heard from and not now.
  for (const { id } of v.agents) {
    patchAgent(v, id, (agent, tool) => {
      if (agent.status !== 'running') return null;
      const last = tool.children[tool.children.length - 1];
      const heard = last ? (last.kind === 'tool' && last.endTs) || last.ts : tool.ts;
      return agentEnd(agent, 'stopped', Math.min(ts, heard));
    });
  }
  for (const tool of [...v._.tools.values()]) {
    if (tool.status === 'running' || tool.status === 'awaiting' || tool.status === 'streaming') {
      patchTool(v, tool.id, { status: 'cancelled', endTs: ts });
    }
  }
  let changed = false;
  const next: Record<string, PermissionReq> = {};
  for (const [id, p] of Object.entries(v.permissions)) {
    if (p.state === 'pending') {
      next[id] = { ...p, state: 'cancelled' };
      changed = true;
    } else next[id] = p;
  }
  if (changed) v.permissions = next;
  for (const item of v.items) {
    if ((item.kind === 'text' || item.kind === 'thinking') && item.streaming) {
      put(v, null, { ...item, streaming: false }, false);
    }
  }
  forgetWriting(v);
}

/** Nothing is being written any more: forget what was known of the blocks that were. */
function forgetWriting(v: View) {
  v._.blocks.clear();
  v._.open.clear();
  v._.drafts.clear();
  v._.late.clear();
}

/** Close out anything still shown as in flight (used when the process is gone). */
export function settle(v: View) {
  settleTools(v, Date.now());
}

/**
 * The view was put together from the log while its session works. The log says
 * that a block of the model's answer was started, not what it holds so far, so
 * what is written of such a block from here on is the end of it without its
 * start. Those blocks wait for the whole of them instead.
 */
export function joined(v: View) {
  for (const blocks of v._.open.values()) for (const block of blocks) v._.late.add(block.key);
}

/** The harness stopped waiting for the model, or stopped trying again: an answer is coming in. */
function answered(v: View) {
  if (v.meta.activity === 'requesting' || v.meta.activity === 'retrying') {
    v.meta = { ...v.meta, activity: null, activitySince: undefined, retry: undefined };
  }
}

// ---- entry point ---------------------------------------------------------

export function apply(v: View, e: Envelope) {
  if (e.seq > 0) {
    if (e.seq <= v.lastSeq) return;
    v.lastSeq = e.seq;
  }
  // A harness that has said something is up.
  if (e.kind === 'h' && v.meta.activity === 'starting') v.meta = { ...v.meta, activity: null, activitySince: undefined };
  if (e.kind === 'in') input(v, e);
  else if (e.kind === 'oak') oak(v, e);
  // Claude Code events carry a `type`; Codex speaks JSON-RPC (`method` or `id`).
  else if (e.data?.type === undefined) codex(v, e);
  else claude(v, e);
}

function input(v: View, e: Envelope) {
  const d = e.data;
  if (d.type === 'user') {
    dropWaiting(v);
    const item: UserItem = { kind: 'user', key: key('u'), ts: e.ts, seq: e.seq, text: d.text ?? '' };
    if (d.steer) item.steer = true;
    if (d.queued) {
      item.queued = true;
      setQueue(v, v.queue.items.filter((q) => q.id !== d.queued));
    }
    put(v, null, item, true);
    v._.prompt = { seq: e.seq, text: String(d.text ?? '').trim().slice(0, 240) };
  } else if (typeof d.type === 'string' && d.type.startsWith('queue_')) {
    queueEvent(v, e);
  } else if (d.type === 'interrupt') {
    v._.interrupted = true;
    notice(v, e.ts, 'info', 'Interrupted');
  } else if (d.type === 'trust_answer') {
    // A yes waits for the harness to record it; a no stands for the conversation.
    if (d.trusted === false) {
      v.trust = { state: 'declined', directory: d.directory ?? v.trust?.directory ?? null, held: v.trust?.held ?? [] };
      notice(v, e.ts, 'info', `Left ${d.directory ?? 'the folder'} untrusted. The agent goes on without what was held back, and this conversation does not ask again.`);
    }
  } else if (d.type === 'permission') {
    const req = v.permissions[d.request_id];
    if (!req) return;
    const allowed = d.decision?.behavior === 'allow';
    v.permissions = { ...v.permissions, [d.request_id]: { ...req, state: allowed ? 'allowed' : 'denied' } };
    if (req.toolUseId) {
      // Restart the clock on approval so the row shows run time, not time spent waiting on the user.
      const patch: Partial<ToolItem> = allowed ? { status: 'running', ts: e.ts } : { status: 'denied', endTs: e.ts };
      // Keep the answers the user picked so the row can show them.
      if (allowed && d.decision?.updatedInput) patch.input = d.decision.updatedInput;
      patchTool(v, req.toolUseId, patch);
    }
  }
}

// ---- the queue -----------------------------------------------------------
// The same events, read the same way, as the backend's queue.rs.

function setQueue(v: View, items: Queued[], held = v.queue.held) {
  // An empty queue has nothing to hold back.
  v.queue = { items, held: items.length ? held : null };
}

function queueEvent(v: View, e: Envelope) {
  const d = e.data;
  const items = v.queue.items;
  switch (d.type) {
    case 'queue_add':
      if (e.kind === 'in' && d.id && !items.some((q) => q.id === d.id)) {
        setQueue(v, [...items, { id: d.id, text: d.text ?? '', ts: e.ts }]);
      }
      break;
    case 'queue_edit':
      if (typeof d.text === 'string') setQueue(v, items.map((q) => (q.id === d.id ? { ...q, text: d.text } : q)));
      break;
    case 'queue_remove':
      setQueue(v, items.filter((q) => q.id !== d.id));
      break;
    case 'queue_move': {
      const from = items.findIndex((q) => q.id === d.id);
      if (from < 0) break;
      const next = items.slice();
      const [moved] = next.splice(from, 1);
      next.splice(Math.min(Number(d.index) || 0, next.length), 0, moved);
      setQueue(v, next);
      break;
    }
    case 'queue_clear':
      setQueue(v, []);
      break;
    case 'queue_hold':
      setQueue(v, items, d.held ? ((d.why as HoldReason | undefined) ?? 'paused') : null);
      break;
  }
}

function oak(v: View, e: Envelope) {
  const d = e.data;
  if (typeof d.type === 'string' && d.type.startsWith('queue_')) {
    queueEvent(v, e);
    return;
  }
  switch (d.type) {
    case 'turn_start':
      v._.interrupted = false;
      v.turns = [...v.turns, { n: d.turn, startTs: e.ts, from: d.snapshot ?? null, to: null, files: null, edits: [] }];
      break;
    case 'turn_end': {
      patchTurn(v, d.turn, {
        endTs: e.ts,
        from: d.from ?? null,
        to: d.to ?? null,
        files: Array.isArray(d.files) ? d.files : null,
        durationMs: d.duration_ms,
        aborted: !!d.aborted,
      });
      v.meta = { ...v.meta, activity: null, activitySince: undefined, retry: undefined };
      // An interrupted block never gets its stop event, and a call the model did not finish writing never ran.
      for (const item of v.items) {
        if ((item.kind === 'text' || item.kind === 'thinking') && item.streaming) {
          put(v, null, { ...item, streaming: false }, false);
        } else if (item.kind === 'tool' && item.status === 'streaming') {
          patchTool(v, item.id, { status: 'cancelled', endTs: e.ts, written: undefined });
        }
      }
      // A check the harness never called off is over with the turn.
      for (const tool of [...v._.tools.values()]) {
        if (tool.checking) patchTool(v, tool.id, { checking: undefined });
      }
      forgetWriting(v);
      put(v, null, { kind: 'turn', key: `turn${d.turn}`, ts: e.ts, n: d.turn }, true);
      break;
    }
    // The harness's count of what the session has cost, read while a turn runs.
    // It runs on across processes, so the turn's share is what it grew by.
    case 'cost': {
      const total = Number(d.total_usd);
      if (!Number.isFinite(total)) break;
      v._.costBase ??= total;
      v.meta = { ...v.meta, runningCostUsd: Math.max(0, total - v._.costBase) };
      break;
    }
    // The same events, read the same way, as the backend's trust.rs.
    case 'trust_ask':
      v.trust = {
        state: v.trust?.state === 'declined' ? 'declined' : 'asked',
        directory: typeof d.directory === 'string' ? d.directory : null,
        held: Array.isArray(d.held) ? d.held.filter((h: unknown) => typeof h === 'string') : [],
      };
      break;
    case 'trust_recorded': {
      const where = d.directory ?? 'the folder';
      if (d.recorded !== true) {
        notice(v, e.ts, 'warn', `Trust for ${where} was not recorded.`, d.error || undefined);
        break;
      }
      v.trust = { state: 'trusted', directory: d.directory ?? null, held: [] };
      const when =
        d.restart === 'now'
          ? "The agent starts again now, with the folder's whole setup."
          : d.restart === 'later'
            ? "The agent starts again with the folder's whole setup once it is idle."
            : "The agent starts with the folder's whole setup from now on.";
      notice(v, e.ts, 'info', `You trusted ${where}. ${when}`);
      break;
    }
    case 'process':
      // A new process says what it starts from before its first turn.
      if (d.state === 'started') {
        v._.costBase = undefined;
        v.meta = { ...v.meta, runningCostUsd: 0, activity: 'starting', activitySince: e.ts };
        // It says again what it holds back, if it still does.
        if (v.trust?.state === 'asked') v.trust = null;
      }
      // Oak came back to a harness that kept working while no Oak was attached.
      if (d.state === 'attached') {
        notice(v, e.ts, 'info', 'Oak reconnected to the agent, which kept working while Oak was away.');
      }
      if (d.state === 'exited') {
        settleTools(v, e.ts);
        v.meta = { ...v.meta, activity: null, activitySince: undefined, retry: undefined, tasks: [] };
        if (d.lost) {
          notice(v, e.ts, 'warn', 'The harness no longer has the earlier conversation. Your next message starts a new one.');
        } else if (!d.expected) {
          const code = d.code === null || d.code === undefined ? 'a signal' : `code ${d.code}`;
          notice(v, e.ts, 'error', `The harness process exited with ${code}.`, d.stderr || undefined);
        }
      }
      break;
    case 'error':
      notice(v, e.ts, 'error', d.message ?? 'Error');
      break;
    // Not logged: the first prompt of a session whose worktree is being made.
    // The logged prompt replaces it once the harness is running there.
    case 'preparing':
      dropWaiting(v);
      put(v, null, { kind: 'user', key: WAITING, ts: e.ts, text: d.text ?? '' }, true);
      v.meta = { ...v.meta, activity: 'preparing' };
      break;
    case 'prepare_failed':
      dropWaiting(v);
      v.meta = { ...v.meta, activity: null };
      break;
    // Something the brain told the agent unasked. It hangs on the tool call
    // that caused it when there is one, and the trace shows it either way.
    case 'brain': {
      const note: BrainNote = {
        moment: d.moment,
        ts: e.ts,
        text: d.text ?? '',
        refs: Array.isArray(d.refs) ? d.refs : [],
        path: d.path ?? undefined,
      };
      const toolId = d.tool_use_id ?? (d.request_id ? v.permissions[d.request_id]?.toolUseId : undefined);
      const tool = toolId ? v._.tools.get(toolId) : undefined;
      if (tool) commitTool(v, { ...tool, notes: [...(tool.notes ?? []), note] });
      else put(v, null, { kind: 'brain', key: key('b'), ts: e.ts, note }, true);
      break;
    }
    // Oak kept a copy of something the agent made. A version found in an old
    // log arrives long after its tool call and says when it was made (`at`).
    case 'artifact': {
      const toolId: string | undefined = d.tool_use_id ?? undefined;
      const version: ArtifactVersion = {
        n: d.version ?? 1,
        title: d.title ?? null,
        name: d.name ?? 'artifact',
        mime: d.mime ?? 'application/octet-stream',
        file: d.file,
        bytes: d.bytes ?? 0,
        turn: d.turn ?? 0,
        ts: d.at ?? e.ts,
        toolId,
        prompt: (toolId ? v._.asked.get(toolId) : undefined) ?? (d.at ? undefined : v._.prompt),
      };
      const at = v.artifacts.findIndex((a) => a.id === d.id);
      if (at < 0) {
        v.artifacts = [...v.artifacts, { id: d.id, kind: d.kind ?? 'file', path: d.path ?? null, versions: [version] }];
      } else {
        const next = v.artifacts.slice();
        const versions = [...next[at].versions.filter((x) => x.n !== version.n), version].sort((a, b) => a.n - b.n);
        next[at] = { ...next[at], versions };
        v.artifacts = next;
      }
      const tool = toolId ? v._.tools.get(toolId) : undefined;
      if (tool) commitTool(v, { ...tool, made: [...(tool.made ?? []), { id: d.id, version: version.n }] });
      break;
    }
    // A tool call wrote a file to a temp directory. Oak only notes where; the
    // panel asks the disk which of them still exist.
    case 'scratch': {
      if (typeof d.path !== 'string') break;
      const toolId: string | undefined = d.tool_use_id ?? undefined;
      const prompt = (toolId ? v._.asked.get(toolId) : undefined) ?? (d.at ? undefined : v._.prompt);
      v.scratch = { ...v.scratch, [d.path]: { turn: d.turn ?? 0, ts: d.at ?? e.ts, toolId, prompt } };
      const tool = toolId ? v._.tools.get(toolId) : undefined;
      if (tool && !tool.scratch?.includes(d.path)) commitTool(v, { ...tool, scratch: [...(tool.scratch ?? []), d.path] });
      break;
    }
    // A stretch of the conversation summed up for the user. The newest summary of a stretch wins.
    case 'summary': {
      if (typeof d.id !== 'string' || !Array.isArray(d.parts)) break;
      const parts = d.parts.filter(
        (p: any) => (typeof p?.text === 'string' && p.text) || (typeof p?.keep === 'number' && p.keep > 0),
      );
      v.summaries = { ...v.summaries, [d.id]: { id: d.id, turn: d.turn ?? 0, parts, ts: e.ts } };
      break;
    }
    // The tasks of a turn as they stood when asked. The newest list of a turn is the list.
    case 'checklist': {
      if (typeof d.turn !== 'number' || !Array.isArray(d.tasks)) break;
      const tasks: ChecklistTask[] = d.tasks
        .filter((t: any) => typeof t?.text === 'string' && t.text)
        .map((t: any) => ({ text: t.text, state: t.state === 'done' || t.state === 'doing' ? t.state : 'todo' }));
      v.checklists = { ...v.checklists, [d.turn]: { turn: d.turn, tasks, final: !!d.final, ts: e.ts } };
      break;
    }
    case 'worktree': {
      v.meta = { ...v.meta, activity: null };
      const from = d.base ? `, from ${d.base}` : '';
      notice(v, e.ts, 'info', `Working on new branch ${d.branch}${from}`);
      break;
    }
  }
}

// ---- Claude Code events --------------------------------------------------

function claude(v: View, e: Envelope) {
  const d = e.data;
  switch (d.type) {
    case 'system':
      return system(v, e);
    case 'stream_event':
      return stream(v, e);
    case 'assistant':
      return assistant(v, e);
    case 'user':
      return user(v, e);
    case 'result':
      return result(v, e);
    case 'control_request':
      return permission(v, e);
    case 'control_response':
      if (d.response?.subtype === 'error' && d.response.error) notice(v, e.ts, 'warn', String(d.response.error));
      return;
    case 'control_cancel_request': {
      const req = v.permissions[d.request_id];
      if (req && req.state === 'pending') {
        v.permissions = { ...v.permissions, [d.request_id]: { ...req, state: 'cancelled' } };
        if (req.toolUseId) patchTool(v, req.toolUseId, { status: 'cancelled', endTs: e.ts });
      }
      return;
    }
  }
}

function system(v: View, e: Envelope) {
  const d = e.data;
  switch (d.subtype) {
    case 'init':
      v.meta = { ...v.meta, model: d.model, permissionMode: d.permissionMode, cwd: d.cwd };
      break;
    case 'status': {
      const activity: string | null = d.status ?? null;
      // While it compacts the harness repeats itself to say how far it is. Each "requesting" is a new request.
      const same = activity === 'compacting' && v.meta.activity === 'compacting';
      v.meta = {
        ...v.meta,
        activity,
        activitySince: same ? v.meta.activitySince : activity ? e.ts : undefined,
        retry: undefined,
        permissionMode: d.permissionMode ?? v.meta.permissionMode,
      };
      break;
    }
    // A call has waited a while on the harness's own check of whether it may run. Told for show only,
    // and an end to it can go missing, so whatever else is heard of the call ends it too.
    case 'permission_check_status': {
      const tool = v._.tools.get(d.tool_use_id);
      if (!tool || tool.endTs !== undefined) break;
      if (d.status === 'checking') patchTool(v, tool.id, { checking: e.ts });
      else if (tool.checking) patchTool(v, tool.id, { checking: undefined });
      break;
    }
    // The harness refused the call by itself: a rule, or auto mode's check. Its result, an error, says why.
    case 'permission_denied':
      patchTool(v, d.tool_use_id, { status: 'denied', endTs: e.ts, checking: undefined });
      break;
    case 'thinking_tokens': {
      for (let i = v.items.length - 1; i >= 0; i--) {
        const item = v.items[i];
        if (item.kind === 'thinking' && item.streaming) {
          put(v, null, { ...item, tokens: d.estimated_tokens }, false);
          break;
        }
      }
      break;
    }
    case 'compact_boundary':
      notice(v, e.ts, 'info', 'Conversation compacted');
      break;
    case 'background_tasks_changed':
      v.meta = { ...v.meta, tasks: Array.isArray(d.tasks) ? d.tasks : [] };
      break;
    case 'task_started':
      if (d.task_id && d.description) v._.tasks.set(d.task_id, { what: d.description, background: !!d.is_backgrounded });
      if (d.task_id && d.task_type === 'local_agent') agentStarted(v, e);
      break;
    case 'task_updated': {
      const task = v._.tasks.get(d.task_id);
      if (task && d.patch?.is_backgrounded) task.background = true;
      const ended = AGENT_ENDS[d.patch?.status];
      patchAgent(v, v._.agentTasks.get(d.task_id), (agent) => ({
        ...(d.patch?.is_backgrounded ? { background: true } : null),
        ...(ended ? agentEnd(agent, ended, e.ts) : null),
      }));
      break;
    }
    case 'task_progress': {
      const tokens = d.usage?.total_tokens;
      if (typeof tokens === 'number') patchAgent(v, v._.agentTasks.get(d.task_id), () => ({ tokens }));
      break;
    }
    case 'task_notification': {
      const ended = AGENT_ENDS[d.status];
      if (ended) {
        patchAgent(v, v._.agentTasks.get(d.task_id), (agent) => ({
          ...agentEnd(agent, ended, e.ts),
          tokens: typeof d.usage?.total_tokens === 'number' ? d.usage.total_tokens : agent.tokens,
        }));
      }
      // An agent's summary is its whole answer, so name the task instead of quoting it.
      const task = v._.tasks.get(d.task_id);
      const what = task?.what ?? String(d.summary ?? '').split('\n')[0].slice(0, 140);
      const how = d.status === 'completed' ? 'Background task finished' : `Background task ${d.status ?? 'ended'}`;
      // The harness also reports commands the agent waited for. Their rows already say they ended.
      const routine = d.status === 'completed' && task?.background === false;
      if (what) notice(v, e.ts, d.status === 'failed' ? 'warn' : 'info', `${how}: ${what}`, undefined, routine);
      break;
    }
    case 'api_retry':
      v.meta = {
        ...v.meta,
        activity: 'retrying',
        activitySince: v.meta.activity === 'retrying' ? v.meta.activitySince : e.ts,
        retry: {
          attempt: typeof d.attempt === 'number' ? d.attempt : 1,
          max: typeof d.max_retries === 'number' ? d.max_retries : undefined,
          at: typeof d.retry_delay_ms === 'number' ? e.ts + d.retry_delay_ms : undefined,
          error: typeof d.error === 'string' ? d.error : undefined,
        },
      };
      break;
  }
}

// ---- subagents -----------------------------------------------------------
// A subagent hangs on the tool call that started it: its messages name that
// call as their parent, and the harness reports on it as a task of its own.

/** How the harness says a task ended, as a subagent's status. */
const AGENT_ENDS: Record<string, AgentStatus> = { completed: 'done', failed: 'failed', killed: 'stopped', stopped: 'stopped' };

/**
 * The harness set a subagent to work: the one a tool call just started, or one
 * that ran before and was sent a message, which goes by the same task id.
 */
function agentStarted(v: View, e: Envelope) {
  const d = e.data;
  const starter = v._.tools.get(d.tool_use_id);
  const known = v._.agentTasks.get(d.task_id);
  const tool = v._.tools.get(known ?? d.tool_use_id);
  // A message to a subagent this log never saw start is not a subagent of its own.
  if (!tool || (!known && tool.name === 'SendMessage')) return;
  // Other calls start one too, such as a skill that runs in an agent of its own.
  const was = tool.agent ?? newAgent(v, v._.parent.get(tool.id));
  const asked = d.prompt ?? starter?.input?.prompt ?? starter?.input?.message;
  v._.agentTasks.set(d.task_id, tool.id);
  commitTool(v, {
    ...tool,
    agent: {
      ...was,
      taskId: d.task_id,
      type: d.subagent_type ?? was.type,
      description: was.description ?? d.description,
      status: 'running',
      background: !!d.is_backgrounded,
      endTs: undefined,
      // A run still open is over once the next one starts.
      runs: [...closeRun(was.runs, e.ts), { ts: e.ts, prompt: typeof asked === 'string' ? asked : '', at: tool.children.length }],
    },
  });
}

/** The runs with the last one ended, if it was still open. The same runs if not. */
function closeRun(runs: AgentRun[], ts: number): AgentRun[] {
  const last = runs[runs.length - 1];
  return last && last.endTs === undefined ? [...runs.slice(0, -1), { ...last, endTs: ts }] : runs;
}

/** A subagent that stopped working, however it came to. The harness tells an end more than once; the first telling is when. */
function agentEnd(agent: AgentInfo, status: AgentStatus, ts: number): Partial<AgentInfo> {
  return { status, endTs: agent.endTs ?? ts, runs: closeRun(agent.runs, ts) };
}

/** What the result of the call that started a subagent says of it. */
function agentAfterResult(agent: AgentInfo, status: ToolItem['status'], r: any, ts: number): AgentInfo {
  const known: AgentInfo = { ...agent, taskId: agent.taskId ?? r?.agentId, model: r?.resolvedModel ?? agent.model };
  // Started without waiting for it: the result only says it is on its way, and the task says when it ends.
  if (status === 'done' && (agent.background || r?.isAsync)) return { ...known, background: true };
  if (agent.status !== 'running') return known;
  return {
    ...known,
    ...agentEnd(agent, status === 'done' ? 'done' : status === 'denied' ? 'stopped' : 'failed', ts),
    tokens: typeof r?.totalTokens === 'number' ? r.totalTokens : agent.tokens,
  };
}

function blockId(d: any, index: number) {
  return `${d.parent_tool_use_id ?? ''}|${d.api_message_id ?? ''}|${index}`;
}

function stream(v: View, e: Envelope) {
  const d = e.data;
  const ev = d.event;
  const parent: string | null = d.parent_tool_use_id ?? null;
  const msg: string = d.api_message_id ?? '';
  if (ev.type === 'content_block_start') {
    if (!parent) answered(v);
    const block = ev.content_block ?? {};
    const id = blockId(d, ev.index);
    let item: Item | undefined;
    if (block.type === 'text') {
      item = { kind: 'text', key: key('t'), ts: e.ts, text: block.text ?? '', streaming: true };
    } else if (block.type === 'thinking') {
      item = { kind: 'thinking', key: key('k'), ts: e.ts, text: block.thinking ?? '', streaming: true };
    } else if (block.type === 'tool_use' && !v._.tools.has(block.id)) {
      item = { ...newTool(v, e, block, parent, 'streaming'), written: 0 };
    }
    if (!item) return;
    put(v, parent, item, true);
    v._.blocks.set(id, item.key);
    const open = v._.open.get(msg) ?? [];
    open.push({ type: block.type, key: item.key, parent });
    v._.open.set(msg, open);
  } else if (ev.type === 'content_block_delta') {
    const k = v._.blocks.get(blockId(d, ev.index));
    if (!k) return;
    // The end of something whose start was missed is not shown: the whole of it follows.
    if (v._.late.has(k)) return;
    const item = findItem(v, parent, k);
    if (!item) return;
    if (ev.delta?.type === 'text_delta' && item.kind === 'text') {
      put(v, parent, { ...item, text: item.text + (ev.delta.text ?? '') }, false);
    } else if (ev.delta?.type === 'thinking_delta' && item.kind === 'thinking') {
      // A model whose thoughts are kept back sends these empty.
      if (ev.delta.thinking) put(v, parent, { ...item, text: item.text + ev.delta.thinking }, false);
    } else if (ev.delta?.type === 'input_json_delta' && item.kind === 'tool' && item.status === 'streaming') {
      writeCall(v, item, ev.delta.partial_json ?? '');
    }
  } else if (ev.type === 'content_block_stop') {
    const id = blockId(d, ev.index);
    const k = v._.blocks.get(id);
    v._.blocks.delete(id);
    if (!k) return;
    const item = findItem(v, parent, k);
    if (item && (item.kind === 'text' || item.kind === 'thinking') && item.streaming) {
      put(v, parent, { ...item, streaming: false }, false);
    }
  }
}

/** What a call names a file by. Half of a path reads as another path, so these are shown whole or not at all. */
const WHOLE_ONLY = new Set(['file_path', 'notebook_path']);

/**
 * The model wrote some more of a call. What it has written so far is read as
 * far as it goes, so the call can say what it is about before it is whole:
 * less and less often as it grows, since each reading takes all of it.
 */
function writeCall(v: View, tool: ToolItem, more: string) {
  if (!more) return;
  const draft = v._.drafts.get(tool.id) ?? { text: '', read: 0 };
  draft.text += more;
  v._.drafts.set(tool.id, draft);
  let input = tool.input;
  if (draft.text.length - draft.read >= Math.max(48, draft.read >> 4)) {
    draft.read = draft.text.length;
    const read = partialJson(draft.text, WHOLE_ONLY);
    if (read && typeof read === 'object' && !Array.isArray(read)) input = read;
  }
  commitTool(v, { ...tool, input, written: draft.text.length });
}

/** A tool call as it first shows up. One that starts a subagent is marked as such from the start. */
function newTool(v: View, e: Envelope, block: any, parent: string | null, status: ToolItem['status']): ToolItem {
  const tool: ToolItem = { kind: 'tool', key: `tool:${block.id}`, ts: e.ts, id: block.id, name: block.name, input: {}, status, children: [] };
  if (parent) v._.parent.set(block.id, parent);
  if (AGENT_TOOLS.has(block.name)) tool.agent = newAgent(v, parent);
  return tool;
}

function newAgent(v: View, parent: string | null | undefined): AgentInfo {
  const agent: AgentInfo = { status: 'running', background: false, runs: [], turn: currentTurn(v)?.n };
  if (parent && v._.tools.get(parent)?.agent) agent.parent = parent;
  return agent;
}

/** Take the streamed placeholder for a block of this message, if there is one. */
function claim(v: View, msg: string, type: string, toolId?: string) {
  const open = v._.open.get(msg);
  if (!open) return undefined;
  const i = open.findIndex((b) => b.type === type && (!toolId || b.key === `tool:${toolId}`));
  if (i < 0) return undefined;
  const [hit] = open.splice(i, 1);
  if (!open.length) v._.open.delete(msg);
  return hit;
}

function assistant(v: View, e: Envelope) {
  const d = e.data;
  const message = d.message ?? {};
  const parent: string | null = d.parent_tool_use_id ?? null;
  const local = d.local_command_run !== undefined || d.local_command_source !== undefined;
  const synthetic = message.model === '<synthetic>';
  const usage = message.usage;
  // A request that was being tried again got its answer, whoever's it was: a retry does not say.
  if (!synthetic && !local && v.meta.activity === 'retrying') answered(v);
  if (!parent && !synthetic && usage) {
    const tokens =
      (usage.input_tokens ?? 0) + (usage.cache_read_input_tokens ?? 0) + (usage.cache_creation_input_tokens ?? 0);
    if (tokens > 0) v.meta = { ...v.meta, contextTokens: tokens + (usage.output_tokens ?? 0) };
  }
  for (const block of message.content ?? []) {
    if (block.type === 'text') {
      if (!block.text) continue;
      if (local) {
        put(v, parent, { kind: 'local', key: key('l'), ts: e.ts, text: block.text }, true);
        continue;
      }
      const hit = claim(v, message.id, 'text');
      const prev = hit && (findItem(v, hit.parent, hit.key) as TextItem | undefined);
      if (prev) put(v, hit!.parent, { ...prev, seq: e.seq, text: block.text, streaming: false }, false);
      else put(v, parent, { kind: 'text', key: key('t'), ts: e.ts, seq: e.seq, text: block.text, streaming: false }, true);
    } else if (block.type === 'thinking' || block.type === 'redacted_thinking') {
      const hit = claim(v, message.id, 'thinking');
      const prev = hit && (findItem(v, hit.parent, hit.key) as ThinkingItem | undefined);
      // How far the thought had come is only told while it lasts, and the log does not keep it.
      const patch = { text: block.thinking ?? '', streaming: false, durationMs: d.thinking_duration_ms, tokens: undefined };
      if (prev) put(v, hit!.parent, { ...prev, ...patch, text: patch.text || prev.text }, false);
      else put(v, parent, { kind: 'thinking', key: key('k'), ts: e.ts, ...patch }, true);
    } else if (block.type === 'tool_use') {
      claim(v, message.id, 'tool_use', block.id);
      const existing = v._.tools.get(block.id);
      if (existing) {
        // The call runs from here on. Until now the model was still writing it.
        const written = existing.status === 'streaming';
        const status = written ? 'running' : existing.status;
        v._.drafts.delete(block.id);
        commitTool(v, { ...existing, ts: written ? e.ts : existing.ts, name: block.name, input: block.input ?? {}, status, written: undefined });
      } else {
        put(v, parent, { ...newTool(v, e, block, parent, 'running'), input: block.input ?? {} }, true);
      }
    }
  }
  // A subagent's own messages say which model it runs on.
  if (parent && !synthetic && typeof message.model === 'string') {
    patchAgent(v, parent, (agent) => (agent.model ? null : { model: message.model }));
  }
}

const TAG = /<\/?(local-command-stdout|local-command-stderr|command-name|command-message|command-args)>/g;

function user(v: View, e: Envelope) {
  const d = e.data;
  const content = d.message?.content;
  const parent: string | null = d.parent_tool_use_id ?? null;
  if (typeof content === 'string') {
    // Replayed output of a local command such as a model switch.
    if (d.isReplay && content.includes('<local-command-')) {
      const text = content.replace(TAG, '').trim();
      if (text) put(v, parent, { kind: 'local', key: key('l'), ts: e.ts, text }, true);
    }
    return;
  }
  if (!Array.isArray(content)) return;
  for (const block of content) {
    if (block.type !== 'tool_result') continue;
    const tool = v._.tools.get(block.tool_use_id);
    if (!tool) continue;
    const denied = tool.status === 'denied';
    const status = denied ? 'denied' : block.is_error ? 'error' : 'done';
    const agent = tool.agent && agentAfterResult(tool.agent, status, d.tool_use_result, e.ts);
    if (agent?.taskId) v._.agentTasks.set(agent.taskId, tool.id);
    commitTool(v, {
      ...tool,
      status,
      result: block.content,
      structured: d.tool_use_result,
      endTs: e.ts,
      checking: undefined,
      ...(agent ? { agent } : null),
    });
    v.meta = { ...v.meta, toolsDone: v.meta.toolsDone + 1 };
    if (!block.is_error && EDIT_TOOLS.has(tool.name)) recordEdit(v, tool.id, d.tool_use_result);
  }
}

function recordEdit(v: View, toolId: string, r: any) {
  const turn = currentTurn(v);
  const path = r?.filePath ?? r?.file_path ?? r?.notebook_path;
  if (!turn || !path) return;
  const hunks = Array.isArray(r.structuredPatch) ? r.structuredPatch : [];
  const created = r.type === 'create' || (r.originalFile === null && !hunks.length);
  const edit = { toolId, path, created, hunks, content: created ? (r.content ?? '') : undefined };
  patchTurn(v, turn.n, { edits: [...turn.edits, edit] });
}

function result(v: View, e: Envelope) {
  const d = e.data;
  const usage = d.modelUsage && v.meta.model ? d.modelUsage[v.meta.model] : undefined;
  v.meta = {
    ...v.meta,
    activity: null,
    activitySince: undefined,
    retry: undefined,
    costUsd: d.total_cost_usd ?? v.meta.costUsd,
    // The turn's cost is the turn's from here on, and the next one counts from this total.
    runningCostUsd: 0,
    contextWindow: usage?.contextWindow ?? v.meta.contextWindow,
  };
  if (typeof d.total_cost_usd === 'number') v._.costBase = d.total_cost_usd;
  // `total_cost_usd` runs on for as long as the process lives; this is the turn's own share.
  const turn = currentTurn(v);
  const since = d.model_usage_since_last_result;
  if (turn && since && typeof since === 'object') {
    let costUsd = 0;
    let outputTokens = 0;
    for (const m of Object.values<any>(since)) {
      costUsd += m?.costUSD ?? 0;
      outputTokens += m?.outputTokens ?? 0;
    }
    patchTurn(v, turn.n, { costUsd, outputTokens });
  }
  const failed = d.is_error || (typeof d.subtype === 'string' && d.subtype.startsWith('error'));
  if (failed && !v._.interrupted) {
    let detail = Array.isArray(d.errors) ? d.errors.join('\n') : undefined;
    const text = typeof d.result === 'string' && d.result ? d.result : `Turn ended: ${d.subtype}`;
    const last = v.items[v.items.length - 1];
    if (last?.kind === 'text' && last.text.trim() === text.trim()) v.items = v.items.slice(0, -1);
    if (/\/login/.test(text)) {
      detail = "This client is not signed in. Run its command in a terminal, use /login there, then send again.";
    }
    notice(v, e.ts, 'error', text, detail);
  }
}

function permission(v: View, e: Envelope) {
  const d = e.data;
  const r = d.request ?? {};
  if (r.subtype !== 'can_use_tool') return;
  const req: PermissionReq = {
    requestId: d.request_id,
    toolUseId: r.tool_use_id,
    toolName: r.tool_name,
    input: r.input ?? {},
    description: r.description,
    reason: r.decision_reason,
    blockedPath: r.blocked_path,
    suggestions: Array.isArray(r.permission_suggestions) ? r.permission_suggestions : [],
    state: 'pending',
    ts: e.ts,
  };
  v.permissions = { ...v.permissions, [req.requestId]: req };
  if (req.toolUseId) patchTool(v, req.toolUseId, { status: 'awaiting', requestId: req.requestId, checking: undefined });
}

// ---- Codex events ----------------------------------------------------------

/** "/usr/bin/bash -lc 'wc -l a.txt'" reads better as "wc -l a.txt". */
function unwrapShell(command: string): string {
  const m = /^(?:\S*\/)?(?:bash|zsh|sh)\s+-l?c\s+(['"])([\s\S]*)\1$/.exec(command.trim());
  return m ? m[2] : command;
}

function upsertTool(v: View, e: Envelope, id: string, name: string, input: any, patch: Partial<ToolItem>) {
  const existing = v._.tools.get(id);
  if (existing) {
    const keep = input && Object.keys(input).length ? input : existing.input;
    commitTool(v, { ...existing, name, input: keep, ...patch });
  } else {
    put(
      v,
      null,
      { kind: 'tool', key: `tool:${id}`, ts: e.ts, id, name, input: input ?? {}, status: 'running', children: [], ...patch },
      true,
    );
  }
}

const HIDDEN_ITEMS = new Set(['userMessage', 'hookPrompt', 'functionCallOutput']);

function codexItem(v: View, e: Envelope, item: any, done: boolean) {
  if (!item || HIDDEN_ITEMS.has(item.type)) return;
  const k = `cx:${item.id}`;
  switch (item.type) {
    case 'agentMessage': {
      const prev = findItem(v, null, k) as TextItem | undefined;
      const seq = done ? e.seq : undefined;
      if (prev) put(v, null, { ...prev, seq, text: done ? (item.text ?? prev.text) : prev.text, streaming: !done }, false);
      else if (item.text || !done) {
        put(v, null, { kind: 'text', key: k, ts: e.ts, seq, text: item.text ?? '', streaming: !done }, true);
      }
      return;
    }
    case 'reasoning': {
      const text = [...(item.summary ?? []), ...(item.content ?? [])].join('\n\n');
      const prev = findItem(v, null, k) as ThinkingItem | undefined;
      if (prev) {
        const durationMs = done ? e.ts - prev.ts : undefined;
        put(v, null, { ...prev, text: text || prev.text, streaming: !done, durationMs }, false);
      } else if (!done) {
        put(v, null, { kind: 'thinking', key: k, ts: e.ts, text, streaming: true }, true);
      }
      return;
    }
    case 'commandExecution': {
      const actions = item.commandActions ?? [];
      const command = actions.length === 1 && actions[0].command ? actions[0].command : unwrapShell(item.command ?? '');
      const failed = item.status === 'failed' || (typeof item.exitCode === 'number' && item.exitCode !== 0);
      const output = item.aggregatedOutput ?? v._.tools.get(item.id)?.structured?.stdout ?? '';
      upsertTool(
        v,
        e,
        item.id,
        'Bash',
        { command },
        done
          ? {
              status: item.status === 'declined' ? 'denied' : failed ? 'error' : 'done',
              result: output,
              structured: { stdout: output },
              endTs: e.ts,
            }
          : {},
      );
      if (done) v.meta = { ...v.meta, toolsDone: v.meta.toolsDone + 1 };
      return;
    }
    case 'fileChange': {
      const changes: FileChange[] = Array.isArray(item.changes) ? item.changes : [];
      const status = item.status === 'declined' ? 'denied' : item.status === 'failed' ? 'error' : 'done';
      upsertTool(v, e, item.id, 'Patch', { changes }, done ? { status, endTs: e.ts } : {});
      if (done) {
        v.meta = { ...v.meta, toolsDone: v.meta.toolsDone + 1 };
        const turn = currentTurn(v);
        if (turn && status === 'done') {
          const edits = changes.map((change) => ({
            toolId: item.id,
            path: change.path,
            created: change.kind?.type === 'add',
            hunks: [],
            change,
          }));
          patchTurn(v, turn.n, { edits: [...turn.edits, ...edits] });
        }
      }
      return;
    }
    case 'mcpToolCall': {
      const result = item.error ?? item.result;
      // A result's content blocks read like any other tool result; anything else is shown raw.
      const blocks = !item.error && Array.isArray(item.result?.content) && item.result.content.length ? item.result.content : null;
      upsertTool(
        v,
        e,
        item.id,
        `mcp__${item.server}__${item.tool}`,
        item.arguments ?? {},
        done
          ? {
              status: item.error || item.result?.isError ? 'error' : 'done',
              result: blocks ?? (result === undefined || result === null ? '' : JSON.stringify(result, null, 2)),
              endTs: e.ts,
            }
          : {},
      );
      return;
    }
    case 'webSearch':
      upsertTool(v, e, item.id, 'WebSearch', { query: item.query ?? '' }, done ? { status: 'done', endTs: e.ts } : {});
      return;
    default:
      upsertTool(v, e, item.id, item.type, {}, done ? { status: 'done', endTs: e.ts } : {});
  }
}

function codexApproval(v: View, e: Envelope) {
  const d = e.data;
  const p = d.params ?? {};
  const command = d.method === 'item/commandExecution/requestApproval';
  const tool = v._.tools.get(p.itemId);
  // Codex says which decisions it will take; offer the lasting ones as buttons.
  const suggestions: any[] = [];
  for (const decision of p.availableDecisions ?? []) {
    const rule = decision?.acceptWithExecpolicyAmendment?.execpolicy_amendment;
    if (Array.isArray(rule)) {
      // The rule is an argv prefix; drop a leading `bash -lc` so the label shows the command.
      const shell = /(^|\/)(bash|zsh|sh)$/.test(rule[0] ?? '') && /^-l?c$/.test(rule[1] ?? '');
      const words = (shell ? rule.slice(2) : rule).join(' ').split('\n')[0];
      suggestions.push({ label: `Always allow ${words.length > 36 ? words.slice(0, 36) + '…' : words}`, decision });
    }
  }
  if (!command) suggestions.push({ label: 'Allow edits this session', decision: 'acceptForSession' });
  const req: PermissionReq = {
    // Matches how the backend keys pending requests.
    requestId: JSON.stringify(d.id),
    toolUseId: p.itemId,
    toolName: command ? 'Bash' : 'Patch',
    input: tool?.input ?? (command ? { command: unwrapShell(p.command ?? '') } : {}),
    reason: p.reason ?? undefined,
    suggestions,
    state: 'pending',
    ts: e.ts,
  };
  v.permissions = { ...v.permissions, [req.requestId]: req };
  if (req.toolUseId) patchTool(v, req.toolUseId, { status: 'awaiting', requestId: req.requestId });
}

function codex(v: View, e: Envelope) {
  const d = e.data ?? {};
  const p = d.params ?? {};
  if (d.method === undefined) {
    // A reply to one of Oak's own requests. Only failures are forwarded.
    if (d.error) notice(v, e.ts, 'warn', d.error.message ?? 'The harness rejected a request.');
    return;
  }
  switch (d.method) {
    case 'item/started':
      return codexItem(v, e, p.item, false);
    case 'item/completed':
      return codexItem(v, e, p.item, true);
    case 'item/agentMessage/delta': {
      const item = findItem(v, null, `cx:${p.itemId}`);
      if (item?.kind === 'text') put(v, null, { ...item, text: item.text + (p.delta ?? '') }, false);
      return;
    }
    case 'item/reasoning/summaryTextDelta':
    case 'item/reasoning/textDelta': {
      const item = findItem(v, null, `cx:${p.itemId}`);
      if (item?.kind === 'thinking') put(v, null, { ...item, text: item.text + (p.delta ?? '') }, false);
      return;
    }
    case 'item/commandExecution/outputDelta': {
      const tool = v._.tools.get(p.itemId);
      if (tool) patchTool(v, tool.id, { structured: { stdout: (tool.structured?.stdout ?? '') + (p.delta ?? '') } });
      return;
    }
    case 'item/commandExecution/requestApproval':
    case 'item/fileChange/requestApproval':
      return codexApproval(v, e);
    case 'serverRequest/resolved': {
      const id = JSON.stringify(p.requestId);
      const req = v.permissions[id];
      if (req?.state === 'pending') {
        v.permissions = { ...v.permissions, [id]: { ...req, state: 'cancelled' } };
        if (req.toolUseId) patchTool(v, req.toolUseId, { status: 'cancelled', endTs: e.ts });
      }
      return;
    }
    case 'thread/tokenUsage/updated': {
      const usage = p.tokenUsage ?? {};
      v.meta = {
        ...v.meta,
        contextTokens: usage.last?.totalTokens ?? v.meta.contextTokens,
        contextWindow: usage.modelContextWindow ?? v.meta.contextWindow,
      };
      return;
    }
    case 'turn/completed': {
      const turn = p.turn ?? {};
      if (turn.status === 'failed' && !v._.interrupted) {
        notice(v, e.ts, 'error', turn.error?.message ?? 'The turn failed.', turn.error?.additionalDetails ?? undefined);
      }
      return;
    }
    case 'error':
      notice(v, e.ts, p.willRetry ? 'warn' : 'error', p.error?.message ?? 'Error', p.error?.additionalDetails ?? undefined);
      return;
  }
}
