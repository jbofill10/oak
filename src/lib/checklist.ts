// The checklist of a turn (part of the experimental Summary view).
//
// While a turn runs, the Summary view keeps a checklist of it: the tasks the
// work breaks into, ticked as the agent gets them done. The same small model
// that writes the summaries keeps it, in one-off calls apart from the session,
// so the agent never sees it and nothing about its work changes.
//
// The list is asked for again as the work goes on. Each question holds what
// the user asked, the list so far and what the agent said and did since the
// last one, and the answer is the whole list as it stands, logged for the
// turn. Once the turn is over it is asked one last time, so the list ends on
// what got done and what did not.

import { api } from '../api';
import type { Checklist, Item, ToolItem } from '../types';
import { resultText } from './format';
import { action, clip, looked, squash } from './summary';
import { kindOf } from './trace';

/** The most one question holds of what happened. Past it the middle is left out. */
const BUDGET = 9_000;
/** The most of what the user asked, of one message, and of a plan. */
const ASKED_CHARS = 1_500;
const MESSAGE_CHARS = 2_000;
const PLAN_CHARS = 3_000;
/** The least time between two questions about one turn. */
const GAP_MS = 20_000;
/** Finished actions worth a question with no message among them: for the first list, and for a later one. */
const FIRST_ACTIONS = 3;
const ACTIONS = 6;
/** Questions that may fail in a row before a turn's list is left as it is. */
const TRIES = 3;

/** A turn as its checklist reads it. */
export interface Run {
  turn: number;
  /** Everything of the turn so far, the user's own messages included. */
  items: Item[];
  /** What the user asked for in it, or last asked before it. */
  asked: string;
  /** Nothing more will come of it: it ended, or nothing is running to end it. */
  over: boolean;
}

/** What Oak remembers of the questions asked about one turn, while the window lives. */
interface Track {
  /** The items the list has taken in, by key. */
  told: Set<string>;
  /** When it was last asked. */
  at: number;
  busy: boolean;
  /** Questions that failed in a row. */
  failed: number;
}

const tracks = new Map<string, Track>();

function track(sessionId: string, turn: number): Track {
  const key = `${sessionId}|${turn}`;
  let t = tracks.get(key);
  if (!t) tracks.set(key, (t = { told: new Set(), at: 0, busy: false, failed: 0 }));
  return t;
}

/** Nothing more will change about it. */
function settled(item: Item): boolean {
  if (item.kind === 'text' || item.kind === 'thinking') return !item.streaming;
  if (item.kind === 'tool') return item.status === 'done' || item.status === 'error' || item.status === 'denied' || item.status === 'cancelled';
  return true;
}

/** Calls in which the agent says what it plans, which the list should follow at once. */
const PLANS = new Set(['TodoWrite', 'ExitPlanMode']);

/** The agent's own list of what it has to do, when it keeps one. */
function todos(tool: ToolItem): string {
  const list = Array.isArray(tool.input?.todos) ? tool.input.todos : [];
  const lines = list
    .filter((t: any) => typeof t?.content === 'string')
    .map((t: any) => `  [${t.status === 'completed' ? 'done' : t.status === 'in_progress' ? 'doing' : 'todo'}] ${squash(t.content, 160)}`);
  return lines.length ? `- Wrote down its own to-do list:\n${lines.join('\n')}` : '';
}

/** One call, as the list needs it: a plan and an answer in their own words, anything else as a summary reads it. */
function did(tool: ToolItem, over: boolean, cwd?: string, home?: string): string {
  if (tool.name === 'TodoWrite') return todos(tool) || action(tool, cwd, home);
  if (tool.name === 'ExitPlanMode' && typeof tool.input?.plan === 'string') {
    const how = tool.status === 'done' ? 'which the person approved' : tool.status === 'denied' ? 'which the person turned down' : 'not yet approved';
    return `- Proposed a plan, ${how}:\n${clip(tool.input.plan, PLAN_CHARS)}\n`;
  }
  let line = action(tool, cwd, home);
  // Said outright, so the model ticks what went through without waiting for the agent to say so.
  if (tool.status === 'done') line = line.replace(/^(.*)$/m, '$1 (done)');
  else if (!over && !settled(tool)) line += ' (under way)';
  if (tool.name === 'AskUserQuestion' && tool.status === 'done') {
    const answer = squash(resultText(tool.result), 300);
    if (answer) line += `\n  The person answered: ${answer}`;
  }
  return line;
}

