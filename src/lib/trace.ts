// A session's trace: what the agent did, in the order it happened.
//
// A turn is a trunk of things said: the prompt, each statement of the agent,
// and where the turn ended. What the agent did after saying something hangs
// off that statement as rows. Calls that only look around, and repeated edits
// of one file, fold into one row each, so the rows read as work done and not
// as a call log. It is built from the same view model the conversation
// renders.

import type { BrainNote, Item, LocalItem, NoticeItem, TextItem, ThinkingItem, ToolItem, Turn, UserItem, View } from '../types';
import { BRAIN_TOOLS, EDIT_TOOLS } from './tools';

/** What a tool call is for. Calls are counted and folded by it. */
export type Kind = 'read' | 'search' | 'run' | 'edit' | 'agent' | 'web' | 'brain' | 'other';

const KINDS: Record<string, Kind> = {
  Read: 'read',
  Grep: 'search',
  Glob: 'search',
  LS: 'search',
  ToolSearch: 'search',
  Bash: 'run',
  Task: 'agent',
  Agent: 'agent',
  WebFetch: 'web',
  WebSearch: 'web',
};

export function kindOf(tool: ToolItem): Kind {
  if (tool.name.startsWith(BRAIN_TOOLS)) return 'brain';
  if (EDIT_TOOLS.has(tool.name)) return 'edit';
  return KINDS[tool.name] ?? 'other';
}

// ---- rows: what was done -----------------------------------------------------

interface Node {
  key: string;
  ts: number;
}

export interface ToolNode extends Node {
  type: 'tool';
  kind: Kind;
  item: ToolItem;
  /** What the brain told the agent because of this call. */
  notes: NoteNode[];
  /** What the agent it started did. */
  inner: Row[];
}

/** Several calls shown as one row: files read and searches run, or edits of one file. */
export interface FoldNode extends Node {
  type: 'fold';
  kind: 'look' | 'edit';
  tools: ToolNode[];
}

/** Something the brain told the agent unasked. */
export interface NoteNode extends Node {
  type: 'note';
  note: BrainNote;
}

export interface ThoughtNode extends Node {
  type: 'thought';
  item: ThinkingItem;
}

/** Something an agent said while it worked for another one. */
export interface SaidNode extends Node {
  type: 'said';
  item: TextItem;
}

export interface NoticeNode extends Node {
  type: 'notice';
  item: NoticeItem;
}

export interface LocalNode extends Node {
  type: 'local';
  item: LocalItem;
}

export type Row = ToolNode | FoldNode | NoteNode | ThoughtNode | SaidNode | NoticeNode | LocalNode;

/** How much of each kind of work was done, and how much of it failed. */
export type Tally = Record<Kind | 'failed', number>;

export const NO_TALLY: Tally = { read: 0, search: 0, run: 0, edit: 0, agent: 0, web: 0, brain: 0, other: 0, failed: 0 };

export function addTally(a: Tally, b: Tally): Tally {
  const sum = { ...a };
  for (const key of Object.keys(b) as (keyof Tally)[]) sum[key] += b[key];
  return sum;
}

function failed(tool: ToolItem): boolean {
  return tool.status === 'error' || tool.status === 'denied';
}

/** Tool calls under these rows, those of the agents they started included. */
export function countCalls(rows: Row[]): number {
  let n = 0;
  for (const row of rows) {
    if (row.type === 'tool') n += 1 + countCalls(row.inner);
    else if (row.type === 'fold') n += row.tools.length;
  }
  return n;
}

function count(rows: Row[], tally: Tally) {
  for (const row of rows) {
    if (row.type === 'tool') {
      tally[row.kind]++;
      tally.brain += row.notes.length;
      if (failed(row.item)) tally.failed++;
      count(row.inner, tally);
    } else if (row.type === 'fold') {
      for (const tool of row.tools) tally[tool.kind]++;
    } else if (row.type === 'note') tally.brain++;
    else if (row.type === 'notice' && row.item.level === 'error') tally.failed++;
  }
}

function tallyOf(rows: Row[]): Tally {
  const tally = { ...NO_TALLY };
  count(rows, tally);
  return tally;
}

/** A thought earns a row when there is something of it to read. */
function readable(item: ThinkingItem): boolean {
  return item.streaming || item.text.trim().length > 0;
}

/** Text with words in it, or still on its way. */
function spoken(item: TextItem): boolean {
  return item.streaming || item.text.trim().length > 0;
}

