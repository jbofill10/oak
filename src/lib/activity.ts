// What a session is doing right now, in words: the line under a running turn.
// Read off the view, so it says the same for a conversation watched from the
// start and for one opened while it works.

import { useEffect, useMemo, useRef, useState } from 'react';
import type { Item, Retry, ToolItem, View } from '../types';
import { agentDoing, agentSteps } from './agents';
import { compact, countLines, duration } from './format';
import { describe } from './tools';

export interface Now {
  /** What it is doing. */
  label: string;
  /** What with: a file, a command, what a subagent was asked. */
  detail?: string;
  /** The detail is a path or a command. */
  mono?: boolean;
  /** How far it has come: tokens thought, lines written. */
  count?: string;
  /** Since when, for a clock. */
  since?: number;
  /** When it goes on by itself, for a countdown. */
  until?: number;
  /** What it means, for a tooltip. */
  title?: string;
  /** Nothing in particular is known: between two steps, or with a harness that does not say. */
  vague?: boolean;
}

/** How far back from the newest item to look. What runs or is being written is among the newest. */
const LOOK_BACK = 200;

/** A clock under this would only flicker. */
const CLOCK_FROM_MS = 3000;

/** The harness's words for why a request failed, as a reader would say them. */
const ERRORS: Record<string, string> = {
  rate_limit: 'rate limited',
  overloaded: 'the model is overloaded',
  server_error: 'the provider had an error',
  authentication_failed: 'not signed in',
  billing_error: 'a billing problem',
  unknown: '',
};

const plural = (n: number, one: string) => `${n} ${n === 1 ? one : `${one}s`}`;

/** A command that says in words what it is for. */
const describes = (input: any) => typeof input?.description === 'string' && input.description.trim() !== '';

function retrying(retry: Retry | undefined, since: number | undefined): Now {
  const why = retry?.error ? (ERRORS[retry.error] ?? retry.error.replace(/_/g, ' ')) : '';
  const which = retry ? `attempt ${retry.attempt}${retry.max ? ` of ${retry.max}` : ''}` : '';
  return {
    label: 'Retrying the request',
    detail: [why, which].filter(Boolean).join(', ') || undefined,
    since,
    until: retry?.at,
    title: 'A request to the model failed. The harness sends it again by itself.',
  };
}

/** A call the model is still writing: what it is about, as far as it says so already. */
function writing(tool: ToolItem, cwd?: string, home?: string): Now {
  const look = describe(tool, cwd, home);
  const i = tool.input ?? {};
  const now: Now = { label: 'Writing a call', since: tool.ts, title: 'The model is writing this call. It runs once it is whole.' };
  const lines = (n: number) => (n > 0 ? plural(n, 'line') : undefined);
  switch (tool.name) {
    case 'Write':
      return { ...now, label: 'Writing a file', detail: look.target, mono: true, count: lines(countLines(i.content)) };
    case 'Edit':
    case 'MultiEdit':
    case 'NotebookEdit': {
      const edits: any[] = Array.isArray(i.edits) ? i.edits : [i];
      const n = edits.reduce((sum, e) => sum + countLines(e?.new_string ?? e?.new_source), 0);
      return { ...now, label: 'Writing an edit', detail: look.target, mono: true, count: lines(n) };
    }
    case 'Bash':
      // What the command is for is written after it, as the last of the call: the command is what there is to show.
      return { ...now, label: 'Writing a command', detail: look.target, mono: true };
    case 'Task':
    case 'Agent':
      return { ...now, label: 'Briefing a subagent', detail: look.target };
  }
  const about = [look.verb, look.target].filter(Boolean).join(' ');
  // Only a long one is worth a count: most calls are written in a moment.
  const count = (tool.written ?? 0) >= 2000 ? `${compact(tool.written!)} characters` : undefined;
  return { ...now, detail: about, count };
}

/** A subagent the turn waits for: what that agent is on right now says more than what it was asked. */
function agentNow(tool: ToolItem, cwd?: string, home?: string): Now {
  const steps = agentSteps(tool);
  return {
    label: 'Waiting on a subagent',
    detail: agentDoing(tool, cwd, home),
    count: steps ? plural(steps, 'step') : undefined,
    since: tool.ts,
  };
}

