// ---- backend state -------------------------------------------------------

export interface Client {
  id: string;
  name: string;
  kind: string;
  command: string;
  args: string[];
  env: Record<string, string>;
  /** The host the harness is installed on. Null is this machine. */
  host_id?: string | null;
}

/** Another machine sessions run on, reached over SSH. */
export interface Host {
  id: string;
  name: string;
  /** What ssh connects to: a name from ~/.ssh/config, user@host, or ssh://user@host:port. */
  destination: string;
  /** The home directory there. */
  home: string;
  uid: number | null;
  created_at: number;
  /** The client new sessions on this host start on, as the user picked it. Unset is its first client. */
  default_client_id?: string | null;
}

/** A folder in a directory listing. */
export interface Folder {
  name: string;
  path: string;
  /** It holds a git repository of its own. */
  git: boolean;
}

/** The folders in one directory of a machine, for picking a project. */
export interface Listing {
  /** The directory, with links resolved. */
  path: string;
  parent: string | null;
  /** The machine's home directory. */
  home: string;
  folders: Folder[];
}

export interface Project {
  id: string;
  name: string;
  /** A directory on the project's machine. */
  path: string;
  home: boolean;
  created_at: number;
  /** The host the project is on. Null is this machine. */
  host_id?: string | null;
  /** The order the user dragged its sessions into, by session id. Absent until they do. */
  session_order?: string[];
  is_git: boolean;
  branch: string | null;
  exists: boolean;
  /** The project's host answered when last asked. Always true on this machine. */
  reachable: boolean;
}

export interface Worktree {
  path: string;
  branch: string;
  base: string | null;
  managed: boolean;
}

/** The prompt a conversation started from, kept on its record. */
export interface FirstPrompt {
  /** The prompt as it was sent. Of a very long one, only its start. */
  text: string;
  /** Its event in the conversation's log. */
  seq: number;
  ts: number;
  /** The prompt is longer than `text`; the conversation has all of it. */
  cut?: boolean;
}

export interface Session {
  id: string;
  project_id: string;
  client_id: string;
  title: string;
  title_auto: boolean;
  cwd: string;
  worktree: Worktree | null;
  /** Waiting for its worktree: created on a model-named branch at the first prompt. */
  worktree_pending: boolean;
  /** A discovery session: it works in its repository's directory itself and never gets a worktree. */
  discovery: boolean;
  /** A one-shot session: made with its first prompt, which went to the harness as a `/goal`. */
  oneshot?: boolean;
  harness_session_id: string | null;
  model: string | null;
  permission_mode: string | null;
  /** The effort Oak asks for; null leaves it to the harness. */
  effort: string | null;
  /** The effort the harness last reported. */
  effort_applied: string | null;
  created_at: number;
  updated_at: number;
  turn_count: number;
  last_snapshot: string | null;
  /** When it was put away. Its log, artifacts and worktree are kept, and a message brings it back. */
  archived_at: number | null;
  /**
   * The session this one is a tab of. A tab is a conversation of its own that
   * works where its session works; the title, the worktree and the archive
   * state are the session's and read the same on every tab.
   */
  tab_of: string | null;
  /** What it is called as a tab. Null until its first prompt names it. */
  tab_title: string | null;
  /**
   * When this tab was put away by itself, with its session still in use. It
   * is out of the strip, keeps everything, and comes back when it is
   * unarchived or sent a message.
   */
  tab_archived_at: number | null;
  /**
   * The first prompt of this conversation that asked for something. Each tab
   * has its own; the earliest of them is what the session's work started from.
   */
  first_prompt?: FirstPrompt | null;
}

export type RunState = 'offline' | 'idle' | 'running' | 'awaiting';

/** What a session waiting on the user asks of them. */
export type Ask = 'question' | 'plan' | 'permission';

/** The stage of the work an agent's tool calls say it is in. */
export type Doing = 'dev' | 'test' | 'review' | 'pr' | 'merge' | 'build';