function settled(tool: ToolNode): boolean {
  return tool.item.status === 'done' && !tool.notes.length && !tool.inner.length;
}

/** A call that looked at something and found it: one of many, and no news by itself. */
function looks(row: Row): row is ToolNode {
  return row.type === 'tool' && (row.kind === 'read' || row.kind === 'search') && settled(row);
}

function editedFile(row: Row): string | null {
  if (row.type !== 'tool' || row.kind !== 'edit' || !settled(row)) return null;
  const path = row.item.input?.file_path ?? row.item.input?.notebook_path;
  return typeof path === 'string' ? path : null;
}

/** Fold runs of look-around calls, and runs of edits to one file, into a row each. */
function fold(rows: Row[]): Row[] {
  const out: Row[] = [];
  for (let i = 0; i < rows.length; ) {
    const row = rows[i];
    const file = editedFile(row);
    let j = i + 1;
    if (looks(row)) while (j < rows.length && looks(rows[j])) j++;
    else if (file) while (j < rows.length && editedFile(rows[j]) === file) j++;
    if (j - i > 1) {
      out.push({ type: 'fold', kind: file ? 'edit' : 'look', key: `fold:${row.key}`, ts: row.ts, tools: rows.slice(i, j) as ToolNode[] });
    } else out.push(row);
    i = j;
  }
  return out;
}

function toolNode(item: ToolItem): ToolNode {
  const notes: NoteNode[] = (item.notes ?? []).map((note, i) => ({ type: 'note', key: `${item.key}:note${i}`, ts: note.ts, note }));
  return { type: 'tool', key: item.key, ts: item.ts, kind: kindOf(item), item, notes, inner: rowsOf(item.children) };
}

function rowsOf(items: Item[]): Row[] {
  const out: Row[] = [];
  for (const item of items) {
    switch (item.kind) {
      case 'tool':
        out.push(toolNode(item));
        break;
      case 'thinking':
        if (readable(item)) out.push({ type: 'thought', key: item.key, ts: item.ts, item });
        break;
      case 'text':
        if (spoken(item)) out.push({ type: 'said', key: item.key, ts: item.ts, item });
        break;
      case 'brain':
        out.push({ type: 'note', key: item.key, ts: item.ts, note: item.note });
        break;
      case 'notice':
        if (!item.routine) out.push({ type: 'notice', key: item.key, ts: item.ts, item });
        break;
      case 'local':
        out.push({ type: 'local', key: item.key, ts: item.ts, item });
        break;
    }
  }
  return fold(out);
}

// ---- beats: what was said ----------------------------------------------------

interface Trunk extends Node {
  /** What was done after this was said and before the next thing was. */
  rows: Row[];
  tally: Tally;
}

export interface PromptBeat extends Trunk {
  type: 'prompt';
  item: UserItem;
}

export interface SaidBeat extends Trunk {
  type: 'said';
  item: TextItem;
  /** The agent's last word in a turn that ran to its end. */
  final: boolean;
}

/** Stands in for a statement when work began without one. */
export interface LeadBeat extends Trunk {
  type: 'lead';
  label: string;
}

export interface EndBeat extends Trunk {
  type: 'end';
  turn: Turn;
}

export type Beat = PromptBeat | SaidBeat | LeadBeat | EndBeat;

export interface TraceTurn {
  key: string;
  /** Missing for what happened after the last turn ended. */
  turn?: Turn;
  /** The prompt that started it. */
  prompt: string;
  beats: Beat[];
  tally: Tally;
  startTs: number;
}


function beatsOf(key: string, items: Item[], turn: Turn | undefined): Beat[] {
  const beats: Beat[] = [];
  let head: UserItem | TextItem | null = null;
  let since: Item[] = [];
  const close = () => {
    const rows = rowsOf(since);
    const tally = tallyOf(rows);
    since = [];
    if (head?.kind === 'user') beats.push({ type: 'prompt', key: head.key, ts: head.ts, item: head, rows, tally });
    else if (head) beats.push({ type: 'said', key: head.key, ts: head.ts, item: head, final: false, rows, tally });
    else if (rows.length) beats.push({ type: 'lead', key: `${key}:lead`, ts: rows[0].ts, label: '', rows, tally });
  };
  for (const item of items) {
    if (item.kind === 'user' || (item.kind === 'text' && spoken(item))) {
      close();
      head = item;
    } else if (item.kind !== 'text') since.push(item);
  }
  close();

  const lead = beats[0]?.type === 'lead' ? beats[0] : undefined;
  if (lead) {
    const started = lead.rows.some((row) => row.type === 'note' && row.note.moment === 'start');
    const prompted = beats.some((beat) => beat.type === 'prompt');
    lead.label = !turn ? 'Since then' : started ? 'Harness started' : prompted ? 'Before the prompt' : 'Picked up on its own';
  }
  const last = beats[beats.length - 1];
  const worked = last?.rows.some((row) => row.type === 'tool' || row.type === 'fold');
  if (last?.type === 'said' && turn?.endTs !== undefined && !turn.aborted && !worked) last.final = true;
  if (turn?.endTs !== undefined) beats.push({ type: 'end', key: `${key}:end`, ts: turn.endTs, turn, rows: [], tally: NO_TALLY });
  return beats;
}

