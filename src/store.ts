import { useMemo } from 'react';
import { create } from 'zustand';
import { listen } from '@tauri-apps/api/event';
import { api, type NewSession } from './api';
import { clientsFor } from './lib/hosts';
import { freeWorktrees, listed, openTabs, rootOf, tabLabel, tabsOf } from './lib/tabs';
import { goalPrompt } from './lib/oneshot';
import { sameRef, type CodeRef } from './lib/refs';
import { apply, emptyView, joined, settle } from './reducer';
import type { AppState, BrainView, DaemonStatus, Envelope, HarnessInfo, ScratchFile, Session, SessionGit, Settings, Status, Usage, View } from './types';

/** What the artifacts panel has open: an artifact at a version, or a scratch file. */
export type Shown = { id: string; version?: number } | { path: string };

/** Which changes the diff panel shows for a session. */
export type Scope =
  | { mode: 'turn'; turn: number | 'latest' }
  | { mode: 'session' }
  | { mode: 'uncommitted' };

/** The three regions of the window the keyboard can be in. */
export type Pane = 'sidebar' | 'chat' | 'changes';

/** What the right side of the window can show. They share the place, one at a time. */
export type Panel = 'artifacts' | 'brain' | 'changes';

/**
 * How a conversation is shown: as it was, summed up (experimental), as a trace
 * of what the agent did, or by the subagents it started.
 */
export type Lens = 'chat' | 'summary' | 'trace' | 'agents';

/** The panel on screen, given which ones are switched on. */
export function panelOf(s: { artifactsOpen: boolean; brainOpen: boolean; changesOpen: boolean }): Panel | null {
  return s.artifactsOpen ? 'artifacts' : s.brainOpen ? 'brain' : s.changesOpen ? 'changes' : null;
}

/**
 * The prefs that put one panel on the right side, or none. Only one is ever
 * switched on, so closing a panel empties the right side rather than showing
 * one that was left open beneath it.
 */
export function onlyPanel(panel: Panel | null) {
  return { artifactsOpen: panel === 'artifacts', brainOpen: panel === 'brain', changesOpen: panel === 'changes' };
}

/**
 * Whether the diff view is up: the changes panel across the whole window,
 * with only the composer left of the conversation, under it.
 */
export function diffPaged(s: { diffPage: boolean; activeId: string | null; artifactsOpen: boolean; brainOpen: boolean; changesOpen: boolean }): boolean {
  return s.diffPage && !!s.activeId && panelOf(s) === 'changes';
}

/** Whether the sidebar is on screen. With no conversation up it is, hidden or not: it is the way to one. */
export function sidebarShown(s: { sidebarOpen: boolean; activeId: string | null }): boolean {
  return s.sidebarOpen || !s.activeId;
}

/** What a find, in the conversation or in the changes panel, is looking for and where it stands. */
export interface Find {
  /** The session being searched; a find does not follow you to another one. */
  sessionId: string | null;
  query: string;
  terms: string[];
  count: number;
  /** The match the view is on, or -1. */
  index: number;
  /** Moves when the find box should take the cursor. */
  focus: number;
}

/**
 * A message to scroll to once its session is on screen: the tool call when
 * there is one and it is on screen, else the message on log line `seq`.
 */
export interface Jump {
  sessionId: string;
  seq: number;
  tool: string | null;
  terms: string[];
  nonce: number;
}

export type Dialog =
  /** `discovery` opens the form on a discovery session. */
  | { type: 'new-session'; projectId: string; discovery?: boolean }
  /** The one-shot form: a model and a description, and the session is off. */
  | { type: 'oneshot'; projectId: string }
  | { type: 'settings'; tab?: 'general' | 'sessions' | 'clients' | 'hosts' }
  /** `hostId` null is this machine; left out, the form asks which machine. */
  | { type: 'add-project'; hostId?: string | null }
  /** `commands` opens it on the list of commands instead of the sessions. */
  | { type: 'search'; commands?: boolean }
  | { type: 'keys' }
  /** The MCP servers of a conversation: how each stands, and what can be done about it. */
  | { type: 'mcp'; sessionId: string }
  | {
      type: 'confirm';
      title: string;
      body: string;
      action: string;
      danger?: boolean;
      onConfirm: () => void | Promise<void>;
    }
  | null;

