import { memo, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import {
  ArrowDown,
  Bot,
  Brain,
  ChevronRight,
  CircleAlert,
  CircleCheck,
  FilePen,
  FileText,
  Flag,
  Globe,
  Info,
  Lightbulb,
  MessageSquareText,
  Play,
  Search,
  SquareTerminal,
  Terminal,
  TriangleAlert,
  User,
  Wrench,
  type LucideIcon,
} from 'lucide-react';
import type { BrainNote, Session, Status, ToolItem, View } from '../types';
import { onlyPanel, useStore, type TraceDepth as Depth } from '../store';
import { nowClock, useNow, WAITING_FOR_YOU, type Now } from '../lib/activity';
import { baseName, compact, duration, relPath, resultText } from '../lib/format';
import { useStick } from '../lib/stick';
import { describe } from '../lib/tools';
import {
  NO_TALLY,
  addTally,
  buildTrace,
  countCalls,
  filterBeats,
  type Beat,
  type FoldNode,
  type Row,
  type Tally,
  type ToolNode,
  type TraceCache,
  type TraceFilter,
  type TraceTurn,
} from '../lib/trace';
import { turnFiles } from '../lib/turns';
import { Markdown } from './Markdown';
import { ICONS, ToolBody } from './ToolRow';
import { Spinner, Stats } from './ui';

/** What every row needs and none of them owns. A new one redraws the tree. */
interface Ctx {
  sessionId: string;
  cwd: string;
  home?: string;
  filter: TraceFilter;
  depth: Depth;
  /** Turns, statements, agents and folded rows whose fold is not the one they start with. */
  flipped: Set<string>;
  /** Rows whose detail is open. */
  opened: Set<string>;
  flip: (key: string) => void;
  open: (key: string) => void;
  showChanges: (turn: number) => void;
}

// A filter is there to show what matches, so nothing that matches starts folded.
const turnFolded = (ctx: Ctx, key: string) => (ctx.filter === 'all' && ctx.depth === 'turns') !== ctx.flipped.has(key);
const beatFolded = (ctx: Ctx, key: string) => (ctx.filter === 'all' && ctx.depth !== 'full') !== ctx.flipped.has(key);
const agentShown = (ctx: Ctx, key: string) => (ctx.filter !== 'all') !== ctx.flipped.has(key);

function plural(n: number, one: string, many = one + 's'): string {
  return `${n} ${n === 1 ? one : many}`;
}

function oneLine(text: string, max = 180): string {
  const line = text.trim().split('\n')[0] ?? '';
  return line.length > max ? line.slice(0, max) + '…' : line;
}

/** A statement as plain words: what it opens with, without the markup. */
function excerpt(text: string, max = 480): string {
  const plain = text
    .replace(/```[\s\S]*?(```|$)/g, ' ')
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/^\s{0,3}(#{1,6}|>|[-*+]|\d+\.)\s+/gm, '')
    .replace(/\*\*|__|`/g, '')
    .replace(/\s*\n\s*/g, ' ')
    .trim();
  return plain.length > max ? plain.slice(0, max) + '…' : plain;
}

function failed(tool: ToolItem): boolean {
  return tool.status === 'error' || tool.status === 'denied';
}

// ---- how a row reads -----------------------------------------------------------

type Tone = 'brain' | 'error' | 'warn' | 'quiet' | '';

interface Look {
  icon: LucideIcon;
  verb: string;
  target: string;
  mono?: boolean;
  tone: Tone;
  /** What came of it, when that is the point of the row. */
  outcome?: string;
}

/** Entry IDs and subject names a note showed, as the agent would cite them. */
function refNames(note: BrainNote): string[] {
  return note.refs.map((ref) => ref.replace(/^subject:/, ''));
}

function noteLook(note: BrainNote, ctx: Ctx): Look {
  const target = {
    start: 'Its digest: how to use the brain, the subjects and the project-wide entries',
    prompt: 'What is new in it, and what it holds on what the prompt names',
    file: `What governs ${relPath(note.path, ctx.cwd, ctx.home) || 'this file'}`,
    answered: 'To record what you decided, if it outlasts the task',
    denied: 'To record what you decided, if it outlasts the task',
  }[note.moment];
  return { icon: Brain, verb: 'Brain told the agent', target: target ?? '', tone: 'brain' };
}

function toolLook(node: ToolNode, ctx: Ctx): Look {
  const { item } = node;
  const d = describe(item, ctx.cwd, ctx.home);
  const bad = failed(item);
  let outcome: string | undefined;
  // A failure says why, and an exchange with the brain says what the brain answered.
  if (bad || (node.kind === 'brain' && item.status === 'done')) outcome = oneLine(resultText(item.result).replace(/<\/?[\w-]+>/g, ''), 160) || undefined;
  else if (item.name === 'AskUserQuestion') {
    const answers = item.input?.answers ?? item.structured?.answers;
    if (answers && typeof answers === 'object') outcome = Object.values(answers).map(String).join(', ') || undefined;
  }
  return { icon: ICONS[d.icon], verb: d.verb, target: d.target, mono: d.mono, tone: bad ? 'error' : node.kind === 'brain' ? 'brain' : '', outcome };
}

function foldLook(node: FoldNode, ctx: Ctx): Look {
  if (node.kind === 'edit') {
    return { icon: FilePen, verb: 'Edit', target: describe(node.tools[0].item, ctx.cwd, ctx.home).target, mono: true, tone: '' };
  }
  const reads = node.tools.filter((t) => t.kind === 'read').length;
  const searches = node.tools.length - reads;
  // The same file read in pieces is still one name.
  const names = new Map<string, number>();
  for (const tool of node.tools) {
    const i = tool.item.input ?? {};
    const name = tool.kind === 'read' ? baseName(String(i.file_path ?? '')) : oneLine(String(i.pattern ?? i.query ?? ''), 40);
    if (name) names.set(name, (names.get(name) ?? 0) + 1);
  }
  const verb = [reads ? `Read ${plural(reads, 'file')}` : '', searches ? plural(searches, 'search', 'searches') : ''].filter(Boolean).join(', ');
  const target = [...names].map(([name, n]) => (n > 1 ? `${name} ×${n}` : name)).join(', ');
  return { icon: reads ? FileText : Search, verb, target, mono: true, tone: '' };
}

function lookOf(row: Row, ctx: Ctx): Look {
  switch (row.type) {
    case 'tool':
      return toolLook(row, ctx);
    case 'fold':
      return foldLook(row, ctx);
    case 'note':
      return noteLook(row.note, ctx);
    case 'thought':
      return { icon: Lightbulb, verb: row.item.streaming ? 'Thinking' : 'Thought', target: excerpt(row.item.text, 200), tone: 'quiet' };
    case 'said':
      return { icon: MessageSquareText, verb: 'Said', target: excerpt(row.item.text, 200), tone: '' };
    case 'notice': {
      const level = row.item.level;
      const icon = level === 'error' ? CircleAlert : level === 'warn' ? TriangleAlert : Info;
      const verb = level === 'error' ? 'Error' : level === 'warn' ? 'Warning' : 'Note';
      return { icon, verb, target: oneLine(row.item.text), tone: level === 'info' ? 'quiet' : level };
    }
    case 'local':
      return { icon: SquareTerminal, verb: 'Command output', target: oneLine(row.item.text), tone: 'quiet' };
  }
}

/** Whether a row has more to show than fits on its line. */
function opens(row: Row): boolean {
  switch (row.type) {
    case 'tool':
    case 'note':
    case 'local':
      return true;
    case 'thought':
    case 'said':
      return row.item.text.trim().length > 0;
    case 'notice':
      return !!row.item.detail || row.item.text.length > 180 || row.item.text.includes('\n');
    case 'fold':
      return false;
  }
}

/** What opens under a row. */
function detail(row: Row, ctx: Ctx): ReactNode {
  switch (row.type) {
    case 'tool':
      return <ToolBody tool={row.item} cwd={ctx.cwd} home={ctx.home} />;
    case 'note': {
      const refs = refNames(row.note);
      return (
        <>
          {refs.length > 0 && (
            <div className="trace-refs">
              {refs.map((ref) => (
                <span className="badge badge-accent" key={ref}>
                  {ref}
                </span>
              ))}
            </div>
          )}
          <div className="trace-text">{row.note.text}</div>
        </>
      );
    }
    case 'thought':
      return <div className="trace-text quiet">{row.item.text}</div>;
    case 'said':
    case 'local':
      return <Markdown text={row.item.text} />;
    case 'notice':
      return <div className="trace-text">{[row.item.text, row.item.detail].filter(Boolean).join('\n\n')}</div>;
    case 'fold':
      return null;
  }
}

function busy(row: Row): boolean {
  if (row.type === 'tool') return row.item.status === 'running' || row.item.status === 'streaming';
  if (row.type === 'thought' || row.type === 'said') return row.item.streaming;
  return false;
}

/** How long a row took, when that is worth a mention. */
function took(row: Row): number | undefined {
  const ms =
    row.type === 'tool' && row.item.endTs !== undefined ? row.item.endTs - row.item.ts : row.type === 'thought' ? row.item.durationMs : undefined;
  return ms !== undefined && ms >= 1000 ? ms : undefined;
}

/** Right-hand side of a row: what stands out about it, then how long it took. */
function Meta({ row, ctx }: { row: Row; ctx: Ctx }) {
  const ms = took(row);
  let extra: ReactNode = null;
  if (row.type === 'tool') {
    const { status } = row.item;
    const stats = describe(row.item, ctx.cwd, ctx.home).stats;
    extra = (
      <>
        {stats && <Stats add={stats.add} del={stats.del} />}
        {status === 'awaiting' && <span className="badge badge-accent">needs approval</span>}
        {status === 'error' && <span className="badge badge-red">failed</span>}
        {status === 'denied' && <span className="badge badge-red">denied</span>}
        {status === 'cancelled' && <span className="badge">cancelled</span>}
      </>
    );
  } else if (row.type === 'fold' && row.kind === 'edit') {
    const total = { add: 0, del: 0 };
    for (const tool of row.tools) {
      const stats = describe(tool.item, ctx.cwd, ctx.home).stats;
      total.add += stats?.add ?? 0;
      total.del += stats?.del ?? 0;
    }
    extra = (
      <>
        <span>{row.tools.length} edits</span>
        <Stats add={total.add} del={total.del} />
      </>
    );
  } else if (row.type === 'note') {
    const refs = refNames(row.note);
    extra = refs.length ? (
      <span className="trace-ref-list" title={refs.join(', ')}>
        {refs.slice(0, 3).join(', ')}
        {refs.length > 3 && ` +${refs.length - 3}`}
      </span>
    ) : null;
  }
  return (
    <span className="trace-meta">
      {extra}
      {busy(row) ? <Spinner size={10} /> : ms !== undefined && <span className="trace-took">{duration(ms)}</span>}
    </span>
  );
}

// ---- rows: what was done ---------------------------------------------------------

interface RowProps {
  row: Row;
  ctx: Ctx;
}

/** A row is drawn from the items it stands for, so the same items draw the same. */
function sameRow(a: RowProps, b: RowProps): boolean {
  if (a.ctx !== b.ctx) return false;
  const x = a.row;
  const y = b.row;
  if (x === y) return true;
  if (x.type !== y.type || x.key !== y.key) return false;
  if (x.type === 'note') return x.note === (y as typeof x).note;
  if (x.type === 'fold') {
    const tools = (y as typeof x).tools;
    return x.tools.length === tools.length && x.tools.every((tool, i) => tool.item === tools[i].item);
  }
  return x.item === (y as typeof x).item;
}

const RowView = memo(function RowView({ row, ctx }: RowProps) {
  const l = lookOf(row, ctx);
  const Icon = l.icon;
  const folds = row.type === 'fold';
  const expands = opens(row);
  const open = expands && ctx.opened.has(row.key);
  /** The calls a folded row stands for are laid out. */
  const spread = folds && ctx.flipped.has(row.key);
  const notes = row.type === 'tool' ? row.notes : [];
  const inner = row.type === 'tool' ? row.inner : [];
  const innerShown = inner.length > 0 && agentShown(ctx, row.key);
  const under: Row[] = folds ? (spread ? row.tools : []) : [...notes, ...(innerShown ? inner : [])];
  const act = folds ? () => ctx.flip(row.key) : expands ? () => ctx.open(row.key) : undefined;
  const turned = folds ? spread : open;
  const calls = countCalls(inner);
  return (
    <li className={`trace-node is-${row.type} ${l.tone ? `tone-${l.tone}` : ''} ${open ? 'open' : ''}`}>
      {/* The whole row is the target; the button is there for the keyboard. */}
      <div className={`trace-row ${act ? 'can' : ''}`} onClick={act}>
        <button type="button" className="trace-main" disabled={!act} aria-expanded={act ? turned : undefined}>
          <Icon size={14} className="trace-icon" />
          <span className="trace-verb">{l.verb}</span>
          {l.target && <span className={`trace-target ${l.mono ? 'mono' : ''}`}>{l.target}</span>}
          {l.outcome && <span className="trace-outcome">→ {l.outcome}</span>}
        </button>
        {inner.length > 0 && (
          <button
            type="button"
            className="trace-fold"
            onClick={(e) => {
              e.stopPropagation();
              ctx.flip(row.key);
            }}
            aria-expanded={innerShown}
            title={innerShown ? 'Hide what this agent did' : 'Show what this agent did'}
          >
            {calls ? plural(calls, 'action') : 'what it said'}
            <ChevronRight size={11} className={innerShown ? 'rot' : ''} />
          </button>
        )}
        <Meta row={row} ctx={ctx} />
        <span className="trace-chevron">{act && <ChevronRight size={13} className={turned ? 'rot' : ''} />}</span>
      </div>
      {open && (
        // The stem to the rows below runs alongside an open detail.
        <div className={`trace-under ${under.length ? 'stem' : ''}`}>
          <div className="trace-detail">{detail(row, ctx)}</div>
        </div>
      )}
      {under.length > 0 && <Rows rows={under} ctx={ctx} />}
    </li>
  );
}, sameRow);

function Rows({ rows, ctx }: { rows: Row[]; ctx: Ctx }) {
  return (
    <ul className="trace-tree">
      {rows.map((row) => (
        <RowView key={row.key} row={row} ctx={ctx} />
      ))}
    </ul>
  );
}

// ---- counts ------------------------------------------------------------------------

const COUNTED: { key: keyof Tally; icon: LucideIcon; one: string; many: string; tone?: 'brain' | 'failed' }[] = [
  { key: 'read', icon: FileText, one: 'file read', many: 'files read' },
  { key: 'search', icon: Search, one: 'search', many: 'searches' },
  { key: 'run', icon: Terminal, one: 'command', many: 'commands' },
  { key: 'edit', icon: FilePen, one: 'edit', many: 'edits' },
  { key: 'agent', icon: Bot, one: 'agent', many: 'agents' },
  { key: 'web', icon: Globe, one: 'web lookup', many: 'web lookups' },
  { key: 'other', icon: Wrench, one: 'other call', many: 'other calls' },
  { key: 'brain', icon: Brain, one: 'exchange with the brain', many: 'exchanges with the brain', tone: 'brain' },
  { key: 'failed', icon: CircleAlert, one: 'failed', many: 'failed', tone: 'failed' },
];

/** What was done, in words: "3 files read · 2 commands". `lead` goes in front of the counts. */
function Summary({ tally, lead }: { tally: Tally; lead?: string }) {
  const parts = COUNTED.filter((c) => tally[c.key] > 0);
  if (!parts.length && !lead) return null;
  return (
    <span className="trace-words">
      {lead && <span>{lead}</span>}
      {parts.map((c) => (
        <span key={c.key} className={c.tone ? `hue-${c.tone}` : ''}>
          {plural(tally[c.key], c.one, c.many)}
        </span>
      ))}
    </span>
  );
}

/**
 * The same counts as icons, for where there is no room for words. They are
 * laid out from the right, last one first, so that when they do not all fit
 * it is the failures and the brain that stay.
 */
function Chips({ tally }: { tally: Tally }) {
  return (
    <span className="trace-chips">
      {COUNTED.filter((c) => tally[c.key] > 0).reverse().map((c) => (
        <span key={c.key} className={`trace-chip ${c.tone ? `hue-${c.tone}` : ''}`} title={plural(tally[c.key], c.one, c.many)}>
          <c.icon size={11} />
          {tally[c.key]}
        </span>
      ))}
    </span>
  );
}

// ---- beats: what was said ----------------------------------------------------------

const BeatView = memo(function BeatView({ beat, ctx }: { beat: Beat; ctx: Ctx }) {
  const has = beat.rows.length > 0;
  const folded = has && beatFolded(ctx, beat.key);
  const text = beat.type === 'prompt' || beat.type === 'said' ? beat.item.text : '';
  const long = text.length > 160 || text.trim().includes('\n');
  const open = long && ctx.opened.has(beat.key);
  const files = beat.type === 'end' ? turnFiles(beat.turn, ctx.cwd) : [];
  const act =
    beat.type === 'end' ? (files.length ? () => ctx.showChanges(beat.turn.n) : undefined) : long ? () => ctx.open(beat.key) : undefined;
  const final = beat.type === 'said' && beat.final;
  const Icon = beat.type === 'prompt' ? User : beat.type === 'said' ? (final ? CircleCheck : MessageSquareText) : beat.type === 'lead' ? Play : Flag;
  return (
    <li className={`trace-beat is-${beat.type} ${final ? 'final' : ''} ${has && !folded ? 'branched' : ''} ${open ? 'open' : ''}`}>
      <div className={`trace-row ${act ? 'can' : ''}`} onClick={act} title={files.length ? 'Show what this turn changed' : undefined}>
        <button type="button" className="trace-main" disabled={!act} aria-expanded={long ? open : undefined}>
          <Icon size={14} className="trace-icon" />
          {beat.type === 'prompt' && <span className="trace-who">You</span>}
          {beat.type === 'lead' && <span className="trace-verb">{beat.label}</span>}
          {beat.type === 'end' && <span className="trace-verb">{beat.turn.aborted ? 'Turn stopped' : 'Turn ended'}</span>}
          {text && <span className="trace-say">{beat.type === 'prompt' ? text.trim().replace(/\s*\n\s*/g, ' ') : excerpt(text)}</span>}
        </button>
        <span className="trace-meta">
          {beat.type === 'said' && beat.item.streaming && <Spinner size={10} />}
          {files.length > 0 && (
            <>
              <span>{plural(files.length, 'file')} changed</span>
              <Stats add={files.reduce((n, f) => n + f.additions, 0)} del={files.reduce((n, f) => n + f.deletions, 0)} />
            </>
          )}
        </span>
        {has && (
          <button
            type="button"
            className="trace-beat-fold"
            onClick={(e) => {
              e.stopPropagation();
              ctx.flip(beat.key);
            }}
            aria-expanded={!folded}
            title={folded ? 'Show what was done here' : 'Hide what was done here'}
          >
            <ChevronRight size={13} className={folded ? '' : 'rot'} />
          </button>
        )}
      </div>
      {open && (
        <div className={`trace-under ${has && !folded ? 'stem' : ''}`}>
          <div className="trace-detail">{beat.type === 'prompt' ? <div className="trace-text">{text}</div> : <Markdown text={text} />}</div>
        </div>
      )}
      {has &&
        (folded ? (
          <button type="button" className="trace-summary" onClick={() => ctx.flip(beat.key)} title="Show what was done here">
            {/* Notes and command output are not work, so they are not counted. */}
            {COUNTED.some((c) => beat.tally[c.key] > 0) ? <Summary tally={beat.tally} /> : plural(beat.rows.length, 'note')}
            <ChevronRight size={11} />
          </button>
        ) : (
          <Rows rows={beat.rows} ctx={ctx} />
        ))}
    </li>
  );
});

/** Time since `since`, counting while it is on screen. */
function Elapsed({ since }: { since: number }) {
  const [, tick] = useState(0);
  useEffect(() => {
    const t = setInterval(() => tick((n) => n + 1), 1000);
    return () => clearInterval(t);
  }, []);
  return <>{duration(Date.now() - since)}</>;
}

/** How long the session has been at what it is doing now, or how long until it goes on, counting while it is on screen. */
function NowClock({ now }: { now: Now }) {
  const [, tick] = useState(0);
  useEffect(() => {
    const t = setInterval(() => tick((n) => n + 1), 1000);
    return () => clearInterval(t);
  }, []);
  const how = [now.count, nowClock(now)].filter(Boolean).join(' · ');
  return how ? <span className="trace-meta">{how}</span> : null;
}

/** `working` says what the session is doing right now, for the turn that is still running. */
const TurnSection = memo(function TurnSection({ trace, ctx, working }: { trace: TraceTurn; ctx: Ctx; working?: Now }) {
  const beats = useMemo(() => filterBeats(trace.beats, ctx.filter), [trace.beats, ctx.filter]);
  if (!beats.length && !(working && ctx.filter === 'all')) return null;
  const { turn } = trace;
  const folded = turnFolded(ctx, trace.key);
  const spent = turn?.outputTokens
    ? `${compact(turn.outputTokens)} tokens written${turn.costUsd ? `, $${turn.costUsd.toFixed(2)} at list prices` : ''}`
    : undefined;
  return (
    <section className={`trace-turn ${working ? 'is-running' : ''}`}>
      <button type="button" className="trace-turn-head" onClick={() => ctx.flip(trace.key)} aria-expanded={!folded}>
        <ChevronRight size={13} className={folded ? '' : 'rot'} />
        <span className="trace-turn-n">{turn ? `Turn ${turn.n}` : 'After the last turn'}</span>
        <span className={`trace-turn-prompt ${trace.prompt ? '' : 'none'}`}>{oneLine(trace.prompt, 240) || 'Picked up on its own'}</span>
        <span className="trace-turn-meta">
          <Chips tally={trace.tally} />
          {working ? (
            <span className="trace-turn-live">
              <Spinner size={10} />
              <Elapsed since={trace.startTs} />
            </span>
          ) : (
            turn?.durationMs !== undefined && <span title={spent}>{duration(turn.durationMs)}</span>
          )}
          {turn?.aborted && <span className="badge">stopped</span>}
        </span>
      </button>
      {!folded && (
        <ol className="trace-trunk">
          {beats.map((beat) => (
            <BeatView key={beat.key} beat={beat} ctx={ctx} />
          ))}
          {working && ctx.filter === 'all' && (
            <li className="trace-beat is-live">
              <div className="trace-row" title={working.title}>
                <span className="trace-main">
                  <span className="trace-icon">
                    <Spinner size={12} />
                  </span>
                  <span className="trace-verb">{working.label}</span>
                  {working.detail && <span className={`trace-target ${working.mono ? 'mono' : ''}`}>{working.detail}</span>}
                </span>
                <NowClock now={working} />
              </div>
            </li>
          )}
        </ol>
      )}
    </section>
  );
});

// ---- the tab ---------------------------------------------------------------------------

const DEPTHS: { value: Depth; label: string; title: string }[] = [
  { value: 'turns', label: 'Turns', title: 'One line per turn' },
  { value: 'outline', label: 'Outline', title: 'What was said, with a count of what was done' },
  { value: 'full', label: 'Full', title: 'What was said and what was done' },
];

const FILTERS: { value: TraceFilter; label: string; title: string }[] = [
  { value: 'all', label: 'All', title: 'Everything' },
  { value: 'brain', label: 'Brain', title: 'Only what passed between the agent and the project brain' },
  { value: 'failed', label: 'Failed', title: 'Only what failed, was denied or raised a warning' },
];

function toggled(set: Set<string>, key: string): Set<string> {
  const next = new Set(set);
  if (!next.delete(key)) next.add(key);
  return next;
}

/** The session as a story: per turn, what was said, and under each statement what was done. */
export function Trace({ session, view, status }: { session: Session; view: View; status: Status | undefined }) {
  const home = useStore((s) => s.app?.home);
  const setScope = useStore((s) => s.setScope);
  const setPrefs = useStore((s) => s.setPrefs);
  const { scroller, content, stick, away, onScroll, follow } = useStick(session.id);
  const cache = useRef<TraceCache>(new Map());
  const turns = useMemo(() => buildTrace(view, cache.current), [view.items, view.turns]);
  const [filter, setFilter] = useState<TraceFilter>('all');
  const depth = useStore((s) => s.traceDepth);
  const [flipped, setFlipped] = useState<Set<string>>(() => new Set());
  const [opened, setOpened] = useState<Set<string>>(() => new Set());

  const ctx = useMemo<Ctx>(
    () => ({
      sessionId: session.id,
      cwd: session.cwd,
      home,
      filter,
      depth,
      flipped,
      opened,
      // Folding and opening move the page under the reader; do not also jump to the end.
      flip: (key) => {
        stick.current = false;
        setFlipped((set) => toggled(set, key));
      },
      open: (key) => {
        stick.current = false;
        setOpened((set) => toggled(set, key));
      },
      showChanges: (turn) => {
        setScope(session.id, { mode: 'turn', turn });
        setPrefs(onlyPanel('changes'));
      },
    }),
    [session.id, session.cwd, home, filter, depth, flipped, opened],
  );

  // Choosing a depth or a filter asks for that view of everything, so single folds give way.
  const pick = (next: { depth?: Depth; filter?: TraceFilter }) => {
    if (next.depth) setPrefs({ traceDepth: next.depth });
    if (next.filter) setFilter(next.filter);
    setFlipped(new Set());
  };

  const total = useMemo(() => turns.reduce((sum, t) => addTally(sum, t.tally), NO_TALLY), [turns]);
  const running = status?.state === 'running' || status?.state === 'awaiting';
  const now = useNow(session.id, view, session.cwd, home);
  const working = status?.state === 'awaiting' ? WAITING_FOR_YOU : now;
  const live = running ? view.turns.findLast((t) => t.endTs === undefined)?.n : undefined;
  const shown = filter === 'all' ? turns.length : turns.filter((t) => filterBeats(t.beats, filter).length).length;
  const count: Record<TraceFilter, number> = { all: 0, brain: total.brain, failed: total.failed };

  return (
    <div className="trace-wrap">
      <div className="trace-bar">
        <div className="trace-totals">
          <Summary tally={total} lead={plural(view.turns.length, 'turn')} />
        </div>
        <div className="seg" role="tablist" aria-label="How much of each turn to lay out">
          {DEPTHS.map((d, i) => (
            <button
              type="button"
              key={d.value}
              role="tab"
              aria-selected={depth === d.value}
              className={`seg-btn ${depth === d.value ? 'on' : ''}`}
              title={`${d.title} (${i + 1})`}
              data-hotkey={i + 1}
              onClick={() => pick({ depth: d.value })}
            >
              {d.label}
            </button>
          ))}
        </div>
        <div className="seg" role="tablist" aria-label="What the trace shows">
          {FILTERS.map((f) => (
            <button
              type="button"
              key={f.value}
              role="tab"
              aria-selected={filter === f.value}
              className={`seg-btn ${filter === f.value ? 'on' : ''}`}
              title={f.title}
              onClick={() => pick({ filter: f.value })}
            >
              {f.label}
              {count[f.value] > 0 && <span className="seg-count">{count[f.value]}</span>}
            </button>
          ))}
        </div>
      </div>
      <div className="trace" ref={scroller} onScroll={onScroll} tabIndex={-1} data-hints="trace">
        <div className="trace-inner" ref={content}>
          {turns.length === 0 ? (
            <div className="empty">
              <div className="empty-title">Nothing to trace yet</div>
              <div className="empty-sub">Each turn shows up here: what was said, and under it what the agent did.</div>
            </div>
          ) : shown === 0 ? (
            <div className="empty">
              <div className="empty-sub">
                {filter === 'brain' ? 'The agent and the brain have not exchanged anything in this session.' : 'Nothing in this session failed.'}
              </div>
            </div>
          ) : (
            turns.map((t) => <TurnSection key={t.key} trace={t} ctx={ctx} working={t.turn && t.turn.n === live ? working : undefined} />)
          )}
        </div>
      </div>
      {away && (
        <button type="button" className="jump" onClick={follow} title="Jump to latest (G)">
          <ArrowDown size={14} />
        </button>
      )}
    </div>
  );
}
