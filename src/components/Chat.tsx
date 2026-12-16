import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Archive,
  ArchiveRestore,
  Bot,
  Brain,
  Check,
  Copy,
  FileDiff,
  FolderGit2,
  GitBranch,
  MessageSquareQuote,
  Moon,
  Pencil,
  Shapes,
  Telescope,
} from 'lucide-react';
import { api } from '../api';
import { focusPane } from '../keys';
import { panelOf, useStatus, useStore, useTabs, type Lens } from '../store';
import type { PermissionReq, Session, Status, View } from '../types';
import { relPath } from '../lib/format';
import { startedFrom, tabLabel } from '../lib/tabs';
import { changedCount } from '../lib/turns';
import { Agents } from './Agents';
import { Composer } from './Composer';
import { PermissionDock, TrustDock } from './Permission';
import { StatusLine } from './StatusLine';
import { TabStrip } from './Tabs';
import { PromptText, Timeline } from './Timeline';
import { Trace } from './Trace';
import { IconButton, NameInput, Spinner } from './ui';

/** The key that opens each lens, and from it goes back to the conversation. */
const LENS_KEY: Record<Exclude<Lens, 'chat'>, string> = { summary: 's', trace: 't', agents: 'u' };

/** The session title. Click it to rename the session. */
function Title({ session }: { session: Session }) {
  const fail = useStore((s) => s.fail);
  const [editing, setEditing] = useState(false);
  if (editing) {
    return (
      <NameInput
        className="chat-title-edit"
        value={session.title}
        onSave={(title) => api.renameSession(session.id, title).catch(fail)}
        onClose={() => setEditing(false)}
      />
    );
  }
  return (
    <button type="button" className="chat-title" title="Rename session" onClick={() => setEditing(true)}>
      <span>{session.title}</span>
      <Pencil size={11} />
    </button>
  );
}

/** How long the pointer rests on the button before the prompt shows, and how long it may be away before it goes. */
const PEEK_MS = 350;
const LEAVE_MS = 200;

/**
 * The prompt the session's work started from, behind a button beside the
 * title. Resting the pointer on the button shows it for as long as the pointer
 * stays on it or on the prompt. A click, or `p`, keeps it up until it is put
 * away: by the same again, Escape, or a click elsewhere.
 */