export type Theme = 'system' | 'light' | 'dark';

/** How much of each turn a trace lays out: its header, what was said, or what was done as well. */
export type TraceDepth = 'turns' | 'outline' | 'full';

/** Which key sends a prompt: Enter, or Ctrl/Cmd+Enter with Enter starting a new line. */
export type SendKey = 'enter' | 'mod-enter';

interface Prefs {
  theme: Theme;
  sendKey: SendKey;
  /**
   * Experimental: the keys that stand in for the mouse. Hints label every
   * control to press it by typing, a list runs commands by name, and Tab stays
   * inside a dialog. Off, none of them is there.
   */
  mouseless: boolean;
  /** The conversation on screen: a session, or one of its tabs. */
  activeId: string | null;
  /** When each conversation was last on screen. A session opens on the tab seen last. */
  tabSeen: Record<string, number>;
  /** Off, the sidebar is put away while a conversation is up; see `sidebarShown`. */
  sidebarOpen: boolean;
  /** At most one of the three panels is on; see `onlyPanel`. */
  changesOpen: boolean;
  brainOpen: boolean;
  artifactsOpen: boolean;
  changesWidth: number;
  diffStyle: 'unified' | 'split';
  /** The same for the diff view, which has the width for two columns. */
  pageDiffStyle: 'unified' | 'split';
  /** Whether the diff view shows its column of files. */
  filesOpen: boolean;
  /** How wide that column was dragged to. Null until it is, when it goes by the window's width. */
  filesWidth: number | null;
  traceDepth: TraceDepth;
  collapsed: Record<string, boolean>;
}

const PREFS_KEY = 'oak.prefs';

function loadPrefs(): Prefs {
  const base: Prefs = {
    theme: 'system',
    sendKey: 'enter',
    mouseless: false,
    activeId: null,
    tabSeen: {},
    sidebarOpen: true,
    changesOpen: true,
    brainOpen: false,
    artifactsOpen: false,
    changesWidth: 560,
    diffStyle: 'unified',
    pageDiffStyle: 'split',
    filesOpen: true,
    filesWidth: null,
    traceDepth: 'full',
    collapsed: {},
  };
  try {
    return { ...base, ...JSON.parse(localStorage.getItem(PREFS_KEY) ?? '{}') };
  } catch {
    return base;
  }
}

interface Store extends Prefs {
  /** The theme actually in effect once "system" is resolved. */
  appearance: 'light' | 'dark';
  app: AppState | null;
  /** How the app stands with the daemon of each host that keeps its own sessions. */
  daemon: DaemonStatus | null;
  statuses: Record<string, Status>;
  /** Where each session's branch stands, by session id; tabs go by their session's. */
  gits: Record<string, SessionGit>;
  views: Record<string, View>;
  infos: Record<string, HarnessInfo>;
  /** What each client's account has used of its plan, by client id. */
  usages: Record<string, Usage>;
  drafts: Record<string, string>;
  /** Lines picked in a diff to go with each conversation's next prompt. */
  refs: Record<string, CodeRef[]>;
  scopes: Record<string, Scope>;
  /** The changes panel is across the whole window; see `diffPaged`. It ends with the panel. */
  diffPage: boolean;
  /** Project brains by project id, loaded when their panel first opens. */
  brains: Record<string, BrainView>;
  /** How each session's conversation is shown. Unset is the conversation itself. */
  lens: Record<string, Lens>;
  /** The subagent each session's Subagents tab has open, by the tool call that started it. Unset shows the list. */
  agentShown: Record<string, string | undefined>;
  /** Summaries asked for, by `<session id>|<stretch>`. Each is asked once; a failed one waits for a retry. */
  asking: Record<string, 'queued' | 'asking' | 'failed' | 'done'>;
  /** File to scroll to in the diff panel. */
  focusFile: { sessionId: string; path: string; nonce: number } | null;
  /** What each session's artifacts panel has open. Unset shows the list. */
  shown: Record<string, Shown | undefined>;
  /** Each session's scratch files as they were on disk when last asked. */
  scratch: Record<string, ScratchFile[]>;
  dialog: Dialog;
  toast: string | null;
  /** The pane keys act on. */
  pane: Pane;
  /** True while the cursor is in a text field, where plain keys are text. */
  insert: boolean;
  /** True while the hints are up, when every key is theirs. */
  hinting: boolean;
  /** Whether the composer takes the cursor when a session comes on screen. */
  compose: boolean;
  /** The queued message the keyboard is on, while it is in the queue above the composer. */
  queueAt: string | null;
  /** Session whose title is being edited in the sidebar. */
  renaming: string | null;
  /** The find in the conversation. */
  find: Find | null;
  /** The find in the changes panel, over the diff it is showing. */
  changesFind: Find | null;
  jump: Jump | null;