/** Calls that run, oldest first. */
function runningNow(tools: ToolItem[], cwd?: string, home?: string): Now {
  const about = (tool: ToolItem) => {
    const look = describe(tool, cwd, home);
    // A command that says what it is for is named by that.
    if (tool.name === 'Bash' && describes(tool.input)) return look.verb;
    return [look.verb, look.target].filter(Boolean).join(' ');
  };
  const [first] = tools;
  if (tools.length > 1) {
    const agents = tools.filter((t) => t.agent).length;
    return {
      label: agents === tools.length ? `Waiting on ${agents} subagents` : `Running ${tools.length} calls`,
      detail: tools.map(about).join(', '),
      since: first.ts,
    };
  }
  if (first.agent) return agentNow(first, cwd, home);
  if (first.name === 'Bash') {
    const look = describe(first, cwd, home);
    const said = describes(first.input);
    return { label: 'Running a command', detail: said ? look.verb : look.target, mono: !said, since: first.ts };
  }
  return { label: 'Running', detail: about(first), since: first.ts };
}

/** What the session of this view is doing, while a turn of it runs. */
export function nowOf(view: View, cwd?: string, home?: string): Now {
  const { meta } = view;
  if (meta.activity === 'preparing') return { label: 'Naming the branch and creating its worktree' };
  if (meta.activity === 'starting') return { label: 'Starting the harness', since: meta.activitySince };
  if (meta.activity === 'compacting') {
    return {
      label: 'Compacting the conversation',
      since: meta.activitySince,
      title: 'The conversation outgrew what the model can hold, so the harness is summing up the earlier part of it.',
    };
  }
  let written: Item | undefined;
  let checked: ToolItem | undefined;
  const running: ToolItem[] = [];
  const items = view.items;
  for (let i = items.length - 1; i >= 0 && i >= items.length - LOOK_BACK; i--) {
    const item = items[i];
    // Whatever came before the last turn ended is not this turn's doing.
    if (item.kind === 'turn') break;
    if (item.kind === 'tool') {
      if (item.status === 'streaming') written ??= item;
      else if (item.status === 'running' && item.checking) checked ??= item;
      else if (item.status === 'running') running.unshift(item);
    } else if ((item.kind === 'text' || item.kind === 'thinking') && item.streaming) {
      written ??= item;
    }
  }
  // What the model is writing comes first: nothing newer is going on.
  if (written?.kind === 'thinking') {
    return {
      label: 'Thinking',
      count: written.tokens ? `${compact(written.tokens)} tokens` : undefined,
      since: written.ts,
      title: 'The model is thinking before it goes on. The count is the harness’s estimate of how much it has thought so far.',
    };
  }
  if (written?.kind === 'text') return { label: 'Writing a reply', since: written.ts };
  if (written?.kind === 'tool') return writing(written, cwd, home);
  if (meta.activity === 'retrying') return retrying(meta.retry, meta.activitySince);
  if (running.length) return runningNow(running, cwd, home);
  if (checked) {
    const look = describe(checked, cwd, home);
    return {
      label: 'Checking permission',
      detail: [look.verb, look.target].filter(Boolean).join(' '),
      since: checked.checking,
      title: 'The harness is checking by itself whether this call may run, which is taking longer than usual.',
    };
  }
  if (meta.activity === 'requesting') {
    return {
      label: 'Waiting for the model',
      since: meta.activitySince,
      title: 'The request is with the model, which has not begun to answer.',
    };
  }
  return { label: 'Working', vague: true };
}

/** How long a line stays when nothing in particular follows it: the gap between two steps is not worth a flicker. */
const HOLD_MS = 800;

/**
 * What the session `id` is doing, for showing: `nowOf` its view, except that
 * a line saying nothing in particular first waits a moment for the next step
 * to say more.
 */
export function useNow(id: string, view: View, cwd?: string, home?: string): Now {
  const read = useMemo(() => nowOf(view, cwd, home), [view.items, view.meta, cwd, home]);
  // The last thing said in particular, and since when there has been nothing of the kind.
  const said = useRef<{ id: string; now?: Now; vagueAt?: number }>({ id });
  const [, again] = useState(0);
  if (said.current.id !== id) said.current = { id };
  const at = Date.now();
  if (read.vague) said.current.vagueAt ??= at;
  else said.current = { id, now: read };
  const { now: last, vagueAt } = said.current;
  const held = read.vague && last && vagueAt !== undefined && at - vagueAt < HOLD_MS ? last : undefined;
  useEffect(() => {
    if (!held) return;
    const t = setTimeout(() => again((n) => n + 1), HOLD_MS);
    return () => clearTimeout(t);
  }, [held]);
  return held ?? read;
}

/** What to say while the turn waits for the user instead. */
export const WAITING_FOR_YOU: Now = { label: 'Waiting for you' };

/** How long it has been at it, or how long until it goes on. Empty while that says nothing yet. */
export function nowClock(now: Now, at = Date.now()): string {
  if (now.until !== undefined && now.until > at) return `next try in ${duration(Math.max(1000, now.until - at))}`;
  if (now.since !== undefined && at - now.since >= CLOCK_FROM_MS) return duration(at - now.since);
  return '';
}