function StartedFrom({ session }: { session: Session }) {
  const tabs = useTabs(session);
  const clients = useStore((s) => s.app?.clients);
  const from = useMemo(() => startedFrom(tabs), [tabs]);
  const [up, setUp] = useState<'peek' | 'held' | null>(null);
  const [copied, setCopied] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  useEffect(() => {
    if (up !== 'held') return;
    const away = (e: MouseEvent) => {
      if (!box.current?.contains(e.target as Node)) setUp(null);
    };
    const key = (e: KeyboardEvent) => e.key === 'Escape' && setUp(null);
    window.addEventListener('mousedown', away);
    window.addEventListener('keydown', key);
    return () => {
      window.removeEventListener('mousedown', away);
      window.removeEventListener('keydown', key);
    };
  }, [up]);
  if (!from) return null;

  // The pointer only changes what a click has not pinned.
  const soon = (to: 'peek' | null, ms: number) => {
    clearTimeout(timer.current);
    timer.current = setTimeout(() => setUp((now) => (now === 'held' ? now : to)), ms);
  };
  const toggle = () => {
    clearTimeout(timer.current);
    setUp((now) => (now === 'held' ? null : 'held'));
  };
  const show = () => {
    clearTimeout(timer.current);
    setUp(null);
    // Land on the message, reading rather than typing.
    useStore.setState({ jump: { sessionId: from.tab.id, seq: from.prompt.seq, tool: null, terms: [], nonce: Date.now() } });
    void useStore.getState().open(from.tab.id, false);
    setTimeout(() => focusPane('chat'), 0);
  };
  const copy = () => {
    void navigator.clipboard.writeText(from.text).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1200);
    });
  };
  const when = new Date(from.prompt.ts).toLocaleString(undefined, { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' });
  return (
    <div className="origin" ref={box} onMouseEnter={() => soon('peek', PEEK_MS)} onMouseLeave={() => soon(null, LEAVE_MS)}>
      <button
        type="button"
        className={`icon-btn ${up === 'held' ? 'active' : ''}`}
        aria-label="The prompt this session started from"
        aria-expanded={!!up}
        // The prompt itself is what resting on the button shows.
        title={up ? undefined : 'The prompt this session started from (p)'}
        data-hotkey="p"
        onClick={toggle}
      >
        <MessageSquareQuote size={13} />
      </button>
      {up && (
        <div className="origin-card" role="dialog" aria-label="The prompt this session started from">
          <div className="origin-head">
            <span className="origin-what">Started from</span>
            <span title={new Date(from.prompt.ts).toLocaleString()}>{when}</span>
            {/* With several conversations, which of them it was sent in. */}
            {tabs.length > 1 && <span className="origin-tab">in {tabLabel(from.tab, clients ?? [])}</span>}
          </div>
          <div className="origin-text">
            <PromptText text={from.text} />
            {from.prompt.cut && '…'}
          </div>
          {from.prompt.cut && <div className="origin-cut">This is its start. The conversation has all of it.</div>}
          <div className="origin-foot">
            <button type="button" className="btn" onClick={show}>
              Show in conversation
            </button>
            {!from.prompt.cut && (
              <button type="button" className="btn" onClick={copy}>
                {copied ? <Check size={12} /> : <Copy size={12} />}
                {copied ? 'Copied' : 'Copy'}
              </button>
            )}
          </div>
        </div>
      )}
    </div>
  );
}

/**
 * One conversation of a session, under what the session's tabs share: its
 * title, where it works, and the strip that switches between them.
 */
export function Chat({ session }: { session: Session }) {
  const view = useStore((s) => s.views[session.id]);
  const status = useStatus(session.id);
  const app = useStore((s) => s.app);
  const panel = useStore(panelOf);
  const togglePanel = useStore((s) => s.togglePanel);
  const toReview = useStore((s) => s.app?.brain_pending[session.project_id] ?? 0);
  const brainOn = useStore((s) => s.app?.settings.brain ?? true);
  const setLens = (lens: Lens) => useStore.setState((s) => ({ lens: { ...s.lens, [session.id]: lens } }));
  // A search result points into the conversation, so it brings that back.
  const jumping = useStore((s) => s.jump?.sessionId === session.id);
  // The summary is an experiment, offered only while it is turned on.
  const summaries = useStore((s) => !!s.app?.settings.summaries);
  const chosen = useStore((s) => s.lens[session.id] ?? 'chat');
  // The subagents get a tab once the conversation has started one.
  const agents = view?.agents.length ?? 0;
  const lens: Lens = jumping || (chosen === 'summary' && !summaries) || (chosen === 'agents' && !agents) ? 'chat' : chosen;
  const tracing = lens === 'trace';
  useEffect(() => {
    if (jumping) setLens('chat');
  }, [jumping]);
  const show = (to: Lens) => {
    setLens(to);
    // The view that held the keyboard goes away with the switch; hand it to the one that comes.
    setTimeout(() => {
      if (document.activeElement === document.body) focusPane('chat');
    }, 0);
  };
  const fail = useStore((s) => s.fail);

  const project = app?.projects.find((p) => p.id === session.project_id);
  const client = app?.clients.find((c) => c.id === session.client_id);
  const pending = useMemo(() => {
    if (!view || !status?.pending.length) return [];
    return status.pending.map((id) => view.permissions[id]).filter((p) => p && p.state === 'pending');
  }, [view?.permissions, status?.pending]);
  const changed = useMemo(() => (view ? changedCount(view, session.cwd) : 0), [view?.turns, session.cwd]);

  const branch = session.worktree?.branch ?? project?.branch;
  return (
    <div className="chat">
      <header className="chat-head">
        <Title session={session} />
        <StartedFrom session={session} />
        <div className="chat-meta">
          <span title={session.cwd}>{project?.name ?? relPath(session.cwd, undefined, app?.home)}</span>
          {session.worktree_pending ? (
            <span className="chip" title="Your first message names the branch. Oak creates its worktree and starts there.">
              <FolderGit2 size={11} />
              new branch
            </span>
          ) : branch && (
            <span className="chip" title={session.worktree ? `worktree at ${session.worktree.path}` : 'branch'}>
              {session.worktree ? <FolderGit2 size={11} /> : <GitBranch size={11} />}
              {branch}
            </span>
          )}
          {session.discovery && (
            <span className="chip" title="A discovery session: it works in the repo directory itself, with no worktree of its own">
              <Telescope size={11} />
              discovery
            </span>
          )}
          {client && <span className="chip">{client.name}</span>}
        </div>
        <span className="spacer" />
        <div className="seg" role="tablist" aria-label="How to look at this conversation">
          {/* A lens's key opens it, and pressed again goes back to the conversation. */}
          <button
            type="button"
            role="tab"
            aria-selected={lens === 'chat'}
            className={`seg-btn ${lens === 'chat' ? 'on' : ''}`}
            onClick={() => show('chat')}
            title={`The conversation${lens === 'chat' ? '' : ` (${LENS_KEY[lens]})`}`}
            data-hotkey={lens === 'chat' ? undefined : LENS_KEY[lens]}
          >
            Chat
          </button>
          {summaries && (
            <button
              type="button"
              role="tab"
              aria-selected={lens === 'summary'}
              className={`seg-btn ${lens === 'summary' ? 'on' : ''}`}
              onClick={() => show('summary')}
              title="Experimental: the conversation summed up by a small model. Your messages, the agent's questions and what matters stay word for word; the agent never sees the summaries (s)"
              data-hotkey={lens === 'summary' ? undefined : 's'}
            >
              Summary
            </button>
          )}
          <button
            type="button"
            role="tab"
            aria-selected={tracing}
            className={`seg-btn ${tracing ? 'on' : ''}`}
            onClick={() => show('trace')}
            title="Every action of the agent, turn by turn, as a tree (t)"
            data-hotkey={tracing ? undefined : 't'}
          >
            Trace
          </button>
          {agents > 0 && (
            <button
              type="button"
              role="tab"
              aria-selected={lens === 'agents'}
              className={`seg-btn ${lens === 'agents' ? 'on' : ''}`}
              onClick={() => show('agents')}
              title="The agents this conversation's agent started to work for it. Pick one to see what it was asked, said and did (u)"
              data-hotkey={lens === 'agents' ? undefined : 'u'}
            >
              {/* Short on room, the header shows the tab as an icon with its count. */}
              <Bot size={12} className="seg-icon" />
              <span className="seg-word">Subagents</span>
              <span className="seg-count">{agents}</span>
            </button>
          )}
        </div>
        {(status?.background ?? 0) > 0 && (
          <span className="chip" title="Background tasks running in the harness">
            <Spinner size={9} /> {status?.background} background
          </span>
        )}
        {status?.process && (
          <IconButton
            title="Put the harness process to sleep. The conversation resumes on your next message."
            onClick={() => api.stopSession(session.id).catch(fail)}
          >
            <Moon size={14} />
          </IconButton>
        )}
        {!session.archived_at && (
          <IconButton
            title="Archive this session with all its tabs: put it away, keeping everything. A message brings it back."
            onClick={() => {
              void useStore.getState().archive(session.id);
              // This button goes with the session; the keyboard stays in the pane.
              setTimeout(() => document.activeElement === document.body && focusPane('chat'), 0);
            }}
          >
            <Archive size={14} />
          </IconButton>
        )}
        <button
          type="button"
          className={`btn changes-toggle ${panel === 'artifacts' ? 'on' : ''}`}
          onClick={() => togglePanel('artifacts')}
          title="What the agent made in this conversation: plans, documents, pictures (a)"
          data-hotkey="a"
        >
          <Shapes size={13} />
          <span className="toggle-label">Artifacts</span>
          {view && view.artifacts.length > 0 && <span className="count">{view.artifacts.length}</span>}
        </button>
        <button
          type="button"
          className={`btn changes-toggle ${panel === 'brain' ? 'on' : ''}`}
          onClick={() => togglePanel('brain')}
          title={`${toReview ? `The project brain: ${toReview} to review` : 'The project brain: what agents know beyond the code'}${brainOn ? '' : ', turned off in Settings'} (b)`}
          data-hotkey="b"
        >
          <Brain size={13} />
          <span className="toggle-label">Brain</span>
          {toReview > 0 && <span className="count">{toReview}</span>}
        </button>
        <button
          type="button"
          className={`btn changes-toggle ${panel === 'changes' ? 'on' : ''}`}
          onClick={() => togglePanel('changes')}
          title="Show or hide file changes (c)"
          data-hotkey="c"
        >
          <FileDiff size={13} />
          <span className="toggle-label">Changes</span>
          {changed > 0 && <span className="count">{changed}</span>}
        </button>
      </header>
      <TabStrip session={session} />
      {!view ? (
        // The header and the tabs stay put while a conversation opened for the first time loads.
        <div className="chat-loading">
          <Spinner size={16} />
        </div>
      ) : (
        <ChatBody key={session.id} session={session} view={view} status={status} lens={lens} pending={pending} />
      )}
    </div>
  );
}

function ChatBody(props: { session: Session; view: View; status: Status | undefined; lens: Lens; pending: PermissionReq[] }) {
  const { session, view, status, lens, pending } = props;
  const fail = useStore((s) => s.fail);
  return (
    <>
      {lens === 'trace' ? (
        <Trace session={session} view={view} status={status} />
      ) : lens === 'agents' ? (
        <Agents session={session} view={view} />
      ) : (
        <Timeline session={session} view={view} status={status} summed={lens === 'summary'} />
      )}
      {/* A prompt has a slot of its own, which gives up height where the composer's cannot. */}
      {pending.length > 0 ? (
        <div className="dock dock-prompt">
          <PermissionDock session={session} requests={pending} />
        </div>
      ) : (
        // The agent waits on a request and not on this, so a request comes first.
        view.trust?.state === 'asked' && (
          <div className="dock dock-prompt">
            <TrustDock session={session} trust={view.trust} />
          </div>
        )
      )}
      <div className="dock">
        {session.archived_at && (
          <div className="archived-bar">
            <Archive size={13} />
            <span>
              Archived {new Date(session.archived_at).toLocaleDateString(undefined, { month: 'short', day: 'numeric' })}. Everything
              is kept, and your next message brings it back.
            </span>
            <span className="spacer" />
            <button type="button" className="btn" onClick={() => api.unarchiveSession(session.id).catch(fail)}>
              <ArchiveRestore size={13} />
              Unarchive
            </button>
          </div>
        )}
        {/* A tab put away by itself reads the same way while its session is in use. */}
        {!session.archived_at && session.tab_archived_at && (
          <div className="archived-bar">
            <Archive size={13} />
            <span>
              This tab was archived {new Date(session.tab_archived_at).toLocaleDateString(undefined, { month: 'short', day: 'numeric' })}.
              Everything is kept, and your next message brings it back.
            </span>
            <span className="spacer" />
            <button type="button" className="btn" onClick={() => api.unarchiveTab(session.id).catch(fail)}>
              <ArchiveRestore size={13} />
              Unarchive
            </button>
          </div>
        )}
        <Composer session={session} view={view} status={status} />
        <StatusLine session={session} view={view} />
      </div>
    </>
  );
}
