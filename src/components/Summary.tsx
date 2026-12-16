// The conversation summed up (experimental): what the user has to read stays
// as it is, and each stretch between is shown as what a small model made of
// it. See lib/summary. A turn at work also gets a checklist of its tasks,
// ticked as the agent gets them done. See lib/checklist.

import { Fragment, memo, useEffect, useRef, useState, type ReactNode } from 'react';
import { Check, ChevronRight, ListChecks, RotateCw, Sparkles } from 'lucide-react';
import { ask, due, type Run } from '../lib/checklist';
import { askKey, lay, retry, want, type Stretch } from '../lib/summary';
import { useStore } from '../store';
import type { Checklist, Item, Summary, TextItem, View } from '../types';
import { Markdown } from './Markdown';
import { Spinner } from './ui';

interface Ctx {
  sessionId: string;
  cwd?: string;
  home?: string;
  /** Draws items as the conversation does. */
  show: (items: Item[]) => ReactNode;
  /** A turn of the session is under way. */
  running: boolean;
}

function counted(n: number, one: string, many: string): string {
  return `${n} ${n === 1 ? one : many}`;
}

function what(stretch: Stretch): string {
  const parts = [];
  if (stretch.messages.length) parts.push(counted(stretch.messages.length, 'message', 'messages'));
  if (stretch.actions) parts.push(counted(stretch.actions, 'action', 'actions'));
  return parts.join(' and ');
}

function Said({ item }: { item: TextItem }) {
  return (
    <div className={`msg-text ${item.streaming ? 'streaming' : ''}`} data-seq={item.seq}>
      <Markdown text={item.text} />
    </div>
  );
}

/** Asks for the summary once the stretch comes near the screen, so only what is looked at costs a question. */
function useWhenSeen(on: boolean, ask: () => void) {
  const ref = useRef<HTMLDivElement>(null);
  const asked = useRef(ask);
  asked.current = ask;
  useEffect(() => {
    if (!on) return;
    const el = ref.current;
    if (!el || typeof IntersectionObserver === 'undefined') {
      asked.current();
      return;
    }
    const seen = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) {
          seen.disconnect();
          asked.current();
        }
      },
      { rootMargin: '600px 0px' },
    );
    seen.observe(el);
    return () => seen.disconnect();
  }, [on]);
  return ref;
}

const StretchView = memo(
  function StretchView({ stretch, summary, ctx }: { stretch: Stretch; summary: Summary | undefined; ctx: Ctx }) {
    const [whole, setWhole] = useState(false);
    const state = useStore((s) => s.asking[askKey(ctx.sessionId, stretch)]);
    const live = !stretch.closed && ctx.running;
    // A stretch a turn left unfinished, with nothing running to finish it, is read as it is.
    const unfinished = !stretch.closed && !ctx.running;
    const needed = stretch.closed && !stretch.short && !summary && !state;
    const ref = useWhenSeen(needed, () => want(ctx.sessionId, stretch, ctx.cwd, ctx.home));

    if (stretch.short || unfinished) return <>{ctx.show(stretch.items)}</>;

    const toggle = (
      <button type="button" className="sum-toggle" onClick={() => setWhole((w) => !w)} aria-expanded={whole}>
        {whole ? 'Sum up' : 'Show all'}
        <ChevronRight size={12} className={whole ? 'rot' : ''} />
      </button>
    );
    const head = (label: ReactNode, busy = false) => (
      <div className="sum-head">
        {busy ? <Spinner size={10} /> : <Sparkles size={12} />}
        <span className="sum-label">{label}</span>
        <span className="sum-what">{what(stretch)}</span>
        <span className="spacer" />
        {toggle}
      </div>
    );

    if (whole) {
      return (
        <div className="sum is-whole" ref={ref}>
          {head(summary ? 'Summed up' : live ? 'Working' : 'Not summed up yet')}
          <div className="sum-whole">{ctx.show(stretch.items)}</div>
        </div>
      );
    }

    if (live) {
      if (!stretch.messages.length && !stretch.actions) return null;
      // What the agent is saying now is worth reading as it comes. The spinner below says it is at work.
      const latest = stretch.messages[stretch.messages.length - 1];
      return (
        <>
          <div className="sum is-live" ref={ref}>
            {head('So far')}
          </div>
          {latest && <Said item={latest} />}
        </>
      );
    }

    if (!summary) {
      // Asked and answered, yet no summary came: as good as failed.
      const failed = state === 'failed' || state === 'done';
      return (
        <div className={`sum ${failed ? 'is-failed' : 'is-pending'}`} ref={ref}>
          {head(failed ? 'Could not sum this up' : 'Summing up', !failed)}
          {failed && (
            <button type="button" className="btn sum-retry" onClick={() => retry(ctx.sessionId, stretch, ctx.cwd, ctx.home)}>
              <RotateCw size={12} />
              Try again
            </button>
          )}
        </div>
      );
    }

    const bySeq = new Map(stretch.messages.map((m) => [m.seq, m]));
    const out: ReactNode[] = [];
    let first = true;
    summary.parts.forEach((part, n) => {
      if ('keep' in part) {
        const item = bySeq.get(part.keep);
        if (item) out.push(<Said key={n} item={item} />);
        return;
      }
      out.push(
        <div className="sum" key={n}>
          {first && head('Summary')}
          <div className="sum-text">
            <Markdown text={part.text} />
          </div>
        </div>,
      );
      first = false;
    });
    // Every part kept a message: the summary is those messages, and the rest is still one click away.
    if (first) out.unshift(<div className="sum" key="head">{head('Summary')}</div>);
    return <div className="sum-stretch" ref={ref}>{out}</div>;
  },
  (a, b) =>
    a.summary === b.summary &&
    a.ctx === b.ctx &&
    a.stretch.id === b.stretch.id &&
    a.stretch.closed === b.stretch.closed &&
    a.stretch.items.length === b.stretch.items.length &&
    a.stretch.items.every((item, i) => item === b.stretch.items[i]),
);