export interface Status {
  session_id: string;
  process: boolean;
  state: RunState;
  turn: number | null;
  pending: string[];
  /** What the pending requests ask, the most pressing of them. */
  ask: Ask | null;
  background: number;
  /** What the latest turn was doing by its tool calls. Kept after it ends. */
  doing: Doing | null;
  /** How many messages wait in the queue. */
  queued: number;
  /** The queue is paused: nothing goes out when a turn ends. */
  held: boolean;
}

/** A pull request of a session's branch. */
export interface PullRequest {
  number: number;
  title: string;
  url: string;
  /** The commit it ends at. */
  head: string;
  state: 'open' | 'merged' | 'closed';
  draft: boolean;
  /** Null when the repository asks for no review. */
  review: 'approved' | 'changes' | 'required' | null;
  /** Its checks taken together; null without checks. */
  checks: 'pending' | 'passed' | 'failed' | null;
}

/** Where a session's branch stands against the branch it started from. Counts are of files. */
export interface SessionGit {
  branch: string | null;
  /** The commit checked out. */
  head: string | null;
  /** What changes are counted from, such as `origin/main`. Null counts only uncommitted ones. */
  base: string | null;
  added: number;
  modified: number;
  deleted: number;
  /** Files that differ from HEAD. */
  uncommitted: number;
  ahead: number;
  behind: number;
  upstream: string | null;
  unpushed: number;
  /** `host/owner/name` on its forge. */
  repo: string | null;
  /**
   * A checkout the session shares, as a discovery session works in: the counts
   * are of files its own turns changed that are not committed, and the branch's
   * commits and pull request are not its own, so they are left out.
   */
  shared: boolean;
  pr: PullRequest | null;
}

export interface SlashCommand {
  name: string;
  description?: string;
  argumentHint?: string;
  aliases?: string[];
  builtin?: boolean;
}

export interface ModelInfo {
  value: string;
  resolvedModel?: string;
  displayName?: string;
  description?: string;
  supportsEffort?: boolean;
  supportedEffortLevels?: string[];
}

export interface HarnessInfo {
  commands?: SlashCommand[];
  models?: ModelInfo[];
  account?: { email?: string; organization?: string; subscriptionType?: string };
  claude_code_version?: string;
}

/** One limit of an account's plan, and how much of it is used. */
export interface UsageWindow {
  /** "five_hour", "seven_day", "model:<name>" for one model's share of the week, or a period such as "1d". */
  key: string;
  /** The model the limit is for, when it is one model's. */
  model?: string;
  /** Percent used. Runs past 100 when the harness lets use go over. */
  used: number;
  /** When the limit starts over, in ms. */
  resets_at: number | null;
}

/**
 * What an account has been billed for its use in the running month: all of
 * its use when the organization pays by use, else what went past its plan.
 */
export interface Spend {
  /** The amount so far, in the currency's main unit. */
  used: number;
  /** The most the account may spend in the month. Null when no cap is set. */
  limit: number | null;
  /** ISO 4217 code. */
  currency: string;
}

/** What a client's account has used of its plan, as its harness last reported. */
export interface Usage {
  /** The plan as the harness names it ("max", "plus"). Null for an account billed by use. */
  plan: string | null;
  windows: UsageWindow[];
  /** Absent when the account is not billed for use, or the harness does not say. */
  spend?: Spend;
  /** When the harness last reported, in ms. */
  at: number;
}

/** What new sessions on one kind of harness start with. Null leaves it to the harness. */
export interface Defaults {
  model: string | null;
  permission_mode: string | null;
  effort: string | null;
  /** Effort per model, keyed by the model's `value`. Wins over `effort`. */
  model_effort: Record<string, string>;
}

export interface Settings {
  /** Keyed by harness kind: "claude", "codex". */
  defaults: Record<string, Defaults>;
  branch_prefix: string;
  auto_title: boolean;
  /** Days without a turn before a session is archived. 0 never archives. */
  archive_after_days: number;
  /** Experimental: offer a summary of each conversation, made apart from it by a small model. */
  summaries: boolean;
  /** Give agents the project brain: its instructions, its tools and its notes during a turn. */
  brain: boolean;
}

