import { useEffect, useRef, useState } from 'react';
import { api } from '../api';
import { useKind, useStore } from '../store';
import type { PermissionReq, Session, TrustAsk } from '../types';
import { EDIT_TOOLS } from '../lib/tools';
import { relPath } from '../lib/format';
import { AgentText, Markdown } from './Markdown';
import { EditPreview } from './ToolRow';
import { Cap } from './ui';

/** Button text for a permission rule the harness offers to remember. */
function suggestionLabel(s: any, cwd?: string, home?: string): string {
  if (typeof s.label === 'string') return s.label.length > 56 ? s.label.slice(0, 56) + '…' : s.label;
  if (s.type === 'setMode') return s.mode === 'acceptEdits' ? 'Allow all edits this session' : `Switch to ${s.mode}`;
  if (s.type === 'addDirectories') {
    const dirs = (s.directories ?? []).map((d: string) => (d === cwd ? 'this folder' : relPath(d, cwd, home)));
    return `Always allow in ${dirs.join(', ')}`;
  }
  if (s.type === 'addRules') {
    const rule = s.rules?.[0];
    const what = rule?.ruleContent ? `${rule.toolName}(${rule.ruleContent})` : rule?.toolName;
    const short = what && what.length > 48 ? what.slice(0, 48) + '…' : what;
    return `Always allow ${short ?? 'this'}`;
  }
  return 'Always allow';
}

function Questions({ req, onAnswer }: { req: PermissionReq; onAnswer: (answers: Record<string, string>) => void }) {
  const questions: any[] = req.input?.questions ?? [];
  const [picked, setPicked] = useState<Record<number, string[]>>({});
  const [other, setOther] = useState<Record<number, string>>({});
  // Per question, the option whose preview is on show: the last one picked that has one.
  const [viewing, setViewing] = useState<Record<number, string>>({});
  const answerFor = (i: number) => {
    const custom = (other[i] ?? '').trim();
    return custom || (picked[i] ?? []).join(', ');
  };
  const ready = questions.every((_, i) => answerFor(i));
  const toggle = (i: number, label: string, multi: boolean) => {
    setOther((o) => ({ ...o, [i]: '' }));
    setPicked((p) => {
      const cur = p[i] ?? [];
      if (!multi) return { ...p, [i]: [label] };
      return { ...p, [i]: cur.includes(label) ? cur.filter((l) => l !== label) : [...cur, label] };
    });
  };
  const answered = questions.filter((_, i) => answerFor(i)).length;
  return (
    <>
      {/* The questions scroll; the row that answers them stays in view. */}
      <div className="perm-questions">
        {questions.map((q, i) => {
          const text = String(q.question ?? '').trim();
          const options: any[] = q.options ?? [];
          const previews = options.filter((o) => typeof o.preview === 'string' && o.preview.trim());
          const shown = previews.find((o) => o.label === viewing[i]) ?? previews[0];
          return (
            <div className="question" key={i}>
              <div className={`question-text ${text.includes('\n') ? 'is-long' : ''}`}>
                {q.header && <span className="badge">{q.header}</span>}
                <AgentText text={text} />
              </div>
              <div className="question-options">
                {options.map((o) => {
                  const on = !other[i] && (picked[i] ?? []).includes(o.label);
                  return (
                    <button
                      type="button"
                      key={o.label}
                      className={`option ${on ? 'on' : ''}`}
                      onClick={() => {
                        toggle(i, o.label, !!q.multiSelect);
                        if (previews.includes(o)) setViewing((v) => ({ ...v, [i]: o.label }));
                      }}
                    >
                      <span className="option-label">{o.label}</span>
                      {o.description && <span className="option-desc">{o.description}</span>}
                    </button>
                  );
                })}
              </div>
              {/* What an option would send or make (a message, a pull request body), to read before picking it. */}
              {shown && (
                <div className="question-preview">
                  <div className="question-preview-head">{shown.label}</div>
                  <AgentText text={shown.preview} code />
                </div>
              )}
              <input
                className="input"
                placeholder="Something else…"
                value={other[i] ?? ''}
                onChange={(e) => setOther((o) => ({ ...o, [i]: e.target.value }))}
              />
            </div>
          );
        })}
      </div>
      <div className="perm-actions">
        {/* A question still open may be scrolled out of view, which is why Answer waits. */}
        {questions.length > 1 && (
          <span className="perm-progress">
            {answered} of {questions.length} answered
          </span>
        )}
        <button
          type="button"
          className="btn primary"
          disabled={!ready}
          onClick={() => onAnswer(Object.fromEntries(questions.map((q, i) => [q.question, answerFor(i)])))}
        >
          Answer
        </button>
      </div>
    </>
  );
}

