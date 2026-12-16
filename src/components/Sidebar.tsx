import { memo, useEffect, useRef, useState } from 'react';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { openUrl } from '@tauri-apps/plugin-opener';
import {
  Archive,
  ArchiveRestore,
  ArrowUp,
  Check,
  ChevronRight,
  Code,
  Eye,
  FilePen,
  FileMinus,
  FilePlus,
  FlaskConical,
  FolderPlus,
  GitBranch,
  GitMerge,
  GitPullRequest,
  GitPullRequestArrow,
  GitPullRequestClosed,
  GitPullRequestDraft,
  Hammer,
  House,
  ListOrdered,
  LoaderCircle,
  Monitor,
  Pencil,
  Plus,
  ScanEye,
  Server,
  Settings,
  Telescope,
  Trash2,
  Upload,
  X,
  Zap,
  type LucideIcon,
} from 'lucide-react';
import { api } from '../api';
import { focusPane } from '../keys';
import { useStore } from '../store';
import type { Project, Session, SessionGit, Status } from '../types';
import { timeAgo } from '../lib/format';
import { hostOf, machines, type Machine } from '../lib/hosts';
import { currentPr, describeGit, stageOf, type Stage, type StageKey } from '../lib/stage';
import { startSort } from '../lib/sortable';
import { groupStatus, lastUsed, listed, rootOf, sessionsOnly, startedFrom, startedHint, tabsOf } from '../lib/tabs';
import { IconButton, NameInput, StatusIcon } from './ui';

const STAGE_ICON: Record<StageKey, LucideIcon> = {
  dev: Code,
  pushed: Upload,
  draft: GitPullRequestDraft,
  review: Eye,
  approved: Check,
  changes: GitPullRequestArrow,
  merged: GitMerge,
  closed: GitPullRequestClosed,
  'doing-dev': Code,
  'doing-test': FlaskConical,
  'doing-review': ScanEye,
  'doing-pr': GitPullRequest,
  'doing-merge': GitMerge,
  'doing-build': Hammer,
};

const CHECKS: Record<string, [LucideIcon, string]> = {
  pending: [LoaderCircle, 'checks running'],
  passed: [Check, 'checks passed'],
  failed: [X, 'checks failed'],
};

/**
 * The second line of a session in a repository: the stage its work is in, its
 * pull request, the files it added, changed and deleted, and commits not pushed.
 */
