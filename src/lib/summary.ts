// A conversation summed up (an experiment, off unless turned on in Settings).
//
// It sits on top of the conversation, never in it. What the user reads word
// for word stays as it is: their own messages, the agent's questions and
// plans, warnings and errors, slash command output and each turn's changes.
// What lies between them is a stretch, and a stretch is shown as a summary
// that a small model writes in a one-off call apart from the session, so the
// agent's context never holds it. The model may also keep some of the agent's
// messages word for word (a question asked in prose, the report a turn ends
// on); those are shown from the log, not as the model wrote them.
//
// Stretches are cut from the same view model the conversation renders, and a
// stretch is named by its first message or tool call, so the same log always
// gives the same stretches and a summary logged once finds its stretch again.

import { api } from '../api';
import { useStore } from '../store';
import type { Item, TextItem, ToolItem, View } from '../types';
import { relPath, resultText } from './format';
import { describe } from './tools';
import { kindOf } from './trace';

/** Digest characters a stretch may reach before the agent's next message starts another. */
const BUDGET = 12_000;
/** The most of one message the digest quotes. */
const MESSAGE_CHARS = 4_000;
/** A stretch with no actions and no more than this to read is shown as it is. */
const SHORT = 600;
/** Summaries asked for at once. */
const AT_ONCE = 2;

export interface Stretch {
  /** Its first message or tool call, as the log names them. */
  id: string;
  turn: number;
  items: Item[];
  /** What the user asked in the turn, for the model to read the stretch by. */
  asked: string;
  /** Nothing more can join it: something came after it. */
  closed: boolean;
  /** The agent's messages in it. */
  messages: TextItem[];
  /** Its tool calls. */
  actions: number;
  /** Small enough to read as it is. */
  short: boolean;
}

export type Block = { type: 'item'; item: Item } | { type: 'stretch'; stretch: Stretch };

/** Shown as it is, and where one stretch ends and the next begins. */
function verbatim(item: Item): boolean {
  switch (item.kind) {
    case 'user':
    case 'local':
    case 'turn':
      return true;
    case 'notice':
      return item.level !== 'info' && !item.routine;
    case 'tool':
      // Decided by the name alone, so a stretch never splits differently later.
      return item.name === 'AskUserQuestion' || item.name === 'ExitPlanMode';
    default:
      return false;
  }
}

function anchor(item: Item): string | undefined {
  if (item.kind === 'text' && item.seq) return `m${item.seq}`;
  if (item.kind === 'tool') return `t:${item.id}`;
  return undefined;
}

/**
 * About how much of a digest an item takes. It reads only what an item is
 * once written, never how a call came out, so a stretch is cut in the same
 * place however late its results arrive.
 */
function weight(item: Item): number {
  if (item.kind === 'text') return Math.min(item.text.length, MESSAGE_CHARS) + 24;
  if (item.kind === 'tool') {
    const input = Math.min(JSON.stringify(item.input ?? {}).length, 300);
    return 60 + input + (kindOf(item) === 'agent' ? 420 : 0);
  }
  if (item.kind === 'notice') return item.text.length + 12;
  return 0;
}

function finish(stretch: Stretch) {
  const first = stretch.items.find(anchor);
  stretch.id = first ? anchor(first)! : `k:${stretch.items[0].key}`;
  stretch.messages = stretch.items.filter((i): i is TextItem => i.kind === 'text' && i.text.trim().length > 0);
  stretch.actions = stretch.items.filter((i) => i.kind === 'tool').length;
  const words = stretch.messages.reduce((n, m) => n + m.text.length, 0);
  stretch.short = stretch.actions === 0 && words <= SHORT;
}

/** The conversation as what is shown as it is and the stretches between. */
export function lay(view: View): Block[] {
  const blocks: Block[] = [];
  let turns = 0;
  let asked = '';
  let open: Stretch | null = null;
  let size = 0;
  const close = () => {
    if (!open) return;
    open.closed = true;
    finish(open);
    open = null;
  };
  for (const item of view.items) {
    // What the brain told the agent belongs to the trace, as in the conversation.
    if (item.kind === 'brain') continue;
    if (verbatim(item)) {
      close();
      blocks.push({ type: 'item', item });
      if (item.kind === 'turn') turns++;
      if (item.kind === 'user') asked = item.text;
      continue;
    }
    // A full stretch ends where the agent speaks next, or anywhere once it runs well over.
    if (open && size >= (item.kind === 'text' ? BUDGET : BUDGET * 1.25)) close();
    if (!open) {
      const turn = view.turns[turns]?.n ?? turns + 1;
      open = { id: '', turn, items: [], asked, closed: false, messages: [], actions: 0, short: false };
      blocks.push({ type: 'stretch', stretch: open });
      size = 0;
    }
    open.items.push(item);
    size += weight(item);
  }
  if (open) finish(open);
  return blocks;
}

// ---- what the model reads ----------------------------------------------------

export function squash(text: string, max: number): string {
  const line = text.replace(/\s+/g, ' ').trim();
  return line.length > max ? line.slice(0, max) + '…' : line;
}