/** What a run of items says and does, one entry per message, call or row of lookups. */
function tell(items: Item[], over: boolean, cwd?: string, home?: string): string[] {
  const out: string[] = [];
  let looks: ToolItem[] = [];
  const flush = () => {
    if (looks.length) out.push(looked(looks, cwd, home));
    looks = [];
  };
  for (const item of items) {
    if (item.kind === 'tool') {
      const kind = kindOf(item);
      if ((kind === 'read' || kind === 'search') && item.status === 'done') {
        looks.push(item);
        continue;
      }
      flush();
      out.push(did(item, over, cwd, home));
    } else if (item.kind === 'text' && item.text.trim()) {
      flush();
      out.push(`\nThe agent wrote:\n${clip(item.text, MESSAGE_CHARS)}\n`);
    } else if (item.kind === 'user' && item.text.trim()) {
      flush();
      out.push(`\nThe person wrote, while the agent worked:\n${clip(item.text, ASKED_CHARS)}\n`);
    } else if (item.kind === 'notice' && item.level !== 'info') {
      flush();
      out.push(`- Note: ${squash(item.text, 240)}`);
    }
  }
  flush();
  return out;
}

/** The entries that fit: the first few and the latest, with the middle left out. */
function fit(entries: string[]): string[] {
  const size = entries.reduce((n, e) => n + e.length + 1, 0);
  if (size <= BUDGET) return entries;
  // What happened last says most about where the work stands.
  let tail = entries.length;
  for (let room = BUDGET * 0.8; tail > 0 && room >= entries[tail - 1].length; tail--) room -= entries[tail - 1].length + 1;
  let head = 0;
  for (let room = BUDGET * 0.2; head < tail && room >= entries[head].length; head++) room -= entries[head].length + 1;
  // One entry over the whole budget: its start and end.
  if (tail === entries.length) return [clip(entries[tail - 1], BUDGET)];
  return head < tail ? [...entries.slice(0, head), '[…]', ...entries.slice(tail)] : entries;
}

/**
 * What the model reads to bring a list up to date: what the user asked, the
 * list so far, and the given items, which are what it has not been told yet.
 */
export function digest(run: Run, list: Checklist | undefined, items: Item[], cwd?: string, home?: string): string {
  const out: string[] = [];
  if (run.asked.trim()) out.push(`The person asked:\n${clip(run.asked, ASKED_CHARS)}\n`);
  if (list?.tasks.length) {
    out.push(`The checklist so far:\n${list.tasks.map((t, n) => `${n + 1}. [${t.state}] ${t.text}`).join('\n')}\n`);
  }
  const entries = fit(tell(items, run.over, cwd, home));
  if (entries.length) out.push(`What the agent has said and done${list?.tasks.length ? ' since' : ''}:\n${entries.join('\n')}`);
  return out.join('\n').trim();
}

/** The turn's own prompt is what was asked, so it is not told again as something said meanwhile. */
function unsaid(run: Run, t: Track): Item[] {
  return run.items.filter((i) => !t.told.has(i.key) && !(i.kind === 'user' && !i.steer));
}

/**
 * How long to wait before asking about a turn again: 0 for now, null for not
 * until something changes. A running turn is asked about when the agent has
 * said something new or done enough; a turn that is over, once more if it has
 * a list that does not hold its end yet.
 */
export function due(sessionId: string, run: Run, list: Checklist | undefined, now = Date.now()): number | null {
  const t = track(sessionId, run.turn);
  if (t.busy || t.failed >= TRIES) return null;
  let worth: boolean;
  if (run.over) {
    // Its last word: what got done and what did not. A turn with nothing to list stays without.
    worth = !!list?.tasks.length && !list.final;
  } else {
    const fresh = unsaid(run, t).filter(settled);
    const said = fresh.some((i) => (i.kind === 'text' && i.text.trim()) || i.kind === 'user');
    const planned = fresh.some((i) => i.kind === 'tool' && PLANS.has(i.name));
    const actions = fresh.filter((i) => i.kind === 'tool').length;
    worth = said || planned || actions >= (list ? ACTIONS : FIRST_ACTIONS);
  }
  if (!worth) return null;
  // A question that failed is asked again later each time.
  return Math.max(0, t.at + GAP_MS * 2 ** t.failed - now);
}

/** Ask for a turn's list as it stands. The list comes as a log event, maybe after this settles. */
export async function ask(sessionId: string, run: Run, list: Checklist | undefined, cwd?: string, home?: string): Promise<void> {
  const t = track(sessionId, run.turn);
  if (t.busy) return;
  const items = unsaid(run, t);
  // What is still under way is told again once it is through.
  const taken = items.filter((i) => run.over || settled(i)).map((i) => i.key);
  t.busy = true;
  t.at = Date.now();
  try {
    await api.checklist(sessionId, run.turn, digest(run, list, items, cwd, home), run.over);
    for (const key of taken) t.told.add(key);
    t.failed = 0;
  } catch (err) {
    console.warn('checklist failed', run.turn, err);
    t.failed++;
  } finally {
    t.busy = false;
  }
}
