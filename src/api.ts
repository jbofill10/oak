import { invoke } from '@tauri-apps/api/core';
import type {
  AppState,
  BrainSettings,
  ScratchFile,
  BrainView,
  Client,
  DaemonStatus,
  DiffResult,
  HarnessInfo,
  Host,
  Listing,
  McpAction,
  McpServers,
  Project,
  QueueAction,
  RepoInfo,
  Session,
  SessionGit,
  SessionHits,
  Settings,
  Status,
} from './types';

export interface NewSession {
  project_id: string;
  client_id?: string;
  title?: string;
  /**
   * A new worktree on a branch named here. Left out, a session in a git
   * project still gets one: the model names its branch from the first prompt.
   */
  worktree?: { branch?: string; base?: string };
  existing_worktree?: string;
  /** A discovery session: it works in the repository directory itself, with no worktree. */
  discovery?: boolean;
  /** A one-shot session: on a new worktree, its first prompt sent as a `/goal`. */
  oneshot?: boolean;
  model?: string;
  permission_mode?: string;
  effort?: string;
}

export interface Loaded {
  log: string;
  status: Status;
  info: HarnessInfo | null;
}

/**
 * Run a command on the daemon that keeps what it is about: this app itself, or
 * the daemon of a host, which the app reaches over ssh.
 */
function call<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
  return invoke<T>('call', { cmd, args });
}

/** A command that answers with the bytes of a file. */
function callBytes(cmd: string, args: Record<string, unknown>): Promise<ArrayBuffer> {
  return invoke<ArrayBuffer>('call_bytes', { cmd, args });
}