export interface AppState {
  home: string;
  data_dir: string;
  clients: Client[];
  hosts: Host[];
  /** The client new sessions on the daemon's machine start on. Each host keeps its own. */
  default_client_id: string | null;
  settings: Settings;
  projects: Project[];
  sessions: Session[];
  statuses: Record<string, Status>;
  client_info: Record<string, HarnessInfo>;
  /** Plan usage per client, as last reported. */
  client_usage: Record<string, Usage>;
  /** Brain entries the user has to act on, per project. */
  brain_pending: Record<string, number>;
  /** The machine the daemon runs on, once it has moved from where Oak was first set up. */
  machine: Here | null;
  /** What the user calls this daemon, which tells it from another on the same host. Null until they name it. */
  daemon_name: string | null;
}

/** The machine a daemon runs on, as the other machines know it. */
export interface Here {
  /** The id it goes by among the hosts once the daemon runs elsewhere. */
  id: string;
  name: string;
  /** What ssh connects to from the other machines; empty when they cannot. */
  destination: string;
}

/** A host Oak's daemon lives on, as this computer reaches it. */
export interface DaemonHost {
  id: string;
  name: string;
  destination: string;
  home: string;
  /** The daemon's data directory there, when it is not the first daemon on the host. */
  dir?: string;
}

/** Where Oak's daemon lives and how the app stands with it. */
export interface DaemonStatus {
  /** The host the daemon lives on; null while it lives on this computer, in this app. */
  host: DaemonHost | null;
  /** This computer's id among the daemon's hosts while it lives elsewhere. */
  self_id: string | null;
  connected: boolean;
  error: string | null;
  /** The daemon speaks another protocol than this app: it has to be updated. */
  outdated: boolean;
  /** The daemon runs another build than the one this app would install. */
  stale: boolean;
  /** The processor of the daemon this app can install on a host, if it has one. */
  installable: string | null;
  /** What a move of the daemon is doing now. */
  moving: string | null;
}

/** What moving the daemon would meet. */
export interface DaemonCheck {
  /** What stops the move. */
  blockers: string[];
  /** What the move would change that is worth knowing first. */
  warnings: string[];
  /** The name the machine the daemon leaves will go by. */
  left_name: string;
  /** How the machine the daemon moves to will reach the one it leaves. */
  left_destination: string;
  target_name: string;
  /** The name the daemon would go by there, if it has or is given one. */
  daemon_name: string | null;
  /** The daemons that live on the target already. One there means this one goes beside it, under its own name. */
  found: { dir: string; name: string | null }[];
}

/** A daemon living on a host. A host can hold several, told apart by their names. */
export interface FoundDaemon {
  /** Its data directory there. */
  dir: string;
  /** What the user called it, if they did. */
  name: string | null;
  /** This app is one of its clients. */
  current: boolean;
}

/** What joining a daemon on a host would meet, and what would come along. */
export interface JoinCheck {
  /** What stops it. */
  blockers: string[];
  /** What it would change that is worth knowing first. */
  warnings: string[];
  /** What of this computer comes along, in sentences. */
  brings: string[];
  /** The name the daemon goes by, if it has one. */
  daemon_name: string | null;
  /** The name this computer will go by to that daemon. Empty for an app that only changes daemons. */
  left_name: string;
  /** How the daemon's machine will reach this computer. */
  left_destination: string;
  /** The name of the machine the daemon lives on. */
  target_name: string;
}

// ---- project brain ---------------------------------------------------------

export type BrainKind = 'decision' | 'constraint' | 'finding' | 'fact' | 'overview';
export type BrainStatus = 'pending' | 'accepted' | 'rejected' | 'superseded' | 'retracted';
/** What an entry touches: what someone sees or can do, what is kept or sent, how work is done, or only the code's arrangement. */
export type BrainAffects = 'behavior' | 'data' | 'process' | 'internals';