function GitLine({ git, stage }: { git: SessionGit | undefined; stage: Stage | null }) {
  const pr = git && currentPr(git);
  const files = git && git.added + git.modified + git.deleted > 0;
  if (!stage && !pr && !files) return null;
  const StageIcon = stage && STAGE_ICON[stage.key];
  const unpushed = git ? (git.upstream ? git.unpushed : git.ahead && git.pr?.state !== 'merged' ? git.ahead : 0) : 0;
  const [ChecksIcon, checksLabel] = (pr?.state === 'open' && pr.checks && CHECKS[pr.checks]) || [null, ''];
  return (
    <div className="session-git" title={git ? describeGit(git, stage) : stage?.label}>
      {stage && StageIcon && (
        <span className={`git-stage is-${stage.key}${stage.live ? ' is-live' : ''}`}>
          <StageIcon size={11} />
          {stage.label}
        </span>
      )}
      {pr && (
        <button
          type="button"
          className={`git-pr is-${pr.state}${pr.draft ? ' is-draft' : ''}`}
          title={`Open PR #${pr.number} on ${git?.repo?.split('/')[0] ?? 'the web'}`}
          onClick={(e) => {
            e.stopPropagation();
            if (/^https?:\/\//.test(pr.url)) void openUrl(pr.url).catch(() => {});
          }}
        >
          <GitPullRequest size={11} />#{pr.number}
          {ChecksIcon && (
            <ChecksIcon size={10} className={`git-checks is-${pr.checks}${pr.checks === 'pending' ? ' is-spinning' : ''}`} aria-label={checksLabel} />
          )}
        </button>
      )}
      {git && files && (
        <span className="git-files">
          {git.added > 0 && (
            <span className="git-added">
              <FilePlus size={10} />
              {git.added}
            </span>
          )}
          {git.modified > 0 && (
            <span className="git-modified">
              <FilePen size={10} />
              {git.modified}
            </span>
          )}
          {git.deleted > 0 && (
            <span className="git-deleted">
              <FileMinus size={10} />
              {git.deleted}
            </span>
          )}
        </span>
      )}
      {unpushed > 0 && (
        <span className="git-unpushed">
          <ArrowUp size={10} />
          {unpushed}
        </span>
      )}
    </div>
  );
}

/**
 * One session. `tabs` are its conversations: what the row says of status and
 * time covers all of them, and resting on its title tells what it was started for.
 */
const SessionRow = memo(function SessionRow({ session, tabs, active }: { session: Session; tabs: Session[]; active: boolean }) {
  const kind = sessionKind(session);
  const status = useStore((s) => groupStatus(tabs.map((t) => s.statuses[t.id])));
  // Of its tabs, the one at work says what the session is doing.
  const doing = useStore((s) => busiest(tabs.map((t) => s.statuses[t.id])));
  const git = useStore((s) => s.gits[session.id]);
  const stage = stageOf(doing, git);
  // The count is of the tabs in its strip; the ones put away are still the session's.
  const inUse = tabs.filter((t) => !t.tab_archived_at).length;
  // Messages waiting in its tabs' queues, and whether any of those queues is paused.
  const queued = useStore((s) => tabs.reduce((n, t) => n + (s.statuses[t.id]?.queued ?? 0), 0));
  const held = useStore((s) => tabs.some((t) => s.statuses[t.id]?.held));
  const open = useStore((s) => s.openSession);
  const archive = useStore((s) => s.archive);
  const fail = useStore((s) => s.fail);
  const reorder = useStore((s) => s.reorderSessions);
  const editing = useStore((s) => s.renaming === session.id);
  const setEditing = (on: boolean) => useStore.setState({ renaming: on ? session.id : null });
  const row = useRef<HTMLDivElement>(null);
  const closeEdit = () => {
    setEditing(false);
    // An edit ended from the keyboard leaves focus nowhere; put it back on the row.
    setTimeout(() => document.activeElement === document.body && row.current?.focus(), 0);
  };

  return (
    <div
      ref={row}
      className={`session ${active ? 'active' : ''}`}
      onClick={() => !editing && open(session.id)}
      onDoubleClick={() => setEditing(true)}
      // Dragged up or down among its project's sessions, it stays where it is let go.
      onPointerDown={(e) => !editing && startSort(e, 'data-session', (ids) => reorder(session.project_id, ids))}
      role="button"
      tabIndex={0}
      data-nav
      data-session={session.id}
    >
      <div className="session-main">
        <StatusIcon status={status} />
        {editing ? (
          <NameInput
            className="session-edit"
            value={session.title}
            onSave={(title) => api.renameSession(session.id, title).catch(fail)}
            onClose={closeEdit}
          />
        ) : (
          <span className="session-title" title={startedHint(startedFrom(tabs))}>
            {session.title}
          </span>
        )}
        {inUse > 1 && (
          <span className="session-tabs" title={`${inUse} tabs`}>
            {inUse}
          </span>
        )}
        {queued > 0 && (
          <span className={`session-queued ${held ? 'is-held' : ''}`} title={`${queued} queued${held ? ', paused' : ''}`}>
            <ListOrdered size={10} />
            {queued}
          </span>
        )}
        {kind === 'oneshot' && (
          <span
            className="session-kind is-oneshot"
            title={`One-shot session · its description runs as a /goal${session.worktree ? ` on ${session.worktree.branch}` : ''}`}
          >
            <Zap size={11} />
          </span>
        )}
        {kind === 'worktree' && (
          <span
            className="session-kind is-worktree"
            title={session.worktree ? `Worktree session · ${session.worktree.branch}` : 'Worktree session · branch named from the first message'}
          >
            <GitBranch size={11} />
          </span>
        )}
        {kind === 'discovery' && (
          <span className="session-kind is-discovery" title="Discovery session · works in the project's own checkout, without a worktree">
            <Telescope size={11} />
          </span>
        )}
        <span className="session-time">{timeAgo(lastUsed(tabs))}</span>
        {!editing && (
          <IconButton
            title="Rename session"
            className="session-act"
            onClick={(e) => {
              e.stopPropagation();
              setEditing(true);
            }}
          >
            <Pencil size={12} />
          </IconButton>
        )}
        <IconButton
          title="Archive: put away, keeping everything"
          className="session-act"
          onClick={(e) => {
            e.stopPropagation();
            void archive(session.id);
          }}
        >
          <Archive size={12} />
        </IconButton>
        <IconButton
          title="Delete session and what Oak kept of it"
          className="session-act"
          onClick={(e) => {
            e.stopPropagation();
            void useStore.getState().deleteSession(session);
          }}
        >
          <Trash2 size={12} />
        </IconButton>
      </div>
      <GitLine git={git} stage={stage} />
    </div>
  );
});

/**
 * How a session works: on a worktree of its own, or as a discovery session in
 * the project's checkout without one (B-36). A Home session, or one in a
 * directory git does not track, is neither.
 */
function sessionKind(session: Session): 'oneshot' | 'worktree' | 'discovery' | null {
  if (session.oneshot) return 'oneshot';
  if (session.worktree || session.worktree_pending) return 'worktree';
  return session.discovery ? 'discovery' : null;
}

/** The status of the tab that is at work and says what it does, else of the one that most needs the user. */
function busiest(statuses: (Status | undefined)[]): Status | undefined {
  return statuses.find((st) => st?.doing && (st.state === 'running' || st.state === 'awaiting' || st.background > 0)) ?? groupStatus(statuses);
}

/**
 * One project and its sessions. `grouped` says it sits under its machine,
 * which then names the host.
 */
function ProjectGroup({ project, sessions, all, grouped }: { project: Project; sessions: Session[]; all: Session[]; grouped?: boolean }) {
  const collapsed = useStore((s) => !!s.collapsed[project.id]);
  const toggle = useStore((s) => s.toggleProject);
  // The session on screen, whichever of its tabs is up.
  const activeId = useStore((s) => rootOf(s.app?.sessions ?? [], s.activeId)?.id);
  const setDialog = useStore((s) => s.setDialog);
  const newSession = useStore((s) => s.newSession);
  const newDiscovery = useStore((s) => s.newDiscovery);
  const newOneShot = useStore((s) => s.newOneShot);
  const toReview = useStore((s) => s.app?.brain_pending[project.id] ?? 0);
  const host = useStore((s) => hostOf(s.app, project));
  const fail = useStore((s) => s.fail);

  const add = (e: React.MouseEvent) => {
    e.stopPropagation();
    newSession(project.id);
  };
  const discover = (e: React.MouseEvent) => {
    e.stopPropagation();
    newDiscovery(project.id);
  };
  const fire = (e: React.MouseEvent) => {
    e.stopPropagation();
    newOneShot(project.id);
  };
  const remove = (e: React.MouseEvent) => {
    e.stopPropagation();
    setDialog({
      type: 'confirm',
      title: `Remove ${project.name}?`,
      body: `The project and its sessions are removed from Oak. Files and worktrees on ${host ? host.name : 'disk'} are not touched.`,
      action: 'Remove',
      danger: true,
      onConfirm: () => api.removeProject(project.id).catch(fail),
    });
  };

  return (
    <div className="project" data-project={project.id}>
      <div
        className="project-head"
        data-head
        onClick={() => toggle(project.id)}
        title={host ? `${project.path} on ${host.name} (${host.destination})` : project.path}
        role="button"
        aria-expanded={!collapsed}
        tabIndex={-1}
        data-nav
      >
        <ChevronRight size={12} className={`chev ${collapsed ? '' : 'rot'}`} />
        {project.home ? <House size={13} className="project-icon" /> : null}
        {host && !grouped ? <Server size={12} className="project-icon" /> : null}
        <span className="project-name">{project.name}</span>
        {host && !grouped && <span className="project-host">{host.name}</span>}
        {project.branch && <span className="project-branch">{project.branch}</span>}
        {!project.reachable && (
          <span className="badge badge-red" title={`Oak cannot reach ${host?.destination ?? 'the host'} right now`}>
            offline
          </span>
        )}
        {project.reachable && !project.exists && <span className="badge badge-red">missing</span>}
        {toReview > 0 && (
          <span className="badge badge-accent" title={`${toReview} brain ${toReview === 1 ? 'entry' : 'entries'} to review`}>
            {toReview}
          </span>
        )}
        <span className="spacer" />
        {!project.home && (
          <IconButton title="Remove project" className="on-hover" onClick={remove}>
            <Trash2 size={12} />
          </IconButton>
        )}
        {/* Where there are worktrees to give; elsewhere every session works in place. */}
        {project.is_git && !project.home && (
          <IconButton
            title={`New discovery session in ${project.name}: works in the repo directory, no worktree`}
            onClick={discover}
            className="on-hover"
          >
            <Telescope size={13} />
          </IconButton>
        )}
        {project.is_git && !project.home && (
          <IconButton
            title={`One-shot in ${project.name}: pick a model, describe the work, and it runs as a /goal on a new worktree`}
            onClick={fire}
          >
            <Zap size={13} />
          </IconButton>
        )}
        <IconButton title={`New session in ${project.name}`} onClick={add} className="project-add">
          <Plus size={14} />
        </IconButton>
      </div>
      {!collapsed && (
        <div className="sessions">
          {sessions.map((s) => (
            <SessionRow key={s.id} session={s} tabs={tabsOf(all, s.id)} active={s.id === activeId} />
          ))}
          {sessions.length === 0 && (
            <button type="button" className="session-empty" onClick={add}>
              New session
            </button>
          )}
        </div>
      )}
    </div>
  );
}

/**
 * Archived sessions, tucked behind one button. The list opens a session to
 * read, brings one back or deletes it; it has its own keys while it is open.
 */
function ArchiveMenu({ projects, sessions }: { projects: Project[]; sessions: Session[] }) {
  const [open, setOpen] = useState(false);
  const openSession = useStore((s) => s.openSession);
  const activeId = useStore((s) => rootOf(s.app?.sessions ?? [], s.activeId)?.id);
  const days = useStore((s) => s.app?.settings.archive_after_days ?? 0);
  // With their tabs, which say what each session was started for.
  const all = useStore((s) => s.app?.sessions);
  const fail = useStore((s) => s.fail);
  const box = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const away = (e: MouseEvent) => {
      if (!box.current?.contains(e.target as Node)) setOpen(false);
    };
    window.addEventListener('mousedown', away);
    // The list takes the keyboard, on its first session when it has one.
    (list.current?.querySelector<HTMLElement>('[data-archived]') ?? list.current)?.focus({ preventScroll: true });
    return () => window.removeEventListener('mousedown', away);
  }, [open]);

  const close = () => {
    setOpen(false);
    button.current?.focus({ preventScroll: true });
  };
  const read = (session: Session) => {
    setOpen(false);
    // Reading, not typing: a message would bring it back.
    void openSession(session.id, false);
    // The list is gone, so the keyboard goes where the session is.
    setTimeout(() => focusPane('chat'), 0);
  };
  const unarchive = (session: Session) => api.unarchiveSession(session.id).catch(fail);

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    // While the list is open, plain keys are its own and not the sidebar's.
    e.stopPropagation();
    const rows = Array.from(list.current?.querySelectorAll<HTMLElement>('[data-archived]') ?? []);
    const at = rows.indexOf(document.activeElement as HTMLElement);
    const session = sessions.find((s) => s.id === rows[at]?.dataset.archived);
    const step = e.key === 'ArrowDown' || e.key === 'j' ? 1 : e.key === 'ArrowUp' || e.key === 'k' ? -1 : 0;
    if (e.key === 'Escape' || e.key === 'q') close();
    else if (step && rows.length) rows[Math.min(Math.max(at + step, 0), rows.length - 1)].focus();
    else if (e.key === 'Enter' && session) read(session);
    else if (e.key === 'u' && session) {
      // The row goes back to the sidebar, so the cursor moves to the one after it.
      (rows[at + 1] ?? rows[at - 1] ?? list.current)?.focus();
      void unarchive(session);
    } else return;
    e.preventDefault();
  };

  const groups = projects
    .map((project) => ({
      project,
      sessions: sessions.filter((s) => s.project_id === project.id).sort((a, b) => (b.archived_at ?? 0) - (a.archived_at ?? 0)),
    }))
    .filter((g) => g.sessions.length);

  return (
    <div className="archive" ref={box}>
      <button
        ref={button}
        type="button"
        className={`icon-btn archive-btn ${open ? 'active' : ''}`}
        title="Archived sessions (A)"
        aria-label="Archived sessions"
        aria-expanded={open}
        data-hotkey="A"
        onClick={() => setOpen((o) => !o)}
      >
        <Archive size={15} />
        {sessions.length > 0 && <span className="archive-count">{sessions.length}</span>}
      </button>
      {open && (
        <div className="archive-menu" role="menu" aria-label="Archived sessions" ref={list} tabIndex={-1} onKeyDown={onKeyDown}>
          <div className="archive-about">
            {sessions.length
              ? 'Put away, with everything kept. Open one to read it; a message brings it back.'
              : days > 0
                ? `Nothing is archived. A session moves here after ${days} days without a turn, or when you archive it.`
                : 'Nothing is archived. A session moves here when you archive it.'}
          </div>
          {groups.map(({ project, sessions }) => (
            <div className="archive-group" key={project.id}>
              <div className="archive-project">{project.name}</div>
              {sessions.map((s) => (
                <div
                  className={`archived-row ${s.id === activeId ? 'active' : ''}`}
                  key={s.id}
                  role="menuitem"
                  tabIndex={0}
                  data-archived={s.id}
                  onClick={() => read(s)}
                  title={[s.title, startedHint(startedFrom(tabsOf(all ?? [], s.id)))].filter(Boolean).join('\n\n')}
                >
                  <span className="archived-title">{s.title}</span>
                  <span className="archived-when" title={`Archived ${new Date(s.archived_at ?? 0).toLocaleString()}`}>
                    {timeAgo(s.archived_at ?? 0)}
                  </span>
                  <IconButton
                    title="Unarchive: back among the sessions (u)"
                    className="archived-act"
                    onClick={(e) => {
                      e.stopPropagation();
                      void unarchive(s);
                    }}
                  >
                    <ArchiveRestore size={12} />
                  </IconButton>
                  <IconButton
                    title="Delete session and what Oak kept of it"
                    className="archived-act"
                    onClick={(e) => {
                      e.stopPropagation();
                      setOpen(false);
                      void useStore.getState().deleteSession(s);
                    }}
                  >
                    <Trash2 size={12} />
                  </IconButton>
                </div>
              ))}
            </div>
          ))}
          {sessions.length > 0 && (
            <div className="archive-keys">
              <kbd>Enter</kbd> read <kbd>u</kbd> unarchive <kbd>Esc</kbd> close
            </div>
          )}
        </div>
      )}
    </div>
  );
}