export const api = {
  getState: () => call<AppState>('get_state'),

  /** A directory on this machine, or on the host `hostId` names. */
  addProject: (path: string, hostId?: string) => call<Project>('add_project', { path, hostId: hostId ?? null }),
  removeProject: (id: string) => call<void>('remove_project', { id }),
  renameProject: (id: string, name: string) => call<void>('rename_project', { id, name }),
  repoInfo: (projectId: string) => call<RepoInfo>('repo_info', { projectId }),

  createSession: (req: NewSession) => call<Session>('create_session', { req }),
  renameSession: (id: string, title: string) => call<void>('rename_session', { id, title }),
  reorderSessions: (projectId: string, ids: string[]) => call<void>('reorder_sessions', { projectId, ids }),
  deleteSession: (id: string, removeWorktree: boolean) => call<void>('delete_session', { id, removeWorktree }),
  /** Open another conversation in a session. It works where the session works. */
  createTab: (id: string, clientId?: string) => call<Session>('create_tab', { id, clientId }),
  renameTab: (id: string, title: string) => call<void>('rename_tab', { id, title }),
  /** Put one tab away, keeping everything. Its session stays in use. */
  archiveTab: (id: string) => call<void>('archive_tab', { id }),
  unarchiveTab: (id: string) => call<void>('unarchive_tab', { id }),
  /** Delete one tab with its conversation. Resolves to the id its session goes by afterwards. */
  deleteTab: (id: string) => call<string>('delete_tab', { id }),
  archiveSession: (id: string) => call<void>('archive_session', { id }),
  unarchiveSession: (id: string) => call<void>('unarchive_session', { id }),
  /** The bytes of one stored version of an artifact. */
  artifactRead: (id: string, file: string) => callBytes('artifact_read', { id, file }),
  /** Open Oak's copy in the system's program for it, or show it in the file manager. */
  artifactOpen: (id: string, file: string, reveal = false) => invoke<void>('open_file', { kind: 'artifact', id, file, reveal }),
  /** The session's scratch files that exist right now. */
  scratchFiles: (id: string) => call<ScratchFile[]>('scratch_files', { id }),
  /** What a scratch file holds now. */
  scratchRead: (id: string, path: string) => callBytes('scratch_read', { id, path }),
  scratchOpen: (id: string, path: string, reveal = false) => invoke<void>('open_file', { kind: 'scratch', id, file: path, reveal }),
  loadSession: (id: string) => call<Loaded>('load_session', { id }),
  /** Sum up one stretch of a conversation (experimental). The summary arrives as a log event. */
  summarize: (id: string, stretch: string, turn: number, digest: string, messages: number[]) =>
    call<void>('summarize', { id, stretch, turn, digest, messages }),
  /**
   * Bring a turn's checklist up to date (experimental): `digest` holds the list so far and what
   * happened since, `final` says the turn is over. The list arrives as a log event.
   */
  checklist: (id: string, turn: number, digest: string, final: boolean) => call<void>('checklist', { id, turn, digest, final }),
  startSession: (id: string) => call<void>('start_session', { id }),
  stopSession: (id: string) => call<void>('stop_session', { id }),

  send: (id: string, text: string) => call<void>('send_message', { id, text }),
  interrupt: (id: string) => call<void>('interrupt', { id }),
  /** Queue a message, or change what is queued. */
  queue: (id: string, action: QueueAction) => call<void>('queue', { id, action }),
  respondPermission: (id: string, requestId: string, decision: unknown) =>
    call<void>('respond_permission', { id, requestId, decision }),
  /** Whether the user trusts the folder the conversation works in, which its harness held part of the setup back for. */
  answerTrust: (id: string, trusted: boolean) => call<void>('answer_trust', { id, trusted }),
  /** How the conversation's MCP servers stand, after doing `action` to one of them. Starts a harness that sleeps. */
  mcp: (id: string, action: McpAction) => call<McpServers>('mcp', { id, action }),
  setModel: (id: string, model: string) => call<void>('set_model', { id, model }),
  setPermissionMode: (id: string, mode: string) => call<void>('set_permission_mode', { id, mode }),
  setEffort: (id: string, effort: string) => call<void>('set_effort', { id, effort }),

  saveSettings: (settings: Settings) => call<Settings>('save_settings', { settings }),

  /** `own` keeps only the files the conversation's own turns changed. */
  diff: (id: string, from: string, to: string, cameIn = false, own = false) =>
    call<DiffResult>('diff', { id, from, to, cameIn, own }),
  gitStatus: (id: string) => call<{ is_git: boolean; branch: string | null; dirty: number }>('git_status', { id }),
  /** Sessions in a repository, by id; the rest are left out. `fresh` skips the forge's recent answers. */
  sessionGit: (ids: string[], fresh = false) => call<Record<string, SessionGit>>('session_git', { ids, fresh }),
  fileAt: (id: string, rev: string, path: string) => call<string | null>('file_at', { id, rev, path }),

  search: (query: string) => call<SessionHits[]>('search', { query }),

  brainView: (projectId: string) => call<BrainView>('brain_view', { projectId }),
  brainVerdict: (projectId: string, id: string, approve: boolean, note?: string) =>
    call<void>('brain_verdict', { projectId, id, approve, note }),
  brainAmend: (projectId: string, id: string, patch: Record<string, unknown>) =>
    call<void>('brain_amend', { projectId, id, patch }),
  brainRetract: (projectId: string, id: string, reason?: string) =>
    call<void>('brain_retract', { projectId, id, reason }),
  /** Ask the proposing agent to reword an entry. Resolves to the session that was asked. */
  brainRevise: (projectId: string, id: string, note: string) => call<string>('brain_revise', { projectId, id, note }),
  /** Take an entry up with the agent that proposed it. Resolves to the session that was asked. */
  brainTakeUp: (projectId: string, id: string, note: string) => call<string>('brain_take_up', { projectId, id, note }),
  brainPolicy: (projectId: string, cls: string, auto: boolean) => call<void>('brain_policy', { projectId, class: cls, auto }),
  brainSettings: (projectId: string, settings: BrainSettings) => call<void>('brain_settings', { projectId, settings }),
  brainSubjectSave: (projectId: string, name: string, fields: Record<string, unknown>) =>
    call<void>('brain_subject_save', { projectId, name, fields }),
  brainSubjectRemove: (projectId: string, name: string) => call<void>('brain_subject_remove', { projectId, name }),
  brainDismiss: (projectId: string, id: string) => call<void>('brain_dismiss', { projectId, id }),

  saveClient: (client: Client) => call<Client>('save_client', { client }),
  deleteClient: (id: string) => call<void>('delete_client', { id }),
  /** Make a client the one new sessions on its machine start on. */
  setDefaultClient: (id: string) => call<void>('set_default_client', { id }),
  discover: () => call<Client[]>('discover'),
  /** Add a host (no id) or change one. Oak connects first and adds a client per harness it finds there. */
  saveHost: (host: { id?: string; name: string; destination: string }) =>
    call<Host>('save_host', { id: host.id ?? null, name: host.name, destination: host.destination }),
  removeHost: (id: string) => call<void>('remove_host', { id }),
  /** The folders in a directory on this machine, or on the host `hostId` names. No path is the home directory. */
  listDir: (hostId: string | null, path?: string) => call<Listing>('list_dir', { hostId, path: path ?? null }),

  /** How the app stands with the daemon of each host. Asked of this app, not of a daemon. */
  daemonStatus: () => invoke<DaemonStatus>('daemon_status'),
  /**
   * Give a host its own daemon and hand it the host's sessions, so that they carry on while this
   * computer is off. Where Oak does this by itself, this asks for it now.
   */
  daemonAdopt: (host: string) => invoke<void>('daemon_adopt', { host }),
  /** Install this app's daemon on a host that has one, and restart it there. */
  daemonUpdate: (host: string) => invoke<void>('daemon_update', { host }),
};