function Details({ req, session, home }: { req: PermissionReq; session: Session; home?: string }) {
  const i = req.input ?? {};
  if (req.toolName === 'Bash') {
    return (
      <>
        {i.description && <div className="perm-desc">{i.description}</div>}
        <pre className="tool-cmd">{String(i.command ?? '')}</pre>
      </>
    );
  }
  if (EDIT_TOOLS.has(req.toolName)) {
    return (
      <>
        {req.toolName !== 'Patch' && (
          <div className="perm-desc mono">{relPath(i.file_path ?? i.notebook_path, session.cwd, home)}</div>
        )}
        <div className="perm-diff">
          <EditPreview name={req.toolName} input={i} cwd={session.cwd} home={home} />
        </div>
      </>
    );
  }
  if (req.toolName === 'ExitPlanMode') {
    return (
      <div className="perm-plan">
        <Markdown text={String(i.plan ?? '')} />
      </div>
    );
  }
  const keys = Object.keys(i);
  return (
    <>
      {req.description && <div className="perm-desc">{req.description}</div>}
      {keys.length > 0 && <pre className="tool-json">{JSON.stringify(i, null, 2)}</pre>}
    </>
  );
}

function title(req: PermissionReq): string {
  switch (req.toolName) {
    case 'Bash':
      return 'Run this command?';
    case 'Edit':
    case 'MultiEdit':
    case 'NotebookEdit':
    case 'Patch':
      return 'Make this edit?';
    case 'Write':
      return 'Write this file?';
    case 'Read':
      return 'Read this file?';
    case 'ExitPlanMode':
      return 'Go ahead with this plan?';
    case 'AskUserQuestion':
      return 'A question for you';
    case 'WebFetch':
      return 'Fetch this page?';
    default:
      return `Allow ${req.toolName.replace(/^mcp__/, '').replace(/__/g, ' · ')}?`;
  }
}

/**
 * The question a harness would ask in its terminal the first time it is
 * started in a folder: whether the user trusts it. Under Oak the harness
 * starts anyway and holds back what the folder's files would run or allow,
 * so the question is put here, with what was held back. Nothing waits on the
 * answer: the agent works on without those parts meanwhile.
 */
export function TrustDock({ session, trust }: { session: Session; trust: TrustAsk }) {
  const home = useStore((s) => s.app?.home);
  const fail = useStore((s) => s.fail);
  const client = useStore((s) => s.app?.clients.find((c) => c.id === session.client_id));
  const [busy, setBusy] = useState(false);
  const [armed, setArmed] = useState(false);
  useEffect(() => {
    // As with a permission: a key already on its way down cannot answer it.
    const timer = setTimeout(() => setArmed(true), 600);
    return () => clearTimeout(timer);
  }, []);
  const answer = (trusted: boolean) => {
    setBusy(true);
    api
      .answerTrust(session.id, trusted)
      .catch(fail)
      .finally(() => setBusy(false));
  };
  const folder = trust.directory ?? session.cwd;
  const who = client?.name ?? 'The harness';
  // The harness keeps trust for a repository as a whole, so a session in one of its worktrees is asked about the repository.
  const wider = folder !== session.cwd;
  return (
    <div className="perm" role="alertdialog" aria-label="Trust this folder?">
      <div className="perm-head">
        <span className="perm-title">Trust this folder?</span>
      </div>
      <div className="perm-body">
        <div className="perm-desc mono">{relPath(folder, undefined, home)}</div>
        <div className="perm-desc">
          {who} has not been told that you trust this folder, so it left out part of the folder's setup:
          <ul className="trust-held">
            {trust.held.map((held) => (
              <li key={held}>{held}</li>
            ))}
          </ul>
        </div>
        <div className="perm-reason">
          Trusting it lets what the folder's own files set up run with your account: MCP servers and their helper scripts, hooks,
          permission rules. {wider ? 'It covers the whole repository, its worktrees included, ' : 'It covers the folder and everything in it, '}
          for every session of {who}, in Oak and in a terminal. The agent then starts again, once it is idle.
        </div>
      </div>
      <div className="perm-actions">
        <button type="button" className="btn" disabled={busy} onClick={() => answer(false)} data-hotkey={armed ? 'n' : undefined} title="Press n">
          Don't trust
          <Cap k="n" />
        </button>
        <button type="button" className="btn primary" disabled={busy} onClick={() => answer(true)} data-hotkey={armed ? 'y' : undefined} title="Press y">
          {busy ? 'Trusting…' : 'Trust this folder'}
          <Cap k="y" />
        </button>
      </div>
    </div>
  );
}