function traceTurn(key: string, items: Item[], turn: Turn | undefined): TraceTurn {
  const beats = beatsOf(key, items, turn);
  const prompt = beats.find((beat): beat is PromptBeat => beat.type === 'prompt');
  return {
    key,
    turn,
    prompt: prompt?.item.text ?? '',
    beats,
    tally: beats.reduce((sum, beat) => addTally(sum, beat.tally), NO_TALLY),
    startTs: turn?.startTs ?? beats[0]?.ts ?? 0,
  };
}

// ---- filters -----------------------------------------------------------------

export type TraceFilter = 'all' | 'brain' | 'failed';

function matches(row: Row, filter: TraceFilter): boolean {
  if (filter === 'brain') return row.type === 'note' || (row.type === 'tool' && row.kind === 'brain');
  if (filter === 'failed') return (row.type === 'tool' && failed(row.item)) || (row.type === 'notice' && row.item.level !== 'info');
  return true;
}

/** The rows that match, each with the calls that lead to it. A folded row never matches. */
export function filterRows(rows: Row[], filter: TraceFilter): Row[] {
  if (filter === 'all') return rows;
  const out: Row[] = [];
  for (const row of rows) {
    if (row.type === 'tool') {
      const notes = filter === 'brain' ? row.notes : [];
      const inner = filterRows(row.inner, filter);
      if (notes.length || inner.length || matches(row, filter)) out.push({ ...row, notes, inner });
    } else if (row.type !== 'fold' && matches(row, filter)) out.push(row);
  }
  return out;
}

/** The beats that have matching rows under them, with only those rows. */
export function filterBeats(beats: Beat[], filter: TraceFilter): Beat[] {
  if (filter === 'all') return beats;
  const out: Beat[] = [];
  for (const beat of beats) {
    const rows = filterRows(beat.rows, filter);
    if (rows.length) out.push({ ...beat, rows });
  }
  return out;
}

// ---- the whole session -------------------------------------------------------

/** What `buildTrace` keeps between calls, so that turns which did not change keep their identity. */
export type TraceCache = Map<string, { items: Item[]; turn?: Turn; out: TraceTurn }>;

/**
 * The session as turns. Items are replaced when they change and never
 * mutated, so a turn whose items are the ones seen last time is returned as
 * it was, and only the turn in progress is rebuilt.
 */
export function buildTrace(view: View, cache: TraceCache): TraceTurn[] {
  const groups: { key: string; turn?: Turn; items: Item[] }[] = [];
  let current: Item[] = [];
  for (const item of view.items) {
    if (item.kind !== 'turn') {
      current.push(item);
      continue;
    }
    // A turn's marker closes it: everything since the last marker is that turn's.
    groups.push({ key: `turn${item.n}`, turn: view.turns.find((t) => t.n === item.n), items: current });
    current = [];
  }
  if (current.length) {
    const last = view.turns[view.turns.length - 1];
    const open = last && last.endTs === undefined ? last : undefined;
    groups.push({ key: open ? `turn${open.n}` : 'rest', turn: open, items: current });
  }
  const seen = new Set<string>();
  const out = groups.map((group) => {
    seen.add(group.key);
    const hit = cache.get(group.key);
    const same =
      hit && hit.turn === group.turn && hit.items.length === group.items.length && hit.items.every((item, i) => item === group.items[i]);
    if (same) return hit.out;
    const built = traceTurn(group.key, group.items, group.turn);
    cache.set(group.key, { items: group.items, turn: group.turn, out: built });
    return built;
  });
  for (const key of cache.keys()) if (!seen.has(key)) cache.delete(key);
  return out;
}