export function clip(text: string, max: number): string {
  const t = text.trim();
  if (t.length <= max) return t;
  // The start says what it is about and the end what came of it.
  const head = Math.floor(max * 0.7);
  return `${t.slice(0, head)}\n[…]\n${t.slice(t.length - (max - head))}`;
}

export function action(tool: ToolItem, cwd?: string, home?: string): string {
  const look = describe(tool, cwd, home);
  let line = `- ${look.verb}${look.target ? `: ${look.target}` : ''}`;
  if (tool.status === 'error' || tool.status === 'denied') {
    const why = squash(resultText(tool.result), 240);
    line += ` (${tool.status === 'denied' ? 'denied' : 'failed'}${why ? `: ${why}` : ''})`;
  } else if (tool.status === 'cancelled') line += ' (cancelled)';
  // An agent's report is what came of its work.
  if (kindOf(tool) === 'agent' && tool.status === 'done') {
    const report = squash(resultText(tool.result), 400);
    if (report) line += `\n  It reported: ${report}`;
  }
  return line;
}

/** Files read and searches run in a row, as one line. */
export function looked(tools: ToolItem[], cwd?: string, home?: string): string {
  const reads = tools.filter((t) => kindOf(t) === 'read');
  const names = [...new Set(reads.map((t) => relPath(String(t.input?.file_path ?? ''), cwd, home)).filter(Boolean))];
  const searches = tools.length - reads.length;
  const what = [
    names.length ? `read ${names.slice(0, 6).join(', ')}${names.length > 6 ? ` and ${names.length - 6} more` : ''}` : '',
    searches ? `${searches} ${searches === 1 ? 'search' : 'searches'}` : '',
  ].filter(Boolean);
  return `- Looked around: ${what.join('; ')}`;
}

/**
 * What the model reads of a stretch, and the log line of each message it
 * numbers. Only messages with a log line are numbered: those can be found
 * again to be shown as they were.
 */
export function digest(stretch: Stretch, cwd?: string, home?: string): { text: string; messages: number[] } {
  const out: string[] = [];
  const messages: number[] = [];
  if (stretch.asked.trim()) out.push(`The person's latest message:\n${clip(stretch.asked, 1500)}\n`);
  let looks: ToolItem[] = [];
  const flush = () => {
    if (looks.length) out.push(looked(looks, cwd, home));
    looks = [];
  };
  for (const item of stretch.items) {
    if (item.kind === 'tool') {
      const kind = kindOf(item);
      if ((kind === 'read' || kind === 'search') && item.status !== 'error') {
        looks.push(item);
        continue;
      }
      flush();
      out.push(action(item, cwd, home));
    } else if (item.kind === 'text' && item.text.trim()) {
      flush();
      let label = 'The agent wrote';
      if (item.seq) {
        messages.push(item.seq);
        label = `[${messages.length}] The agent wrote`;
      }
      out.push(`\n${label}:\n${clip(item.text, MESSAGE_CHARS)}\n`);
    } else if (item.kind === 'notice') {
      flush();
      out.push(`- Note: ${squash(item.text, 240)}`);
    }
  }
  flush();
  return { text: out.join('\n').trim(), messages };
}

// ---- asking ------------------------------------------------------------------

interface Job {
  key: string;
  sessionId: string;
  stretch: Stretch;
  cwd?: string;
  home?: string;
}

const waiting: Job[] = [];
let busy = 0;

export const askKey = (sessionId: string, stretch: Stretch) => `${sessionId}|${stretch.id}`;

function mark(key: string, state: 'queued' | 'asking' | 'failed' | 'done' | null) {
  useStore.setState((s) => {
    const asking = { ...s.asking };
    if (state) asking[key] = state;
    else delete asking[key];
    return { asking };
  });
}

function pump() {
  while (busy < AT_ONCE && waiting.length) {
    // The newest wish first: it is what the user is looking at.
    const job = waiting.pop()!;
    busy++;
    mark(job.key, 'asking');
    const { text, messages } = digest(job.stretch, job.cwd, job.home);
    api
      .summarize(job.sessionId, job.stretch.id, job.stretch.turn, text, messages)
      // The summary comes as a log event, maybe after this. Done keeps it from being asked twice.
      .then(() => mark(job.key, 'done'))
      .catch((err) => {
        console.warn('summary failed', job.stretch.id, err);
        mark(job.key, 'failed');
      })
      .finally(() => {
        busy--;
        pump();
      });
  }
}

/** Ask for a stretch's summary, once. A failed one is asked again only by `retry`. */
export function want(sessionId: string, stretch: Stretch, cwd?: string, home?: string) {
  const key = askKey(sessionId, stretch);
  if (useStore.getState().asking[key]) return;
  mark(key, 'queued');
  waiting.push({ key, sessionId, stretch, cwd, home });
  pump();
}

export function retry(sessionId: string, stretch: Stretch, cwd?: string, home?: string) {
  mark(askKey(sessionId, stretch), null);
  want(sessionId, stretch, cwd, home);
}