  init: () => Promise<void>;
  refresh: () => Promise<void>;
  /** Ask the app again how it stands with the hosts' daemons. */
  loadDaemon: () => Promise<void>;
  /** Read every open conversation again from the daemon, after missing what it said. */
  resync: () => Promise<void>;
  /** Look again at these sessions' branches. `fresh` asks the forge again too. */
  loadGit: (ids: string[], fresh?: boolean) => Promise<void>;
  /** Put one conversation on screen: a session's own, or one of its tabs. */
  open: (id: string | null, compose?: boolean) => Promise<void>;
  /** Put a session on screen, on the tab that was up when it was last looked at. */
  openSession: (id: string, compose?: boolean) => Promise<void>;
  loadBrain: (projectId: string) => Promise<void>;
  createSession: (req: NewSession) => Promise<Session | null>;
  /** Start a session in a project, asking where and with what when there is a choice. */
  newSession: (projectId: string) => void;
  /**
   * Start a discovery session in a project: one that works in the repository
   * directory itself, with no worktree. Asks only which client, when there is a choice.
   */
  newDiscovery: (projectId: string) => void;
  /** Open the one-shot form for a project, where one can be made. */
  newOneShot: (projectId: string) => void;
  /**
   * Start a one-shot session: a new worktree, the model given, and the
   * description sent straight away as a `/goal`.
   */
  oneShot: (req: { projectId: string; clientId: string; model?: string; prompt: string }) => Promise<Session | null>;
  /** Open another conversation in a session, on the client given or the session's own. */
  newTab: (sessionId: string, clientId?: string) => Promise<Session | null>;
  /**
   * Close a tab: archive it, which keeps everything and takes it out of the
   * strip. A tab that was never used is deleted instead.
   */
  closeTab: (id: string) => void;
  /** Delete a tab with its conversation, after asking. */
  deleteTab: (id: string) => void;
  /** Delete a session with all its tabs, after asking and saying what goes with it. */
  deleteSession: (session: Session) => Promise<void>;
  /** Before a tab leaves the strip: if it is the one on screen, another of the session takes its place. */
  leaveTab: (id: string) => Promise<void>;
  send: (id: string, text: string) => Promise<void>;
  /** Queue a message for when the running turn ends. */
  enqueue: (id: string, text: string) => Promise<void>;
  setDraft: (id: string, text: string) => void;
  /** Add lines picked in a diff to what goes with a conversation's next prompt. */
  addRef: (id: string, ref: CodeRef) => void;
  /** Replace those references: with fewer when one is taken off, with none once they are sent. */
  setRefs: (id: string, refs: CodeRef[]) => void;
  /** Put the changes across the whole window, or back beside the conversation. */
  showDiffPage: (on: boolean) => void;
  setScope: (id: string, scope: Scope, file?: string) => void;
  /** Show or hide one of the panels that share the right side of the window. */
  togglePanel: (panel: Panel) => void;
  /** Open the artifacts panel on one artifact or scratch file, or on the list. */
  showArtifact: (sessionId: string, what?: Shown) => void;
  /** Open the Subagents tab on one subagent, by the tool call that started it, or on the list. */
  showAgent: (sessionId: string, toolId?: string) => void;
  /** Ask the disk which of a session's scratch files exist. */
  loadScratch: (sessionId: string) => Promise<void>;
  setPrefs: (patch: Partial<Prefs>) => void;
  saveSettings: (patch: Partial<Settings>) => void;
  toggleProject: (id: string) => void;
  /** Put a session away. If it is the one on screen, the next one in its project takes its place. */
  archive: (id: string) => Promise<void>;
  /** Keep a project's sessions in the order they were dragged into, by session id. */
  reorderSessions: (projectId: string, ids: string[]) => void;
  setDialog: (dialog: Dialog) => void;
  fail: (error: unknown) => void;
}

