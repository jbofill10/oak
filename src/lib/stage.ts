// Where a session's work stands, from coding to a merged pull request. While
// the agent works, its tool calls say what it is doing; otherwise git and the
// pull request say where the branch is.

import type { Doing, SessionGit, Status } from '../types';

export type StageKey =
  | 'dev'
  | 'pushed'
  | 'draft'
  | 'review'
  | 'approved'
  | 'changes'
  | 'merged'
  | 'closed'
  | `doing-${Doing}`;

export interface Stage {
  key: StageKey;
  label: string;
  /** Said of what the agent is doing right now, not of where the branch is. */
  live: boolean;
}

const DOING: Record<Doing, string> = {
  dev: 'coding',
  test: 'testing',
  review: 'reviewing',
  pr: 'opening PR',
  merge: 'merging',
  build: 'building',
};

/** The agent is at work: in a turn, waiting on the user mid-turn, or running tasks in the background. */
export function working(status: Status | undefined): boolean {
  return !!status && (status.state === 'running' || status.state === 'awaiting' || status.background > 0);
}

/**
 * The pull request the branch is on, unless the work has moved past it: a
 * merged or closed one with commits or changes after it belongs to work done.
 */
export function currentPr(git: SessionGit) {
  const pr = git.pr;
  if (!pr || pr.state === 'open') return pr;
  const moved = git.uncommitted > 0 || (!!pr.head && !!git.head && pr.head !== git.head);
  return moved ? null : pr;
}

export function stageOf(status: Status | undefined, git: SessionGit | undefined): Stage | null {
  if (status?.doing && working(status)) {
    return { key: `doing-${status.doing}`, label: DOING[status.doing], live: true };
  }
  if (!git) return null;
  const pr = currentPr(git);
  if (pr) {
    if (pr.state === 'merged') return { key: 'merged', label: 'merged', live: false };
    if (pr.state === 'closed') return { key: 'closed', label: 'closed', live: false };
    if (pr.draft) return { key: 'draft', label: 'draft', live: false };
    if (pr.review === 'approved') return { key: 'approved', label: 'approved', live: false };
    if (pr.review === 'changes') return { key: 'changes', label: 'changes asked', live: false };
    return { key: 'review', label: 'in review', live: false };
  }
  if (git.ahead > 0 && git.upstream && git.unpushed === 0 && git.uncommitted === 0) {
    return { key: 'pushed', label: 'pushed', live: false };
  }
  if (git.ahead > 0 || git.uncommitted > 0) return { key: 'dev', label: 'dev', live: false };
  return null;
}

const REVIEW = { approved: 'approved', changes: 'changes requested', required: 'review required' } as const;
const CHECKS = { pending: 'checks running', passed: 'checks passed', failed: 'checks failed' } as const;

const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** The whole of it in words, for a tooltip. */
export function describeGit(git: SessionGit, stage: Stage | null): string {
  const lines: string[] = [];
  // A checkout of the base itself, or one shared as a discovery session's: only what is not committed counts.
  const own = git.shared || !git.base || git.base === git.branch || git.base === git.upstream;
  if (git.branch) lines.push(own ? git.branch : `${git.branch}, from ${git.base}`);
  const files = [
    git.added && `${git.added} added`,
    git.modified && `${git.modified} modified`,
    git.deleted && `${git.deleted} deleted`,
  ].filter(Boolean);
  const total = git.added + git.modified + git.deleted;
  if (files.length) {
    const what = git.shared
      ? 'Changed by this session, not committed'
      : own || (git.ahead === 0 && git.uncommitted >= total)
        ? 'Uncommitted'
        : 'On the branch';
    const loose = what === 'On the branch' && git.uncommitted ? `, ${plural(git.uncommitted, 'file')} not committed` : '';
    lines.push(`${what}: ${files.join(', ')}${loose}`);
  } else {
    lines.push(git.shared ? 'Nothing uncommitted from this session' : own ? 'Nothing uncommitted' : `No changes against ${git.base}`);
  }
  const commits = [
    git.ahead && `${plural(git.ahead, 'commit')} ahead`,
    git.behind && `${git.behind} behind`,
    git.upstream ? git.unpushed && `${git.unpushed} not pushed` : git.ahead && 'not pushed',
  ].filter(Boolean);
  if (commits.length) lines.push(commits.join(', '));
  const pr = git.pr;
  if (pr) {
    const state = pr.state === 'open' ? (pr.draft ? 'draft' : 'open') : pr.state;
    const review = pr.review ? REVIEW[pr.review] : '';
    const checks = pr.checks ? CHECKS[pr.checks] : '';
    const after = currentPr(git) ? '' : ', with work after it';
    lines.push([`PR #${pr.number} ${state}${after}`, review, checks].filter(Boolean).join(' · '));
    if (pr.title) lines.push(pr.title);
  }
  if (stage?.live) lines.push(`Now ${stage.label}`);
  return lines.join('\n');
}
