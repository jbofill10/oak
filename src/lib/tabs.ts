// A session holds one or more conversations, its tabs. Each is a session
// record of its own; a tab points at its session with `tab_of`.

import type { Client, FirstPrompt, Project, RepoInfo, Session, Status } from '../types';

/** The session a conversation belongs to: itself, or the one it is a tab of. */
export function rootId(session: Session): string {
  return session.tab_of ?? session.id;
}

/** The session with this id, whether it is one or a tab of one. */
export function rootOf(sessions: Session[], id: string | null | undefined): Session | undefined {
  const found = id ? sessions.find((s) => s.id === id) : undefined;
  return found?.tab_of ? (sessions.find((s) => s.id === found.tab_of) ?? found) : found;
}

/** A session's conversations in tab order: its own first, then its tabs as they were added. `id` may be any of them. */
export function tabsOf(sessions: Session[], id: string): Session[] {
  const root = rootOf(sessions, id)?.id ?? id;
  return sessions.filter((s) => rootId(s) === root).sort((a, b) => Number(!!a.tab_of) - Number(!!b.tab_of) || a.created_at - b.created_at);
}

/**
 * The tabs of a session that are in use, which is what its strip shows. A tab
 * put away by itself waits behind the archive button at the end of the strip.
 */
export function openTabs(sessions: Session[], id: string): Session[] {
  return tabsOf(sessions, id).filter((t) => !t.tab_archived_at);
}

/** Sessions as the sidebar lists them, without their tabs. */
export function sessionsOnly(sessions: Session[]): Session[] {
  return sessions.filter((s) => !s.tab_of);
}

/**
 * A project's sessions as the sidebar lists them: the ones in use, in the
 * order the user dragged them into. Those not in that order (new ones, and all
 * of them before any drag) come first, the most recently worked in first.
 */
export function listed(sessions: Session[], project: Pick<Project, 'id' | 'session_order'>): Session[] {
  const used = new Map<string, number>();
  for (const s of sessions) used.set(rootId(s), Math.max(used.get(rootId(s)) ?? 0, s.updated_at));
  const place = new Map((project.session_order ?? []).map((id, i) => [id, i]));
  return sessionsOnly(sessions)
    .filter((s) => s.project_id === project.id && !s.archived_at)
    .sort((a, b) => (place.get(a.id) ?? -1) - (place.get(b.id) ?? -1) || (used.get(b.id) ?? 0) - (used.get(a.id) ?? 0));
}

/**
 * Worktrees of a repository that a new session could work in: not the main
 * checkout, and not one a session already has. More agents on a session's
 * worktree are tabs of that session.
 */
export function freeWorktrees(repo: RepoInfo | null | undefined, sessions: Session[]): RepoInfo['worktrees'] {
  const taken = new Set(sessions.map((s) => s.worktree?.path));
  return (repo?.worktrees ?? []).filter((w) => !w.main && !taken.has(w.path));
}

/** What a tab is called: its name once it has one, else the client it runs on. */
export function tabLabel(tab: Session, clients: Client[]): string {
  return tab.tab_title ?? clients.find((c) => c.id === tab.client_id)?.name ?? 'New tab';
}

/** A first prompt and the conversation it was sent in. */
export interface Started {
  tab: Session;
  prompt: FirstPrompt;
  /** The prompt as the user wrote it. */
  text: string;
}

/**
 * What a conversation started from. A one-shot's description went out behind
 * a `/goal` the user never typed, so it is shown without it.
 */
export function tabStarted(tab: Session): Started | null {
  const prompt = tab.first_prompt;
  if (!prompt) return null;
  return { tab, prompt, text: tab.oneshot && !tab.tab_of ? prompt.text.replace(/^\/goal\s+/, '') : prompt.text };
}

/** The prompt a session's work started from: the earliest of its conversations' first prompts. */
export function startedFrom(tabs: Session[]): Started | null {
  let first: Session | undefined;
  for (const tab of tabs) {
    if (tab.first_prompt && (!first?.first_prompt || tab.first_prompt.ts < first.first_prompt.ts)) first = tab;
  }
  return first ? tabStarted(first) : null;
}

/** A first prompt as a line of a tooltip, which has room for its start. */
export function startedHint(started: Started | null, max = 400): string | undefined {
  if (!started) return undefined;
  const text = started.text.length > max ? `${started.text.slice(0, max).trimEnd()}…` : started.text;
  return `Started from: ${text}`;
}

const URGENCY = { awaiting: 3, running: 2, idle: 1, offline: 0 };

function urgency(status: Status): number {
  // Background tasks between turns are work, as the status dot shows them.
  return status.state === 'idle' && status.background > 0 ? URGENCY.running : URGENCY[status.state];
}

/** One status for a session with several tabs: that of the tab that most needs the user. */
export function groupStatus(statuses: (Status | undefined)[]): Status | undefined {
  let top: Status | undefined;
  for (const status of statuses) {
    if (status && (!top || urgency(status) > urgency(top))) top = status;
  }
  return top;
}

/** When a session was last worked in, in any of its tabs. */
export function lastUsed(tabs: Session[]): number {
  return Math.max(0, ...tabs.map((t) => t.updated_at));
}