const pendingLoads = new Map<string, Envelope[]>();
const queue: Envelope[] = [];
let scheduled = false;

function flush() {
  scheduled = false;
  const batch = queue.splice(0);
  const views = useStore.getState().views;
  const touched: Record<string, View> = {};
  for (const e of batch) {
    let v = touched[e.session_id];
    if (!v) {
      const current = views[e.session_id];
      if (!current) continue;
      v = touched[e.session_id] = { ...current };
    }
    try {
      apply(v, e);
    } catch (err) {
      console.error('reducer failed', err, e);
    }
  }
  if (Object.keys(touched).length) useStore.setState((s) => ({ views: { ...s.views, ...touched } }));
}

function enqueue(e: Envelope) {
  const loading = pendingLoads.get(e.session_id);
  if (loading) {
    // Ephemeral events are dropped while loading; the log replay covers the rest.
    if (e.seq > 0) loading.push(e);
    return;
  }
  queue.push(e);
  if (!scheduled) {
    scheduled = true;
    setTimeout(flush, 16);
  }
}

let refreshTimer: ReturnType<typeof setTimeout> | undefined;
let initialised = false;

export const useStore = create<Store>((set, get) => ({
  ...loadPrefs(),
  appearance: 'dark',
  app: null,
  daemon: null,
  statuses: {},
  gits: {},
  views: {},
  infos: {},
  usages: {},
  drafts: {},
  refs: {},
  scopes: {},
  diffPage: false,
  brains: {},
  lens: {},
  agentShown: {},
  asking: {},
  focusFile: null,
  shown: {},
  scratch: {},
  dialog: null,
  toast: null,
  pane: 'chat',
  insert: false,
  hinting: false,
  compose: true,
  queueAt: null,
  renaming: null,
  find: null,
  changesFind: null,
  jump: null,

  init: async () => {
    if (initialised) return;
    initialised = true;
    await listen<Envelope>('oak:event', (e) => enqueue(e.payload));
    await listen<Status>('oak:status', (e) => {
      const before = get().statuses[e.payload.session_id];
      set((s) => ({ statuses: { ...s.statuses, [e.payload.session_id]: e.payload } }));
      // A turn that ended may have committed, pushed, or opened or merged a pull request.
      const busy = (st: Status | undefined) => st?.state === 'running' || st?.state === 'awaiting';
      if (busy(before) && !busy(e.payload)) {
        const root = rootOf(get().app?.sessions ?? [], e.payload.session_id);
        if (root) void get().loadGit([root.id], true);
      }
    });
    await listen<{ client_id: string; info: HarnessInfo }>('oak:info', (e) =>
      set((s) => ({ infos: { ...s.infos, [e.payload.client_id]: e.payload.info } })),
    );
    await listen<{ client_id: string; usage: Usage }>('oak:usage', (e) =>
      set((s) => ({ usages: { ...s.usages, [e.payload.client_id]: e.payload.usage } })),
    );
    // The macOS app menu's Settings (Cmd+,).
    await listen<string>('oak:menu', (e) => {
      if (e.payload === 'settings') set({ dialog: { type: 'settings' } });
    });
    await listen<string>('oak:brain', (e) => {
      // Only brains someone has looked at are kept; the rest load on demand.
      if (get().brains[e.payload]) void get().loadBrain(e.payload);
    });
    await listen('oak:state', () => {
      clearTimeout(refreshTimer);
      refreshTimer = setTimeout(() => void get().refresh(), 40);
    });
    await listen('oak:daemon', () => void get().loadDaemon());
    await listen('oak:resync', () => void get().resync());
    await get().loadDaemon();
    await get().refresh();
    const { activeId, app } = get();
    const exists = activeId && app?.sessions.some((s) => s.id === activeId);
    await get().open(exists ? activeId : null);
  },

  refresh: async () => {
    try {
      const app = await api.getState();
      set((s) => ({
        app,
        statuses: { ...app.statuses, ...s.statuses },
        infos: { ...app.client_info, ...s.infos },
        usages: { ...app.client_usage, ...s.usages },
      }));
      // Conversations that are gone leave nothing to come back to.
      const seen = Object.entries(get().tabSeen);
      const kept = seen.filter(([id]) => app.sessions.some((s) => s.id === id));
      if (kept.length < seen.length) get().setPrefs({ tabSeen: Object.fromEntries(kept) });
    } catch (e) {
      get().fail(e);
    }
  },

  loadDaemon: async () => {
    try {
      const before = get().daemon;
      const daemon = await api.daemonStatus();
      set({ daemon });
      // A host that was being given its own daemon has it now.
      const given = before?.busy && !daemon.busy && !before.hosts[before.busy.host] && daemon.hosts[before.busy.host] ? before.busy.host : null;
      const name = given && get().app?.hosts.find((h) => h.id === given)?.name;
      if (name) set({ toast: `${name} now keeps its own sessions: they carry on while Oak is closed.` });
    } catch (e) {
      get().fail(e);
    }
  },

  resync: async () => {
    // What was read before may have missed events: start over from the logs.
    set({ views: {}, statuses: {} });
    await get().refresh();
    const { activeId, app } = get();
    if (activeId && app?.sessions.some((s) => s.id === activeId)) await get().open(activeId, false);
  },

  loadGit: async (ids, fresh = false) => {
    if (!ids.length) return;
    try {
      const found = await api.sessionGit(ids, fresh);
      set((s) => {
        const gits = { ...s.gits };
        for (const id of ids) {
          if (found[id]) gits[id] = found[id];
          else delete gits[id];
        }
        return { gits };
      });
    } catch {
      // A session gone in the meantime, or a host out of reach: try again next time.
    }
  },

  open: async (id, compose = true) => {
    set({ compose });
    get().setPrefs(id ? { activeId: id, tabSeen: { ...get().tabSeen, [id]: Date.now() } } : { activeId: id });
    if (!id || get().views[id] || pendingLoads.has(id)) return;
    pendingLoads.set(id, []);
    try {
      const res = await api.loadSession(id);
      const v = emptyView();
      for (const line of res.log.split('\n')) {
        if (!line) continue;
        try {
          apply(v, JSON.parse(line));
        } catch (err) {
          console.error('bad log line', err);
        }
      }
      for (const e of pendingLoads.get(id) ?? []) apply(v, e);
      if (!res.status.process) settle(v);
      // What the model was writing just now is in the log only as started.
      else joined(v);
      set((s) => ({
        views: { ...s.views, [id]: v },
        statuses: { ...s.statuses, [id]: res.status },
      }));
    } catch (e) {
      get().fail(e);
    } finally {
      pendingLoads.delete(id);
    }
  },

  openSession: (id, compose) => {
    const { app, tabSeen } = get();
    // Of the tabs in its strip. One that was put away is opened from the strip's archive.
    const tabs = openTabs(app?.sessions ?? [], id);
    const last = tabs.reduce<Session | undefined>((a, b) => (a && (tabSeen[a.id] ?? 0) >= (tabSeen[b.id] ?? 0) ? a : b), undefined);
    return get().open(last?.id ?? id, compose);
  },

  loadBrain: async (projectId) => {
    try {
      const brain = await api.brainView(projectId);
      set((s) => ({ brains: { ...s.brains, [projectId]: brain } }));
    } catch (e) {
      get().fail(e);
    }
  },

  createSession: async (req) => {
    try {
      const session = await api.createSession(req);
      await get().refresh();
      await get().open(session.id);
      // Start the harness right away so slash commands and models are ready.
      // A session waiting on its worktree starts with its first prompt instead.
      if (!session.worktree_pending) api.startSession(session.id).catch(get().fail);
      return session;
    } catch (e) {
      get().fail(e);
      return null;
    }
  },

  newSession: (projectId) => {
    const { app } = get();
    const project = app?.projects.find((p) => p.id === projectId);
    if (!project) return;
    const ask = () => set({ dialog: { type: 'new-session', projectId } });
    const start = () => void get().createSession({ project_id: projectId });
    // The form is for choices. With one client the only one left is a worktree
    // that already exists, in a repository that has one no session is using.
    // A project on a host runs on that host's clients only; with none there
    // the form says so. Here, the backend says there is no client.
    const clients = clientsFor(app, projectId).length;
    if (clients > 1 || (clients === 0 && project.host_id)) ask();
    else if (!project.is_git || project.home) start();
    else api.repoInfo(projectId).then((repo) => (freeWorktrees(repo, get().app?.sessions ?? []).length ? ask() : start()), start);
  },

  newDiscovery: (projectId) => {
    const { app } = get();
    const project = app?.projects.find((p) => p.id === projectId);
    if (!project) return;
    // Every session works in place where there are no worktrees to give.
    if (!project.is_git || project.home) return get().newSession(projectId);
    const clients = clientsFor(app, projectId).length;
    if (clients > 1 || (clients === 0 && project.host_id)) set({ dialog: { type: 'new-session', projectId, discovery: true } });
    else void get().createSession({ project_id: projectId, discovery: true });
  },

  newOneShot: (projectId) => {
    const project = get().app?.projects.find((p) => p.id === projectId);
    // It always gets a worktree, so it is only offered where there are worktrees to give.
    if (!project || !project.is_git || project.home) return;
    set({ dialog: { type: 'oneshot', projectId } });
  },

  oneShot: async ({ projectId, clientId, model, prompt }) => {
    const text = goalPrompt(prompt);
    const session = await get().createSession({ project_id: projectId, client_id: clientId, model, oneshot: true });
    if (!session) return null;
    // Naming the branch takes a few seconds; the session is on screen meanwhile.
    // A prompt that did not go through waits in the composer to be sent again.
    get()
      .send(session.id, text)
      .catch(() => get().setDraft(session.id, text));
    return session;
  },

  newTab: async (sessionId, clientId) => {
    try {
      const tab = await api.createTab(sessionId, clientId);
      await get().refresh();
      await get().open(tab.id);
      // As with a new session: ready for slash commands, unless the worktree is still to come.
      if (!tab.worktree_pending) api.startSession(tab.id).catch(get().fail);
      return tab;
    } catch (e) {
      get().fail(e);
      return null;
    }
  },

  closeTab: (id) => {
    const { app, setDialog, statuses } = get();
    const tabs = openTabs(app?.sessions ?? [], id);
    const tab = tabs.find((t) => t.id === id);
    // A session keeps at least one tab in use; the whole of it is archived from the sidebar.
    if (!app || !tab || tabs.length < 2) return;
    const close = async () => {
      await get().leaveTab(id);
      // A tab that was never used holds nothing worth keeping.
      await (tab.turn_count ? api.archiveTab(id) : api.deleteTab(id)).catch(get().fail);
    };
    const state = statuses[id]?.state;
    // Nothing is lost by archiving, so it only asks when that would cut work short.
    if (state !== 'running' && state !== 'awaiting') return void close();
    setDialog({
      type: 'confirm',
      title: 'Archive tab?',
      body: `"${tabLabel(tab, app.clients)}" is still working. Archiving stops it mid-turn. The conversation is kept, and comes back when you unarchive the tab.`,
      action: 'Archive',
      onConfirm: close,
    });
  },

  deleteTab: (id) => {
    const { app, setDialog } = get();
    const tab = app?.sessions.find((s) => s.id === id);
    if (!app || !tab) return;
    setDialog({
      type: 'confirm',
      title: 'Delete tab?',
      body: `"${tabLabel(tab, app.clients)}" is deleted with its conversation and its saved artifacts. The session's other tabs and its files are not touched.`,
      action: 'Delete',
      danger: true,
      onConfirm: async () => {
        await get().leaveTab(id);
        await api.deleteTab(id).catch(get().fail);
      },
    });
  },

  deleteSession: async (session) => {
    const { setDialog, open, fail, app } = get();
    const managed = session.worktree?.managed;
    // Removing a worktree throws away whatever is not committed in it, so say so.
    const dirty = managed ? await api.gitStatus(session.id).then((s) => s.dirty, () => 0) : 0;
    const lost = dirty > 0 ? ` ${dirty} uncommitted ${dirty === 1 ? 'change' : 'changes'} in it will be lost.` : '';
    const tabs = tabsOf(app?.sessions ?? [], session.id);
    // Archived tabs go with it too, so they are counted.
    const talk = tabs.length > 1 ? `the conversations of its ${tabs.length} tabs` : 'its conversation';
    setDialog({
      type: 'confirm',
      title: 'Delete session?',
      body: managed
        ? `"${session.title}" is deleted with ${talk}, its saved artifacts and its worktree.${lost} The branch ${session.worktree?.branch} is kept.`
        : `"${session.title}" is deleted with ${talk} and its saved artifacts. Files in the project are not touched.`,
      action: 'Delete',
      danger: true,
      onConfirm: async () => {
        if (tabs.some((t) => t.id === get().activeId)) await open(null);
        await api.deleteSession(session.id, !!managed).catch(fail);
      },
    });
  },

  leaveTab: async (id) => {
    if (get().activeId !== id) return;
    const tabs = openTabs(get().app?.sessions ?? [], id);
    const at = tabs.findIndex((t) => t.id === id);
    // Its neighbour in the strip, or for a tab that was read from the archive, the tab last used.
    const next = at < 0 ? undefined : (tabs[at + 1] ?? tabs[at - 1]);
    if (next) await get().open(next.id, get().compose);
    else await get().openSession(id, get().compose);
  },

  send: async (id, text) => {
    try {
      await api.send(id, text);
    } catch (e) {
      get().fail(e);
      throw e;
    }
  },

  enqueue: async (id, text) => {
    try {
      await api.queue(id, { op: 'add', text });
    } catch (e) {
      get().fail(e);
      throw e;
    }
  },

  setDraft: (id, text) => set((s) => ({ drafts: { ...s.drafts, [id]: text } })),

  addRef: (id, ref) =>
    set((s) => {
      const have = s.refs[id] ?? [];
      // The same lines picked twice are one reference.
      return have.some((r) => sameRef(r, ref)) ? s : { refs: { ...s.refs, [id]: [...have, ref] } };
    }),

  setRefs: (id, refs) => set((s) => ({ refs: { ...s.refs, [id]: refs } })),

  showDiffPage: (on) => {
    if (on) get().setPrefs(onlyPanel('changes'));
    set({ diffPage: on });
  },

  setScope: (id, scope, file) =>
    set((s) => ({
      scopes: { ...s.scopes, [id]: scope },
      focusFile: file ? { sessionId: id, path: file, nonce: Date.now() } : s.focusFile,
    })),

  archive: async (id) => {
    const { activeId, app } = get();
    const sessions = app?.sessions ?? [];
    const session = rootOf(sessions, id);
    if (!session) return;
    if (rootOf(sessions, activeId)?.id === session.id) {
      const rows = listed(sessions, app?.projects.find((p) => p.id === session.project_id) ?? { id: session.project_id });
      const at = rows.findIndex((s) => s.id === session.id);
      const next = rows[at + 1] ?? rows[at - 1];
      if (next) await get().openSession(next.id, false);
      else await get().open(null, false);
    }
    await api.archiveSession(session.id).catch(get().fail);
  },

  reorderSessions: (projectId, ids) => {
    const app = get().app;
    if (!app) return;
    // Show the new order at once; the backend's copy follows through `oak:state`.
    set({ app: { ...app, projects: app.projects.map((p) => (p.id === projectId ? { ...p, session_order: ids } : p)) } });
    api.reorderSessions(projectId, ids).catch(get().fail);
  },

  togglePanel: (panel) => {
    get().setPrefs(onlyPanel(panelOf(get()) === panel ? null : panel));
  },

  showArtifact: (sessionId, what) => {
    set((s) => ({ shown: { ...s.shown, [sessionId]: what } }));
    get().setPrefs(onlyPanel('artifacts'));
  },

  showAgent: (sessionId, toolId) =>
    set((s) => ({ lens: { ...s.lens, [sessionId]: 'agents' }, agentShown: { ...s.agentShown, [sessionId]: toolId } })),

  loadScratch: async (sessionId) => {
    try {
      const files = await api.scratchFiles(sessionId);
      // Asked every few seconds while the panel is up; only a change is worth a redraw.
      if (JSON.stringify(files) !== JSON.stringify(get().scratch[sessionId])) {
        set((s) => ({ scratch: { ...s.scratch, [sessionId]: files } }));
      }
    } catch {
      /* the session went away */
    }
  },

  setPrefs: (patch) => {
    set(patch);
    // The diff view is the changes panel made large: it goes when the panel does.
    if (get().diffPage && panelOf(get()) !== 'changes') set({ diffPage: false });
    const { theme, sendKey, mouseless, activeId, tabSeen, sidebarOpen, changesOpen, brainOpen, artifactsOpen, changesWidth, diffStyle, pageDiffStyle, filesOpen, filesWidth, traceDepth, collapsed } =
      get();
    try {
      localStorage.setItem(
        PREFS_KEY,
        JSON.stringify({
          theme,
          sendKey,
          mouseless,
          activeId,
          tabSeen,
          sidebarOpen,
          changesOpen,
          brainOpen,
          artifactsOpen,
          changesWidth,
          diffStyle,
          pageDiffStyle,
          filesOpen,
          filesWidth,
          traceDepth,
          collapsed,
        }),
      );
    } catch {
      /* storage unavailable */
    }
  },

  saveSettings: (patch) => {
    const app = get().app;
    if (!app) return;
    const settings = { ...app.settings, ...patch };
    // Show the change at once; the backend's copy follows through `oak:state`.
    set({ app: { ...app, settings } });
    api.saveSettings(settings).catch(get().fail);
  },

  toggleProject: (id) => {
    const collapsed = { ...get().collapsed, [id]: !get().collapsed[id] };
    get().setPrefs({ collapsed });
  },

  setDialog: (dialog) => set({ dialog }),

  fail: (error) => {
    const toast = typeof error === 'string' ? error : ((error as Error)?.message ?? String(error));
    console.error(error);
    set({ toast });
    setTimeout(() => {
      if (get().toast === toast) set({ toast: null });
    }, 6000);
  },
}));