/** Something known about a project that its code does not show. */
export interface BrainEntry {
  id: string;
  kind: BrainKind;
  /** For the next agent, in the code's terms. */
  statement: string;
  /** For the user who reviews it, in plain words. Empty on entries from before briefs and on what the user said. */
  brief: string;
  /** For a decision: what it was chosen over, in plain words. */
  instead: string;
  /** Empty when its author did not say. */
  affects: BrainAffects | '';
  why: string;
  /** Alternatives considered, each with why it lost. */
  rejected: string[];
  scope: string[];
  subjects: string[];
  topics: string[];
  basis: 'user_said' | 'evidence' | 'judgment';
  reversibility: 'easy' | 'costly';
  evidence: string | null;
  /** Tool calls of the recording session that the agent cited, as Oak found them in its log. */
  proof: BrainProof[];
  quote: string | null;
  /** The quote was found in what the user typed in the recording session. */
  quote_verified: boolean;
  supersedes: string | null;
  status: BrainStatus;
  authority: 'user' | 'auto' | null;
  superseded_by: string | null;
  /** Why it was rejected or retracted. */
  note: string | null;
  provenance: { session_id: string; turn: number; client_id: string; branch: string | null; snapshot: string | null };
  /** Basis, reach and reversibility as one key, such as `judgment/narrow/easy`. */
  class: string;
  /** Set while a turn's changes to the files it governs have not been looked at. */
  touched: { session_id: string; turn: number; files: string[] } | null;
  /** Its scope matches no file in the project any more. */
  orphaned: boolean;
  /** The wording before its last change. */
  previous: { statement: string; why: string } | null;
  /** Set while the proposing agent has been asked to reword it. */
  revision: { session_id: string; note: string; take_up: boolean } | null;
  created_at: number;
  updated_at: number;
}

/** A tool call an entry rests on: what ran, and its output around the lines the agent cited. */
export interface BrainProof {
  /** The tool that ran, such as `Bash`. */
  tool: string;
  /** The command, or the tool's input as JSON. */
  input: string;
  before: string;
  /** The cited lines. */
  hit: string;
  after: string;
  /** More output came before `before`, or after `after`. */
  cut_before: boolean;
  cut_after: boolean;
  /** The call in the recording session, as the conversation knows it. */
  call_id: string;
}

export interface BrainSettings {
  /** Accept a fact or finding that comes with proof without review. */
  accept_proved: boolean;
  /** Accept a proposal that touches only how the code is arranged without review. */
  accept_details: boolean;
  /** Let agents cite the brain in code, commits and pull requests that others read. */
  cite_publicly: boolean;
}

/** How proposals of one class have fared in review. */
export interface BrainClass {
  class: string;
  approved: number;
  rejected: number;
  /** Verdicts needed before the class can be accepted without review. */
  needed: number;
  eligible: boolean;
  earned: boolean;
  enabled: boolean;
  /** Earned, and not decided on yet. */
  offer: boolean;
}

export interface BrainSubject {
  name: string;
  description: string;
  paths: string[];
  aliases: string[];
  external: boolean;
}

export interface BrainView {
  entries: BrainEntry[];
  subjects: BrainSubject[];
  classes: BrainClass[];
  settings: BrainSettings;
}

export interface RepoInfo {
  is_git: boolean;
  branch: string | null;
  default_branch: string | null;
  branches: string[];
  worktrees: { path: string; branch: string | null; head: string | null; main: boolean }[];
}

export interface FileStat {
  path: string;
  old_path: string | null;
  status: 'added' | 'modified' | 'deleted' | 'renamed';
  additions: number;
  deletions: number;
  binary: boolean;
}

export interface DiffResult {
  from: string;
  to: string;
  files: FileStat[];
  patch: string;
  /** Files that came in from the base branch (a merge or pull of it), not from the session. */
  came_in: { base: string; paths: string[] } | null;
}

/** A place in a conversation that matched a search. */
export interface SearchHit {
  /** Log line the text came from; timeline items carry the same number. */
  seq: number;
  ts: number;
  turn: number;
  role: 'user' | 'assistant' | 'command' | 'file';
  /** The tool call a command or path belongs to. */
  tool: string | null;
  snippet: string;
}

export interface SessionHits {
  session_id: string;
  /** All matches in the session; `hits` holds the best few. */
  total: number;
  hits: SearchHit[];
}