/**
 * A machine and what is on it: its Home first, then its projects. Its button
 * adds a project there; Home has its own for a new session.
 */
function MachineGroup({ machine, sessions }: { machine: Machine; sessions: Session[] }) {
  const key = machineKey(machine.id);
  const collapsed = useStore((s) => !!s.collapsed[key]);
  const toggle = useStore((s) => s.toggleProject);
  const setDialog = useStore((s) => s.setDialog);
  const daemon = useStore((s) => s.daemon);
  // Every host has a Home, so a host that does not answer shows on it.
  const offline = !!machine.host && machine.projects.some((p) => !p.reachable);
  const where = machine.here ? 'this computer' : machine.name;
  const reach = machine.host ?? (daemon?.host ? { destination: daemon.host.destination, home: daemon.host.home } : undefined);
  const addProject = (e: React.MouseEvent) => {
    e.stopPropagation();
    setDialog({ type: 'add-project', hostId: machine.host?.id ?? null });
  };
  return (
    <div className="machine" data-project={key}>
      <div
        className="machine-head"
        data-head
        data-nav
        tabIndex={-1}
        role="button"
        aria-expanded={!collapsed}
        title={reach ? `${reach.destination}, home ${reach.home}` : undefined}
        onClick={() => toggle(key)}
      >
        <ChevronRight size={12} className={`chev ${collapsed ? '' : 'rot'}`} />
        {machine.here ? <Monitor size={12} className="project-icon" /> : <Server size={12} className="project-icon" />}
        <span className="machine-name">{machine.name}</span>
        {machine.daemon && daemon?.host && (
          <span className="badge" title="Oak's daemon lives here: sessions keep running while this window is closed">
            daemon
          </span>
        )}
        {offline && (
          <span className="badge badge-red" title={`Oak's daemon cannot reach ${machine.host?.destination} right now`}>
            offline
          </span>
        )}
        <span className="spacer" />
        <IconButton title={`Add a project on ${where}`} className="project-add" onClick={addProject}>
          <FolderPlus size={13} />
        </IconButton>
      </div>
      {!collapsed && (
        <div className="machine-body">
          {machine.projects.map((p) => (
            <ProjectGroup key={p.id} project={p} sessions={listed(sessions, p)} all={sessions} grouped />
          ))}
          {!machine.projects.some((p) => !p.home) && (
            <button type="button" className="session-empty machine-empty" onClick={addProject}>
              Add a project on {where}
            </button>
          )}
        </div>
      )}
    </div>
  );
}

