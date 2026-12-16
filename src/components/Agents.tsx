import { Fragment, memo, useCallback, useEffect, useMemo, useState } from 'react';
import {
  ArrowDown,
  ArrowLeft,
  Bot,
  ChevronLeft,
  ChevronRight,
  CircleAlert,
  CircleCheck,
  CircleStop,
  CornerDownRight,
  MessageSquareReply,
} from 'lucide-react';
import { focusPane } from '../keys';
import { useStore } from '../store';
import type { AgentRun, AgentStatus, Session, ToolItem, View } from '../types';
import {
  agentDoing,
  agentGroups,
  agentItems,
  agentRuns,
  agentSteps,
  agentTitle,
  agentWorked,
  modelName,
  type AgentRow,
} from '../lib/agents';
import { findRefresh } from '../lib/find';
import { compact, duration } from '../lib/format';
import { useStick } from '../lib/stick';
import { ChatFind, NO_TURNS, renderItems, rowCtx, type Ctx } from './Timeline';
import { IconButton, Spinner } from './ui';

const STATUS: Record<AgentStatus, string> = { running: 'working', done: 'finished', failed: 'failed', stopped: 'stopped' };

function plural(n: number, one: string, many = one + 's'): string {
  return `${n} ${n === 1 ? one : many}`;
}

/** The time now, ticking each second while `live`. */
function useNow(live: boolean): number {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (!live) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [live]);
  return now;
}

function Mark({ status }: { status: AgentStatus }) {
  if (status === 'running') {
    return (
      <span className="agent-mark">
        <Spinner size={12} />
      </span>
    );
  }
  const Icon = status === 'done' ? CircleCheck : status === 'failed' ? CircleAlert : CircleStop;
  return <Icon size={14} className={`agent-mark is-${status}`} />;
}

/** What kind of agent it is, on which model, and how much it has done. */
function Facts({ tool }: { tool: ToolItem }) {
  const agent = tool.agent!;
  const now = useNow(agent.status === 'running');
  const steps = agentSteps(tool);
  const worked = agentWorked(tool, now);
  const model = modelName(agent.model);
  return (
    <>
      {agent.type && <span>{agent.type}</span>}
      {model && <span>{model}</span>}
      {agent.background && <span title="The agent that started it went on without waiting for it">background</span>}
      {steps > 0 && <span>{plural(steps, 'tool call')}</span>}
      {agent.tokens !== undefined && agent.tokens > 0 && <span>{compact(agent.tokens)} tokens</span>}
      {worked >= 1000 && <span>{duration(worked)}</span>}
    </>
  );
}

// ---- the list ------------------------------------------------------------------

const RowView = memo(function RowView(props: { row: AgentRow; cwd: string; home?: string; onOpen: (id: string) => void }) {
  const { tool, depth } = props.row;
  const agent = tool.agent!;
  const running = agent.status === 'running';
  return (
    <button
      type="button"
      className={`agent-row is-${agent.status}`}
      data-agent={tool.id}
      style={depth ? { marginLeft: depth * 22, width: `calc(100% - ${depth * 22}px)` } : undefined}
      onClick={() => props.onOpen(tool.id)}
      title={depth ? 'Started by the subagent above it' : undefined}
    >
      {depth > 0 && <CornerDownRight size={13} className="agent-nest" />}
      <Mark status={agent.status} />
      <span className="agent-row-main">
        <span className="agent-row-title">{agentTitle(tool)}</span>
        <span className="agent-facts">
          <Facts tool={tool} />
        </span>
        {running && <span className="agent-doing">{agentDoing(tool, props.cwd, props.home)}</span>}
      </span>
      {!running && agent.status !== 'done' && <span className={`badge ${agent.status === 'failed' ? 'badge-red' : ''}`}>{STATUS[agent.status]}</span>}
      <ChevronRight size={13} className="agent-chevron" />
    </button>
  );
});

// ---- one subagent ----------------------------------------------------------------

const CLIP_CHARS = 700;
const CLIP_LINES = 9;

