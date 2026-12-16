import { memo, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { ArrowDown, ChevronRight, CircleAlert, FileDiff as FileDiffIcon, Info, TriangleAlert } from 'lucide-react';
import type { Item, NoticeItem, Session, Status, ThinkingItem, ToolItem, Turn, View } from '../types';
import { onlyPanel, useStore } from '../store';
import { nowClock, useNow } from '../lib/activity';
import { find, findAt, findClear, findRefresh, findStep } from '../lib/find';
import { baseName, compact, dirName, duration, relPath } from '../lib/format';
import { useStick } from '../lib/stick';
import { turnFiles } from '../lib/turns';
import { FindBar } from './FindBar';
import { Markdown } from './Markdown';
import { summaryRows } from './Summary';
import { ToolRow } from './ToolRow';
import { Spinner, Stats } from './ui';

/** What rows need from the session. It stays the same object while the session does, so rows that did not change are not drawn again. */
export interface Ctx {
  sessionId: string;
  cwd?: string;
  home?: string;
  /** Draws the items an agent produced under its tool call. */
  nested: (items: Item[]) => ReactNode;
}

export const NO_TURNS: Turn[] = [];

/** The context for a session's rows. Make it once per session: a new one draws every row again. */
export function rowCtx(sessionId: string, cwd: string | undefined, home: string | undefined): Ctx {
  const made: Ctx = { sessionId, cwd, home, nested: (items) => renderItems(items, made, NO_TURNS) };
  return made;
}

/** A prompt's words, with the slash command it starts with set apart. */
export function PromptText({ text }: { text: string }) {
  const m = /^(\/[\w:.-]+)(\s[\s\S]*)?$/.exec(text);
  if (!m) return <>{text}</>;
  return (
    <>
      <span className="slash">{m[1]}</span>
      {m[2]}
    </>
  );
}

const UserMsg = memo(function UserMsg({ text, seq, steer, queued }: { text: string; seq?: number; steer?: boolean; queued?: boolean }) {
  const how = steer ? (queued ? 'Steered in from the queue' : 'Steered into the running turn') : queued ? 'From the queue' : null;
  return (
    <div className={`msg-user ${steer ? 'is-steer' : ''}`} data-seq={seq}>
      {how && <div className="msg-how">{how}</div>}
      <div className="bubble">
        <PromptText text={text} />
      </div>
    </div>
  );
});

const Thinking = memo(function Thinking({ item }: { item: ThinkingItem }) {
  const [open, setOpen] = useState(false);
  const has = item.text.trim().length > 0;
  const label = item.streaming
    ? `Thinking${item.tokens ? ` · ${compact(item.tokens)} tokens` : ''}`
    : `Thought${item.durationMs ? ` for ${duration(item.durationMs)}` : ''}`;
  return (
    <div className={`thinking ${item.streaming ? 'live' : ''}`}>
      <button type="button" className="thinking-head" disabled={!has} onClick={() => setOpen((o) => !o)}>
        {item.streaming && <Spinner size={10} />}
        <span>{label}</span>
        {has && <ChevronRight size={12} className={open ? 'rot' : ''} />}
      </button>
      {open && has && <div className="thinking-body">{item.text}</div>}
    </div>
  );
});

const Notice = memo(function Notice({ item }: { item: NoticeItem }) {
  const Icon = item.level === 'error' ? CircleAlert : item.level === 'warn' ? TriangleAlert : Info;
  return (
    <div className={`notice notice-${item.level}`}>
      <Icon size={13} />
      <div>
        <div>{item.text}</div>
        {item.detail && <pre className="notice-detail">{item.detail}</pre>}
      </div>
    </div>
  );
});

const TurnSummary = memo(function TurnSummary({ turn, ctx }: { turn: Turn; ctx: Ctx }) {
  const setScope = useStore((s) => s.setScope);
  const setPrefs = useStore((s) => s.setPrefs);
  const files = useMemo(() => turnFiles(turn, ctx.cwd), [turn, ctx.cwd]);
  const took = duration(turn.durationMs);
  if (!files.length) {
    return (
      <div className="turn-rule">
        <span>
          Turn {turn.n}
          {took && ` · ${took}`}
          {turn.aborted && ' · stopped'}
        </span>
      </div>
    );
  }
  const add = files.reduce((n, f) => n + f.additions, 0);
  const del = files.reduce((n, f) => n + f.deletions, 0);
  const show = (path?: string) => {
    setScope(ctx.sessionId, { mode: 'turn', turn: turn.n }, path);
    setPrefs(onlyPanel('changes'));
  };
  return (
    <div className="turn-card">
      <button type="button" className="turn-head" onClick={() => show()}>
        <FileDiffIcon size={14} />
        <span className="turn-title">
          {files.length} {files.length === 1 ? 'file' : 'files'} changed
        </span>
        <Stats add={add} del={del} />
        <span className="turn-meta">
          Turn {turn.n}
          {took && ` · ${took}`}
        </span>
      </button>
      <div className="turn-files">
        {files.slice(0, 12).map((f) => (
          <button type="button" className="turn-file" key={f.path} onClick={() => show(f.path)} title={f.path}>
            <span className={`file-status st-${f.status}`}>{f.status[0].toUpperCase()}</span>
            <span className="file-path">
              <span className="file-dir">{dirName(f.path)}</span>
              {baseName(f.path)}
            </span>
            {f.binary ? <span className="muted">binary</span> : <Stats add={f.additions} del={f.deletions} />}
          </button>
        ))}
        {files.length > 12 && (
          <button type="button" className="turn-file more" onClick={() => show()}>
            and {files.length - 12} more
          </button>
        )}
      </div>
    </div>
  );
});

export function renderItems(items: Item[], ctx: Ctx, turns: Turn[]): ReactNode {
  const out: ReactNode[] = [];
  let group: ToolItem[] = [];
  const flush = () => {
    if (!group.length) return;
    out.push(
      <div className="tool-group" key={`g:${group[0].key}`}>
        {group.map((t) => (
          <ToolRow key={t.key} tool={t} cwd={ctx.cwd} home={ctx.home} renderItems={ctx.nested} />
        ))}
      </div>,
    );
    group = [];
  };
  for (const item of items) {
    // What the brain told the agent belongs to the trace, not the conversation.
    if (item.kind === 'brain') continue;
    if (item.kind === 'tool') {
      group.push(item);
      continue;
    }
    flush();
    switch (item.kind) {
      case 'user':
        out.push(<UserMsg key={item.key} text={item.text} seq={item.seq} steer={item.steer} queued={item.queued} />);
        break;
      case 'text':
        // A reply that was started but has no words yet: the line under the turn says it is being written.
        if (!item.text && item.streaming) break;
        out.push(
          <div className={`msg-text ${item.streaming ? 'streaming' : ''}`} key={item.key} data-seq={item.seq}>
            <Markdown text={item.text} />
          </div>,
        );
        break;
      case 'thinking':
        // A thought with no visible text only earns a line once it is over and took a while:
        // while it lasts, the line under the turn says so.
        if (item.text.trim() || (!item.streaming && (item.durationMs ?? 0) >= 3000)) {
          out.push(<Thinking key={item.key} item={item} />);
        }
        break;
      case 'local':
        out.push(
          <div className="local" key={item.key}>
            <Markdown text={item.text} />
          </div>,
        );
        break;
      case 'notice':
        out.push(<Notice key={item.key} item={item} />);
        break;
      case 'turn': {
        const turn = turns.find((t) => t.n === item.n);
        if (turn) out.push(<TurnSummary key={item.key} turn={turn} ctx={ctx} />);
        break;
      }
    }
  }
  flush();
  return out;
}

/**
 * The line under a running turn: what the session is doing right now, how far
 * that has come and for how long, and how long the turn has run.
 */
function Working({ id, view, status, cwd, home }: { id: string; view: View; status: Status | undefined; cwd?: string; home?: string }) {
  const [, tick] = useState(0);
  const running = status?.state === 'running';
  useEffect(() => {
    if (!running) return;
    const t = setInterval(() => tick((n) => n + 1), 1000);
    return () => clearInterval(t);
  }, [running]);
  const now = useNow(id, view, cwd, home);
  if (!running) return null;
  const turn = view.turns[view.turns.length - 1];
  const at = Date.now();
  const how = [now.count, nowClock(now, at)].filter(Boolean).join(' · ');
  return (
    <div className="working" title={now.title}>
      <Spinner />
      <span className="working-what">{now.label}</span>
      {now.detail && <span className={`working-detail ${now.mono ? 'mono' : ''}`}>{now.detail}</span>}
      {how && <span className="working-how">{how}</span>}
      {turn && !turn.endTs && status?.process && <span className="working-turn">turn {duration(at - turn.startTs)}</span>}
    </div>
  );
}

/** The conversation's find box. It reads the find itself, so typing in it does not draw the timeline again. */
export function ChatFind() {
  const state = useStore((s) => s.find);
  return <FindBar state={state} pane="chat" placeholder="Find in conversation" onQuery={find} onStep={findStep} onClear={findClear} />;
}

export const Timeline = memo(function Timeline(props: { session: Session; view: View; status: Status | undefined; summed?: boolean }) {
  const { session, view, status, summed } = props;
  const home = useStore((s) => s.app?.home);
  const jump = useStore((s) => (s.jump?.sessionId === session.id ? s.jump : null));
  const finding = useStore((s) => !!s.find);
  // Stay pinned to the newest output while it grows, unless the user scrolled up.
  const { scroller, content, stick, away, onScroll, follow } = useStick(session.id);

  // A find belongs to the conversation it was typed in.
  useEffect(() => {
    const left = useStore.getState().find;
    if (left && left.sessionId !== session.id) findClear();
  }, [session.id]);

  // Go to the message a search result pointed at, or the tool call an artifact or a brain entry came from.
  useEffect(() => {
    const root = content.current;
    if (!jump || !root) return;
    useStore.setState({ jump: null });
    const all = (selector: string) => Array.from(root.querySelectorAll<HTMLElement>(selector));
    let anchors = jump.tool ? all(`[data-tool=${JSON.stringify(jump.tool)}]`) : [];
    // A tool call folded into an agent's row is not on screen; its message is the next best place.
    if (!anchors.length) anchors = all(`[data-seq="${jump.seq}"]`);
    stick.current = false;
    // A message that is not on screen (folded into a tool call, say) still gets its words found.
    if (anchors.length) findAt(anchors, jump.terms);
    else if (jump.terms.length) find(jump.terms.join(' '), { terms: jump.terms });
  }, [jump?.nonce]);

  // Keep the highlights right as output streams in.
  useEffect(() => {
    if (!finding) return;
    const timer = setTimeout(findRefresh, 200);
    return () => clearTimeout(timer);
  }, [view.items, finding]);

  const ctx = useMemo(() => rowCtx(session.id, session.cwd, home), [session.id, session.cwd, home]);
  // Stretches never hold a turn's end, so drawing them needs no turns, and their context stays put while turns change.
  const turns = useRef(view.turns);
  turns.current = view.turns;
  const running = status?.state === 'running' || status?.state === 'awaiting';
  const sumCtx = useMemo(
    () => ({ sessionId: session.id, cwd: session.cwd, home, running, show: (items: Item[]) => renderItems(items, ctx, turns.current) }),
    [session.id, session.cwd, home, running, ctx],
  );
  const rows = useMemo(
    () => (summed ? summaryRows(view, sumCtx) : renderItems(view.items, ctx, view.turns)),
    [summed, view.items, view.turns, view.summaries, view.checklists, ctx, sumCtx],
  );
  const empty = view.items.length === 0;
  return (
    <div className="timeline-wrap">
      <ChatFind />
      <div className="timeline" ref={scroller} onScroll={onScroll} tabIndex={-1} data-hints="conversation">
        <div className="timeline-inner" ref={content}>
          {empty ? (
            <div className="empty">
              <div className="empty-title">{session.discovery ? 'What should we look into?' : 'What should we work on?'}</div>
              <div className="empty-sub">
                {session.worktree_pending
                  ? 'Your first message names a new branch. Oak creates its worktree and starts there.'
                  : session.discovery
                    ? `Discovery in ${relPath(session.cwd, undefined, home)}: the repo directory itself, no worktree.`
                    : relPath(session.cwd, undefined, home) + (session.worktree ? ` · ${session.worktree.branch}` : '')}
              </div>
            </div>
          ) : (
            rows
          )}
          <Working id={session.id} view={view} status={status} cwd={session.cwd} home={home} />
        </div>
      </div>
      {away && (
        <button type="button" className="jump" onClick={follow} title="Jump to latest (G)">
          <ArrowDown size={14} />
        </button>
      )}
    </div>
  );
});