/** What a machine's group is folded under, beside the projects' own. */
export function machineKey(id: string): string {
  return `machine:${id}`;
}

/**
 * Pick a directory on this computer and add it as a project. While the
 * daemon lives on a host, this computer is one of its hosts.
 */
export async function pickProject() {
  const dir = await openDialog({ directory: true, multiple: false, title: 'Add a project' });
  const daemon = useStore.getState().daemon;
  if (typeof dir === 'string') await projectAdded(await api.addProject(dir, daemon?.host ? (daemon.self_id ?? undefined) : undefined));
}

/** Show a project that was just added, open. */
export function projectAdded(project: Project) {
  if (useStore.getState().collapsed[project.id]) useStore.getState().toggleProject(project.id);
}

/** How often the sidebar looks at its sessions' branches again. */
const GIT_EVERY_MS = 20_000;

/**
 * How the app stands with its daemon, when that is worth a line: while it
 * moves, and while the daemon on a host is out of reach or too old to use.
 */
function DaemonLine() {
  const daemon = useStore((s) => s.daemon);
  const fail = useStore((s) => s.fail);
  const [updating, setUpdating] = useState(false);
  if (!daemon) return null;
  if (daemon.moving) return <div className="daemon-line">{daemon.moving}…</div>;
  if (!daemon.host || daemon.connected) return null;
  const name = daemon.host.name;
  const update = () => {
    setUpdating(true);
    api
      .daemonUpdate()
      .catch(fail)
      .finally(() => setUpdating(false));
  };
  return (
    <div className="daemon-line daemon-line-off" role="status">
      {daemon.outdated ? (
        <>
          The daemon on {name} runs another version of Oak.{' '}
          <button type="button" className="btn" onClick={update} disabled={updating || !daemon.installable}>
            {updating ? 'Updating…' : 'Update it'}
          </button>
        </>
      ) : daemon.error ? (
        `Reconnecting to the daemon on ${name}: ${daemon.error}`
      ) : (
        `Connecting to the daemon on ${name}…`
      )}
    </div>
  );
}