/** What the subagent was asked. Agents write each other long prompts, so a long one starts cut short. */
const Prompt = memo(function Prompt({ text, label }: { text: string; label: string }) {
  const [all, setAll] = useState(false);
  const lines = text.trim().split('\n');
  const long = text.length > CLIP_CHARS || lines.length > CLIP_LINES;
  const shown = all || !long ? text.trim() : lines.slice(0, CLIP_LINES).join('\n').slice(0, CLIP_CHARS).trimEnd() + '…';
  return (
    <div className="agent-prompt">
      <div className="agent-prompt-label">{label}</div>
      <div className="agent-prompt-text">{shown}</div>
      {long && (
        <button type="button" className="link" onClick={() => setAll((a) => !a)}>
          {all ? 'Show less' : `Show all ${lines.length} lines`}
        </button>
      )}
    </div>
  );
});

/** How one stretch of its work ended, or that it is still at it. */
function RunEnd({ run, status }: { run: AgentRun; status: AgentStatus }) {
  const now = useNow(run.endTs === undefined);
  if (run.endTs === undefined) {
    if (status !== 'running') return null;
    return (
      <div className="working">
        <Spinner />
        <span>Working</span>
        <span className="muted">{duration(now - run.ts)}</span>
      </div>
    );
  }
  const how = status === 'failed' ? 'Failed' : status === 'stopped' ? 'Stopped' : 'Finished';
  return (
    <div className="turn-rule">
      <span>
        {how} · {duration(run.endTs - run.ts)}
      </span>
    </div>
  );
}