/** One line of a session log. */
export interface Envelope {
  session_id: string;
  /** 0 for ephemeral events that are streamed but never logged. */
  seq: number;
  ts: number;
  kind: 'h' | 'in' | 'oak';
  data: any;
}

// ---- view model ----------------------------------------------------------

interface Base {
  key: string;
  ts: number;
  /** Log line a message came from, which is how a search result finds it again. */
  seq?: number;
}

export interface UserItem extends Base {
  kind: 'user';
  text: string;
  /** Sent while a turn ran, into that turn. */
  steer?: boolean;
  /** Sent from the queue rather than typed then. */
  queued?: boolean;
}

/** A message waiting in a conversation's queue. Oak sends the first when a turn ends on its own. */
export interface Queued {
  id: string;
  text: string;
  ts: number;
}

/** Why the queue was paused: the user paused it, or the turn it waited on was stopped, failed, or lost its harness. */
export type HoldReason = 'paused' | 'interrupted' | 'failed' | 'exited';

export interface QueueView {
  items: Queued[];
  /** Paused: nothing goes out when a turn ends until the user resumes it. */
  held: HoldReason | null;
}

/** What the user does to a conversation's queue (the backend's `queue::Action`). */
export type QueueAction =
  | { op: 'add'; text: string }
  | { op: 'edit'; item: string; text: string }
  | { op: 'remove'; item: string }
  | { op: 'move'; item: string; index: number }
  | { op: 'clear' }
  | { op: 'steer'; item: string }
  | { op: 'now'; item: string }
  | { op: 'hold'; held: boolean };

export interface TextItem extends Base {
  kind: 'text';
  text: string;
  streaming: boolean;
}

export interface ThinkingItem extends Base {
  kind: 'thinking';
  text: string;
  streaming: boolean;
  tokens?: number;
  durationMs?: number;
}

export type ToolStatus = 'streaming' | 'awaiting' | 'running' | 'done' | 'error' | 'denied' | 'cancelled';

export interface ToolItem extends Base {
  kind: 'tool';
  id: string;
  name: string;
  input: any;
  status: ToolStatus;
  /** tool_result content: text or content blocks. */
  result?: any;
  /** The harness's structured result (patches, stdout/stderr, …). */
  structured?: any;
  children: Item[];
  requestId?: string;
  endTs?: number;
  /** What the brain told the agent because of this call. */
  notes?: BrainNote[];
  /** Artifacts this call made, each at the version it made. */
  made?: { id: string; version: number }[];
  /** Scratch files this call wrote. They may be gone by now. */
  scratch?: string[];
  /** Set when the call started a subagent, whose messages and tool calls are the `children`. */
  agent?: AgentInfo;
  /** How many characters of the call the model has written so far, while it is still writing it. */
  written?: number;
  /** Since when the harness has been checking by itself whether the call may run, once that takes a while. */
  checking?: number;
}

/** How a subagent stands: at work, finished, failed, or stopped before it finished. */
export type AgentStatus = 'running' | 'done' | 'failed' | 'stopped';

/** One time a subagent was set to work: by the call that started it, or by a later message to it. */
export interface AgentRun {
  ts: number;
  /** What it was asked. */
  prompt: string;
  /** How many of its items came before, which is where the prompt belongs among them. */
  at: number;
  /** When it reported back or was stopped. Unset while it works. */
  endTs?: number;
}

/** A subagent: an agent that works for the one that started it, as the harness reports on it. */
export interface AgentInfo {
  /** The harness's id for it, once it has given one. A later message to it carries the same id. */
  taskId?: string;
  /** Its kind, such as "Explore". */
  type?: string;
  /** What it is for, in a few words. */
  description?: string;
  model?: string;
  status: AgentStatus;
  /** The agent that started it went on without waiting for it. */
  background: boolean;
  /** When it last stopped working. Unset while it works. */
  endTs?: number;
  /** The turn it was started in. */
  turn?: number;
  /** The subagent that started it, by its tool call. Unset when the session's own agent did. */
  parent?: string;
  /** Each time it was set to work, oldest first. Empty until the harness says it started. */
  runs: AgentRun[];
  /** Tokens it has used, as the harness last said. */
  tokens?: number;
}