export function Sidebar() {
  const app = useStore((s) => s.app);
  const daemon = useStore((s) => s.daemon);
  const setDialog = useStore((s) => s.setDialog);
  const focused = useStore((s) => s.pane === 'sidebar');
  const loadGit = useStore((s) => s.loadGit);
  const [, tick] = useState(0);
  useEffect(() => {
    const t = setInterval(() => tick((n) => n + 1), 30_000);
    return () => clearInterval(t);
  }, []);

  // The sessions listed in repositories. Home has none, and a missing project or a host out of reach nothing to look at.
  const gitIds = (app?.projects ?? [])
    .filter((p) => p.is_git && !p.home && p.exists && p.reachable)
    .flatMap((p) => listed(app?.sessions ?? [], p).map((s) => s.id))
    .join(' ');
  useEffect(() => {
    const ids = gitIds ? gitIds.split(' ') : [];
    if (!ids.length) return;
    void loadGit(ids);
    const t = setInterval(() => !document.hidden && void loadGit(ids), GIT_EVERY_MS);
    return () => clearInterval(t);
  }, [gitIds, loadGit]);

  // Folders are browsed in Oak, so a host's are too; with hosts the form asks which machine.
  const addProject = () => setDialog({ type: 'add-project' });

  const projects = app?.projects ?? [];
  const sessions = app?.sessions ?? [];
  // Archived sessions are out of the lists. They wait behind the archive button.
  // A session's tabs are not rows of their own: they show inside the session.
  const archived = sessionsOnly(sessions).filter((s) => s.archived_at);
  return (
    <nav className={`sidebar ${focused ? 'pane-on' : ''}`}>
      <div className="sidebar-head">
        <span className="brand">Oak</span>
        <span className="spacer" />
        <ArchiveMenu projects={projects} sessions={archived} />
        <IconButton title="Add project" onClick={addProject}>
          <FolderPlus size={15} />
        </IconButton>
        <IconButton title="Settings" onClick={() => setDialog({ type: 'settings' })}>
          <Settings size={15} />
        </IconButton>
      </div>
      <DaemonLine />
      <div className="projects" tabIndex={-1} data-hints="sessions">
        {/* With a host, the sidebar is by machine: this one, then each host, each with its Home and projects. */}
        {app?.hosts.length
          ? machines(app, daemon).map((m) => <MachineGroup key={m.id} machine={m} sessions={sessions} />)
          : projects.map((p) => <ProjectGroup key={p.id} project={p} sessions={listed(sessions, p)} all={sessions} />)}
      </div>
    </nav>
  );
}