/** A task's words, with what it sets in backticks as code. */
function TaskText({ text }: { text: string }) {
  return <>{text.split('`').map((part, n) => (n % 2 ? <code key={n}>{part}</code> : part))}</>;
}

/**
 * The checklist of one turn, at the turn's end: above the spinner while the
 * agent works, above the turn's changes once it is through. It also keeps the
 * list up to date, which is why a turn at work has one before it has a list.
 */
const ChecklistView = memo(
  function ChecklistView({ run, list, latest, ctx }: { run: Run; list: Checklist | undefined; latest: boolean; ctx: Ctx }) {
    // The latest turn's list is open, and an earlier turn's is one line until it is opened.
    const [chosen, setChosen] = useState<boolean | null>(null);
    // A turn at work is asked about as it goes, a finished one only once it is looked at.
    const [seen, setSeen] = useState(!run.over);
    const [, again] = useState(0);
    const ref = useWhenSeen(!seen, () => setSeen(true));
    useEffect(() => {
      if (!seen) return;
      const wait = due(ctx.sessionId, run, list);
      if (wait === null) return;
      // A question that failed changes nothing on screen, so look again once it is through.
      const timer = setTimeout(() => void ask(ctx.sessionId, run, list, ctx.cwd, ctx.home).finally(() => again((n) => n + 1)), wait);
      return () => clearTimeout(timer);
    });

    if (!list?.tasks.length) return null;
    const live = !run.over;
    const open = chosen ?? latest;
    const done = list.tasks.filter((t) => t.state === 'done').length;
    return (
      <div className="sum checks" ref={ref}>
        <div className="sum-head">
          <ListChecks size={12} />
          <span className="sum-label">Tasks</span>
          <span className="sum-what">
            {done} of {list.tasks.length} done
          </span>
          <span className="spacer" />
          <button type="button" className="sum-toggle" onClick={() => setChosen(!open)} aria-expanded={open}>
            {open ? 'Hide' : 'Show'}
            <ChevronRight size={12} className={open ? 'rot' : ''} />
          </button>
        </div>
        {open && (
          <ul className="checks-list">
            {list.tasks.map((task, n) => {
              // With nothing at work, nothing is being done: what was left stays unticked.
              const state = task.state === 'doing' && !live ? 'todo' : task.state;
              return (
                <li className={`check is-${state}`} key={n}>
                  <span className="check-mark" role="img" aria-label={state === 'done' ? 'done' : state === 'doing' ? 'under way' : 'to do'}>
                    {state === 'done' ? <Check size={10} strokeWidth={3.5} /> : state === 'doing' ? <Spinner size={11} /> : null}
                  </span>
                  <span className="check-text">
                    <TaskText text={task.text} />
                  </span>
                </li>
              );
            })}
          </ul>
        )}
      </div>
    );
  },
  (a, b) =>
    a.list === b.list &&
    a.latest === b.latest &&
    a.ctx === b.ctx &&
    a.run.turn === b.run.turn &&
    a.run.over === b.run.over &&
    a.run.asked === b.run.asked &&
    a.run.items.length === b.run.items.length &&
    a.run.items.every((item, i) => item === b.run.items[i]),
);

/** The conversation's rows, summed up. */
export function summaryRows(view: View, ctx: Ctx): ReactNode[] {
  const out: ReactNode[] = [];
  let run: Item[] = [];
  const flush = () => {
    if (run.length) out.push(<Fragment key={`v:${run[0].key}`}>{ctx.show(run)}</Fragment>);
    run = [];
  };
  // The turn being read: all of it so far, and what the user asked for in it.
  let turn: Item[] = [];
  let asked = '';
  let own = false;
  const last = view.turns[view.turns.length - 1];
  const checklist = (n: number, ended: boolean) => {
    const list = view.checklists[n];
    // Only a turn at work gets a list. A finished one shows the list it got.
    if (!ended || list) {
      flush();
      const over = ended || !ctx.running;
      out.push(<ChecklistView key={`c:${ctx.sessionId}:${n}`} run={{ turn: n, items: turn, asked, over }} list={list} latest={n === last?.n} ctx={ctx} />);
    }
    turn = [];
    own = false;
  };
  for (const block of lay(view)) {
    if (block.type === 'item') {
      const { item } = block;
      if (item.kind === 'turn') checklist(item.n, true);
      else turn.push(item);
      // A turn's own prompt is what it was asked. A turn without one goes by the last.
      if (item.kind === 'user' && !item.steer) {
        asked = own ? `${asked}\n\n${item.text}` : item.text;
        own = true;
      }
      run.push(item);
      continue;
    }
    flush();
    const { stretch } = block;
    turn.push(...stretch.items);
    out.push(<StretchView key={`s:${stretch.items[0].key}`} stretch={stretch} summary={view.summaries[stretch.id]} ctx={ctx} />);
  }
  // The turn at work, or one that never got its end.
  if (last && last.endTs === undefined) checklist(last.n, false);
  flush();
  return out;
}