/** Output of a slash command that ran locally in the harness. */
export interface LocalItem extends Base {
  kind: 'local';
  text: string;
}

export interface NoticeItem extends Base {
  kind: 'notice';
  level: 'info' | 'warn' | 'error';
  text: string;
  detail?: string;
  /** Repeats what a tool call already shows, so the trace leaves it out. */
  routine?: boolean;
}

/** Something the project brain told the agent without being asked. */
export interface BrainNote {
  /**
   * When it spoke: as the harness started (the digest in the system prompt),
   * with a prompt, before a tool touched a file, or after the user answered
   * a question, approved a plan or denied a request with a note.
   */
  moment: 'start' | 'prompt' | 'file' | 'answered' | 'denied';
  ts: number;
  text: string;
  /** What it showed: entry IDs and `subject:<name>`. */
  refs: string[];
  path?: string;
}

/** A brain note that belongs to no tool call. Only the trace shows it. */
export interface BrainItem extends Base {
  kind: 'brain';
  note: BrainNote;
}

/** Marks the end of a turn; rendered as the turn summary. */
export interface TurnItem extends Base {
  kind: 'turn';
  n: number;
}

export type Item = UserItem | TextItem | ThinkingItem | ToolItem | LocalItem | NoticeItem | BrainItem | TurnItem;

export interface Hunk {
  oldStart: number;
  oldLines: number;
  newStart: number;
  newLines: number;
  lines: string[];
}

/** A file edit reported by a tool call (used when there are no git snapshots). */
export interface ToolEdit {
  toolId: string;
  path: string;
  created: boolean;
  hunks: Hunk[];
  content?: string;
  /** A change reported as diff text rather than hunks (Codex). */
  change?: FileChange;
}

/** One file in a Codex `fileChange` item. */
export interface FileChange {
  path: string;
  kind: { type: 'add' | 'delete' | 'update'; move_path?: string | null };
  diff: string;
}

export interface Turn {
  n: number;
  startTs: number;
  endTs?: number;
  from: string | null;
  to: string | null;
  /** Null when the session has no snapshots (not a git repository). */
  files: FileStat[] | null;
  durationMs?: number;
  aborted?: boolean;
  edits: ToolEdit[];
  /** What the turn itself cost and wrote, when the harness says. */
  costUsd?: number;
  outputTokens?: number;
}

export type ArtifactKind = 'plan' | 'document' | 'picture';

/** One saved state of an artifact, and where in the session it came from. */
export interface ArtifactVersion {
  n: number;
  /** What the document calls itself: its first heading or its page title. */
  title: string | null;
  name: string;
  mime: string;
  /** Oak's copy, relative to the session's artifact directory. */
  file: string;
  bytes: number;
  turn: number;
  ts: number;
  /** The tool call that made it. */
  toolId?: string;
  /** The prompt it was made in answer to. */
  prompt?: Asked;
}

/** A prompt, as far as an artifact needs it: where it is and how it starts. */
export interface Asked {
  seq?: number;
  text: string;
}

/**
 * Something the agent made that stands on its own: a plan, a document, a
 * picture. Oak keeps a copy of every version, so it outlives the place the
 * agent wrote it to.
 */
export interface Artifact {
  id: string;
  kind: ArtifactKind;
  /** Where the agent put it. Null for a plan, which has no file. */
  path: string | null;
  /** Oldest first. */
  versions: ArtifactVersion[];
}

/**
 * A file the agent wrote to a temp directory to get something done, as it is
 * on disk right now. Oak keeps no copy: once the file is deleted it is gone
 * from the session too.
 */
export interface ScratchFile {
  path: string;
  bytes: number;
  /** When it last changed. */
  modified: number;
  /** A tool call named it. The others were found beside one that was. */
  named: boolean;
}

/** Where in the session a scratch file was last written, when a tool call said. */
export interface Scratched {
  turn: number;
  ts: number;
  toolId?: string;
  prompt?: Asked;
}