function Transcript({ session, tool, ctx, by }: { session: Session; tool: ToolItem; ctx: Ctx; by: string }) {
  const agent = tool.agent!;
  const finding = useStore((s) => !!s.find);
  // Stay on the newest output while it grows, unless the user scrolled up.
  const { scroller, content, away, onScroll, follow } = useStick(`${session.id}:${tool.id}`);
  const runs = agentRuns(tool);
  // What it did before the harness said it had started belongs to its first run.
  const parts = useMemo(
    () => runs.map((run, i) => renderItems(agentItems(tool.children.slice(i ? run.at : 0, runs[i + 1]?.at)), ctx, NO_TURNS)),
    [tool.children, agent.runs, ctx],
  );

  // Keep the find's highlights right as output comes in, and when another subagent is shown.
  useEffect(() => {
    if (!finding) return;
    const timer = setTimeout(findRefresh, 200);
    return () => clearTimeout(timer);
  }, [tool.children, finding]);

  // A subagent that just came on screen takes the keyboard, so its keys work at once.
  useEffect(() => {
    if (document.activeElement === document.body) scroller.current?.focus({ preventScroll: true });
  }, [tool.id]);

  return (
    <div className="timeline-wrap">
      <ChatFind />
      <div className="timeline" ref={scroller} onScroll={onScroll} tabIndex={-1} data-hints="subagent">
        <div className="timeline-inner" ref={content}>
          {runs.map((run, i) => (
            <Fragment key={i}>
              {run.prompt && <Prompt text={run.prompt} label={i ? `Sent to it later by ${by}` : `Asked by ${by}`} />}
              {parts[i]}
              <RunEnd run={run} status={i === runs.length - 1 ? agent.status : 'done'} />
            </Fragment>
          ))}
          {/* A harness that does not report its subagents as tasks: what it did, with no prompt to head it. */}
          {!runs.length && renderItems(agentItems(tool.children), ctx, NO_TURNS)}
          {!runs.length && !tool.children.length && <div className="empty-sub">Nothing from this subagent yet.</div>}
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

// ---- the tab ---------------------------------------------------------------------

/**
 * The session's subagents: the list of them, or what one of them was asked,
 * said and did. A subagent's work is the same items the conversation folds
 * under the call that started it, laid out on their own.
 */
export function Agents({ session, view }: { session: Session; view: View }) {
  const home = useStore((s) => s.app?.home);
  const shownId = useStore((s) => s.agentShown[session.id]);
  const showAgent = useStore((s) => s.showAgent);
  const groups = useMemo(() => agentGroups(view.agents), [view.agents]);
  const rows = useMemo(() => groups.flatMap((g) => g.rows), [groups]);
  const ctx = useMemo(() => rowCtx(session.id, session.cwd, home), [session.id, session.cwd, home]);
  const at = rows.findIndex((r) => r.tool.id === shownId);
  const tool = rows[at]?.tool;
  const running = view.agents.filter((a) => a.agent?.status === 'running').length;

  const open = useCallback((id: string) => showAgent(session.id, id), [session.id]);
  const back = () => {
    showAgent(session.id);
    // The row it was opened from takes the cursor back.
    setTimeout(() => {
      const list = Array.from(document.querySelectorAll<HTMLElement>('.agents [data-agent]'));
      (list.find((row) => row.dataset.agent === shownId) ?? document.querySelector<HTMLElement>('.agents'))?.focus({ preventScroll: true });
    }, 0);
  };
  const step = (d: number) => {
    const next = rows[at + d];
    if (next) showAgent(session.id, next.tool.id);
  };
  /** The call that started it, or for a subagent's own subagent, the call its line began with. */
  const origin = (from: ToolItem): ToolItem => {
    const parent = from.agent?.parent && view.agents.find((a) => a.id === from.agent!.parent);
    return parent ? origin(parent) : from;
  };
  const goToStart = () => {
    if (!tool) return;
    useStore.setState({ jump: { sessionId: session.id, seq: 0, tool: origin(tool).id, terms: [], nonce: Date.now() } });
    setTimeout(() => focusPane('chat'), 0);
  };

  if (tool?.agent) {
    const parent = tool.agent.parent && view.agents.find((a) => a.id === tool.agent!.parent);
    return (
      <div className="agents-wrap">
        <div className="agents-bar">
          <IconButton title="All subagents" hotkey="h" onClick={back}>
            <ArrowLeft size={14} />
          </IconButton>
          <Mark status={tool.agent.status} />
          <span className="agents-title" title={agentTitle(tool)}>
            {agentTitle(tool)}
          </span>
          <span className="agent-facts">
            <Facts tool={tool} />
          </span>
          {tool.agent.status !== 'done' && (
            <span className={`badge ${tool.agent.status === 'failed' ? 'badge-red' : tool.agent.status === 'running' ? 'badge-accent' : ''}`}>
              {STATUS[tool.agent.status]}
            </span>
          )}
          <span className="spacer" />
          <IconButton title="Go to where it was started in the conversation" hotkey="m" onClick={goToStart}>
            <MessageSquareReply size={14} />
          </IconButton>
          <IconButton title="Previous subagent" hotkey="[" disabled={at <= 0} onClick={() => step(-1)}>
            <ChevronLeft size={14} />
          </IconButton>
          <IconButton title="Next subagent" hotkey="]" disabled={at >= rows.length - 1} onClick={() => step(1)}>
            <ChevronRight size={14} />
          </IconButton>
        </div>
        <Transcript session={session} tool={tool} ctx={ctx} by={parent ? `the subagent "${agentTitle(parent)}"` : 'the main agent'} />
      </div>
    );
  }

  return (
    <div className="agents-wrap">
      <div className="agents-bar">
        <Bot size={14} />
        <span className="agent-facts agents-count">
          <span>{plural(view.agents.length, 'subagent')}</span>
          {running > 0 && <span className="agents-live">{running} working</span>}
        </span>
        <span className="spacer" />
        <span className="agents-hint">Agents this conversation's agent started to work for it. Pick one to see what it did.</span>
      </div>
      <div className="agents" tabIndex={-1} data-hints="subagents">
        <div className="agents-inner">
          {groups.map((group) => (
            <section className="agents-group" key={group.turn}>
              {groups.length > 1 && <div className="agents-group-title">{group.turn ? `Turn ${group.turn}` : 'Between turns'}</div>}
              {group.rows.map((row) => (
                <RowView key={row.tool.id} row={row} cwd={session.cwd} home={home} onOpen={open} />
              ))}
            </section>
          ))}
        </div>
      </div>
    </div>
  );
}