// A place in the conversation to go to (a search result, where an artifact was
// made) is under the diff view, so that makes way before the conversation looks for it.
useStore.subscribe((s, prev) => {
  if (s.jump && !prev.jump && s.diffPage) useStore.setState({ diffPage: false });
});

// ---- selectors -------------------------------------------------------------

export function useSession(id: string | null | undefined): Session | undefined {
  return useStore((s) => (id ? s.app?.sessions.find((x) => x.id === id) : undefined));
}

export function useStatus(id: string): Status | undefined {
  return useStore((s) => s.statuses[id]);
}

/** The conversations of the session `session` belongs to, in tab order. */
export function useTabs(session: Session | undefined): Session[] {
  const sessions = useStore((s) => s.app?.sessions);
  const id = session?.id;
  return useMemo(() => (sessions && id ? tabsOf(sessions, id) : []), [sessions, id]);
}

/** What the account behind a session has used of its plan. */
export function useUsage(session: Session | undefined): Usage | undefined {
  return useStore((s) => (session ? s.usages[session.client_id] : undefined));
}

export function useInfo(session: Session | undefined): HarnessInfo | undefined {
  return useStore((s) => (session ? s.infos[session.client_id] : undefined));
}

/** Which harness adapter a session runs on: "claude" or "codex". */
export function useKind(session: Session | undefined): string {
  return useStore((s) => s.app?.clients.find((c) => c.id === session?.client_id)?.kind ?? 'claude');
}

// All app state lives in this module, so swapping it in place would strand the
// interface on an empty store. Reload instead when it changes in development.
if (import.meta.hot) import.meta.hot.accept(() => window.location.reload());