export interface PermissionReq {
  requestId: string;
  toolUseId?: string;
  toolName: string;
  input: any;
  description?: string;
  reason?: string;
  blockedPath?: string;
  suggestions: any[];
  state: 'pending' | 'allowed' | 'denied' | 'cancelled';
  ts: number;
}

/** A request to the model that failed and that the harness sends again by itself. */
export interface Retry {
  attempt: number;
  /** How many times it tries before giving up. */
  max?: number;
  /** When the next try goes out. */
  at?: number;
  /** What went wrong, in the harness's word for it: "overloaded", "rate_limit", … */
  error?: string;
}

export interface Meta {
  model?: string;
  permissionMode?: string;
  cwd?: string;
  /** What the harness is doing right now: "requesting", "compacting", … */
  activity?: string | null;
  /** When it took that up. */
  activitySince?: number;
  /** The request to the model that failed and is being sent again, while `activity` is "retrying". */
  retry?: Retry;
  costUsd?: number;
  /** What the turn that is running has cost so far, by the harness's count. */
  runningCostUsd?: number;
  contextTokens?: number;
  contextWindow?: number;
  tasks: { task_id: string; description?: string; task_type?: string }[];
  /** Finished tool calls; the diff panel refreshes when this moves. */
  toolsDone: number;
}

/** One piece of a summary: words of the summary, or a message of the agent's shown as it was (by its log line). */
export type SummaryPart = { text: string } | { keep: number };

/** What a small model made of one stretch of a conversation. Only the user reads it; the agent never does. */
export interface Summary {
  /** The stretch it sums up, as `lib/summary` names it. */
  id: string;
  turn: number;
  parts: SummaryPart[];
  ts: number;
}

/** How a task of a checklist stands: finished, being worked on, or still ahead. */
export type TaskState = 'done' | 'doing' | 'todo';

export interface ChecklistTask {
  text: string;
  state: TaskState;
}

/**
 * The tasks one turn breaks into, as a small model reads them off the work and
 * ticks them while the agent goes on. Only the user reads it; the agent never does.
 */
export interface Checklist {
  turn: number;
  tasks: ChecklistTask[];
  /** Made once the turn was over, from all of it: nothing more will change it. */
  final: boolean;
  ts: number;
}

export interface View {
  items: Item[];
  turns: Turn[];
  permissions: Record<string, PermissionReq>;
  artifacts: Artifact[];
  /**
   * The tool calls that started a subagent, in the order they were made, those of
   * subagents included. Each is the object the items hold, so it changes when its subagent does.
   */
  agents: ToolItem[];
  /** Scratch files tool calls wrote, by path. Whether one still exists is asked of the disk. */
  scratch: Record<string, Scratched>;
  /** Summaries of stretches of the conversation, by stretch. */
  summaries: Record<string, Summary>;
  /** The checklist of each turn that got one, by turn. */
  checklists: Record<number, Checklist>;
  /** Messages the user queued, and whether the queue is paused. */
  queue: QueueView;
  meta: Meta;
  lastSeq: number;
  /** Reducer bookkeeping, not for rendering. */
  _: {
    tools: Map<string, ToolItem>;
    parent: Map<string, string>;
    /** stream block id → item key */
    blocks: Map<string, string>;
    /** message id → streamed blocks not yet confirmed by a full message */
    open: Map<string, { type: string; key: string; parent: string | null }[]>;
    /** task id → what it is doing, and whether the agent went on without waiting for it */
    tasks: Map<string, { what: string; background: boolean }>;
    /** task id of a subagent → the tool call that started it */
    agentTasks: Map<string, string>;
    interrupted: boolean;
    /**
     * The harness's running total when the turn's own count began: at the last
     * result, or at the first reading from a new process. Unset until then.
     */
    costBase?: number;
    /** The latest prompt, and the prompt each tool call was made under. */
    prompt?: Asked;
    asked: Map<string, Asked>;
    /** tool call id → the JSON of its input as far as the model has written it */
    drafts: Map<string, { text: string; read: number }>;
    /** Keys of the items that were already being written when the view was put together, so the start of them is missing. */
    late: Set<string>;
  };
}