/** The pending permission prompt, docked above the composer. */
export function PermissionDock({ session, requests }: { session: Session; requests: PermissionReq[] }) {
  const home = useStore((s) => s.app?.home);
  const fail = useStore((s) => s.fail);
  // Codex approvals are a bare decision; there is nowhere to put a note.
  const canNote = useKind(session) === 'claude';
  const [note, setNote] = useState('');
  const [armed, setArmed] = useState(false);
  const allowButton = useRef<HTMLButtonElement>(null);
  const req = requests[0];
  useEffect(() => {
    setNote('');
    setArmed(false);
    if (!req) return;
    // Enter answers a prompt that takes the cursor, so it only takes it from
    // someone who is in this pane and not in the middle of writing something.
    const { pane, dialog } = useStore.getState();
    const at = document.activeElement;
    const writing = (at instanceof HTMLTextAreaElement || at instanceof HTMLInputElement) && at.value.trim() !== '';
    if (pane === 'chat' && !dialog && !writing) allowButton.current?.focus();
    // The y and n keys wait a moment, so a key already on its way down
    // when the prompt appears cannot answer it.
    const timer = setTimeout(() => setArmed(true), 600);
    return () => clearTimeout(timer);
  }, [req?.requestId]);
  if (!req) return null;

  const respond = (decision: unknown) => api.respondPermission(session.id, req.requestId, decision).catch(fail);
  const allow = (extra?: object) => respond({ behavior: 'allow', updatedInput: req.input, ...extra });
  const deny = () =>
    respond({
      behavior: 'deny',
      message: note.trim() ? `The user declined and said: ${note.trim()}` : 'The user declined this action.',
    });
  const isQuestion = req.toolName === 'AskUserQuestion';
  const isPlan = req.toolName === 'ExitPlanMode';

  return (
    <div className="perm" role="alertdialog" aria-label={title(req)}>
      <div className="perm-head">
        <span className="perm-title">{title(req)}</span>
        {requests.length > 1 && <span className="muted">1 of {requests.length}</span>}
      </div>
      {isQuestion ? (
        <Questions req={req} onAnswer={(answers) => allow({ updatedInput: { ...req.input, answers } })} />
      ) : (
        <>
          <div className="perm-body">
            <Details req={req} session={session} home={home} />
            {req.reason && <div className="perm-reason">{req.reason}</div>}
          </div>
          <div className="perm-actions">
            {canNote ? (
              <input
                className="input perm-note"
                placeholder={isPlan ? 'What should change?' : 'Say what to do instead…'}
                value={note}
                onChange={(e) => setNote(e.target.value)}
                onKeyDown={(e) => e.key === 'Enter' && note.trim() && deny()}
              />
            ) : (
              <span className="spacer" />
            )}
            <button type="button" className="btn" onClick={deny} data-hotkey={armed ? 'n' : undefined} title="Press n">
              {isPlan ? 'Keep planning' : 'Deny'}
              <Cap k="n" />
            </button>
            {req.suggestions.slice(0, 2).map((s, i) => (
              <button type="button" className="btn" key={i} onClick={() => allow({ updatedPermissions: [s] })}>
                {suggestionLabel(s, session.cwd, home)}
              </button>
            ))}
            <button
              type="button"
              className="btn primary"
              ref={allowButton}
              onClick={() => allow()}
              data-hotkey={armed ? 'y' : undefined}
              title="Press y"
            >
              {isPlan ? 'Approve' : 'Allow'}
              <Cap k="y" />
            </button>
          </div>
        </>
      )}
    </div>
  );
}
