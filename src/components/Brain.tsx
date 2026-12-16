import { memo, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { Check, ChevronRight, MessagesSquare, Pencil, SlidersHorizontal, Sparkles, Tags, Trash2, Undo2, X } from 'lucide-react';
import { api } from '../api';
import { onlyPanel, useStore } from '../store';
import type { BrainClass, BrainEntry, BrainProof, BrainSettings, BrainSubject, BrainView, Session } from '../types';
import { focusPane } from '../keys';
import { timeAgo } from '../lib/format';
import { startResize } from '../lib/resize';
import { BrainGraph } from './BrainGraph';
import { IconButton, Picker, Spinner } from './ui';

type Tab = 'review' | 'graph' | 'accepted' | 'all' | 'subjects' | 'autonomy';

/** What a triage key asks of the selected entry. */
type Action = 'approve' | 'reject' | 'edit' | 'revise' | 'takeup';
interface Command {
  action: Action;
  n: number;
}

const commas = (text: string) =>
  text
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean);

/** What an entry touches, as the user would say it. */
const AFFECTS: Record<string, string> = {
  behavior: 'what you see',
  data: 'your data',
  process: 'how work is done',
  internals: 'detail',
};

/** Only how the code is arranged: reviewed in one go, not one by one. */
const isDetail = (entry: BrainEntry) => entry.affects === 'internals';

function StatusBadge({ entry }: { entry: BrainEntry }) {
  switch (entry.status) {
    case 'pending':
      return <span className="badge badge-accent">needs review</span>;
    case 'accepted':
      return <span className="badge badge-green">{entry.authority === 'auto' ? 'auto-accepted' : 'accepted'}</span>;
    case 'rejected':
      return <span className="badge badge-red">rejected</span>;
    case 'superseded':
      return <span className="badge">superseded{entry.superseded_by ? ` by ${entry.superseded_by}` : ''}</span>;
    default:
      return <span className="badge">{entry.status}</span>;
  }
}

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="entry-field">
      <div className="entry-label">{label}</div>
      <div className="entry-value">{children}</div>
    </div>
  );
}

function SessionLink({ id }: { id: string }) {
  const session = useStore((s) => s.app?.sessions.find((x) => x.id === id));
  const open = useStore((s) => s.open);
  if (!session) return <span className="muted">a deleted session</span>;
  return (
    <button type="button" className="link" onClick={() => void open(session.id)}>
      {session.title}
    </button>
  );
}

/** One tool call an entry rests on: what ran, and what it printed with the cited lines marked. */
function ProofCall({ proof, sessionId }: { proof: BrainProof; sessionId: string }) {
  const known = useStore((s) => !!s.app?.sessions.some((x) => x.id === sessionId));
  const output = useRef<HTMLPreElement>(null);
  // The cited lines are what the reader came for: start with them in view.
  useEffect(() => {
    const box = output.current;
    const mark = box?.querySelector('mark');
    if (box && mark) box.scrollTop = mark.offsetTop - box.clientHeight / 3;
  }, []);
  const show = () => {
    useStore.setState({ jump: { sessionId, seq: 0, tool: proof.call_id, terms: [], nonce: Date.now() } });
    void useStore.getState().open(sessionId, false);
    setTimeout(() => focusPane('chat'), 0);
  };
  return (
    <div className="proof">
      <div className="proof-head">
        <span>{proof.tool}</span>
        <span className="spacer" />
        {known && proof.call_id && (
          <button type="button" className="link" onClick={show}>
            Show in session
          </button>
        )}
      </div>
      {proof.input && <pre className={proof.tool === 'Bash' ? 'tool-cmd' : 'tool-json'}>{proof.input}</pre>}
      <pre className="proof-output" ref={output}>
        {proof.cut_before && <span className="proof-cut">{'…\n'}</span>}
        {proof.before}
        <mark>{proof.hit}</mark>
        {proof.after}
        {proof.cut_after && <span className="proof-cut">{'\n…'}</span>}
      </pre>
    </div>
  );
}

const Entry = memo(function Entry(props: {
  entry: BrainEntry;
  projectId: string;
  startOpen: boolean;
  selected?: boolean;
  command?: Command | null;
}) {
  const { entry, projectId } = props;
  const fail = useStore((s) => s.fail);
  const [open, setOpen] = useState(props.startOpen);
  /** `note` collects the reason for rejecting or retracting, `revise` what the agent should change. */
  const [mode, setMode] = useState<'view' | 'edit' | 'note' | 'revise' | 'takeup'>('view');
  const [busy, setBusy] = useState(false);
  const [statement, setStatement] = useState(entry.statement);
  const [brief, setBrief] = useState(entry.brief);
  const [instead, setInstead] = useState(entry.instead);
  const [why, setWhy] = useState(entry.why);
  const [scope, setScope] = useState('');
  const [note, setNote] = useState('');
  const ref = useRef<HTMLElement>(null);

  const pending = entry.status === 'pending';
  const accepted = entry.status === 'accepted';
  const auto = accepted && entry.authority === 'auto';
  // Agents propose replacements without asking, so one that would retire
  // something the user approved says so before it is weighed.
  const replaces = useStore((s) =>
    pending && entry.supersedes ? s.brains[projectId]?.entries.find((e) => e.id === entry.supersedes) : undefined,
  );
  const replacesYours = replaces?.status === 'accepted' && replaces.authority === 'user';
  const run = (work: Promise<unknown>) => {
    setBusy(true);
    work
      .then(() => {
        setMode('view');
        setNote('');
      })
      .catch(fail)
      .finally(() => setBusy(false));
  };
  const approve = () => run(api.brainVerdict(projectId, entry.id, true));
  const edit = () => {
    setStatement(entry.statement);
    setBrief(entry.brief);
    setInstead(entry.instead);
    setWhy(entry.why);
    setScope(entry.scope.join(', '));
    setMode('edit');
    setOpen(true);
  };
  const submitNote = () => {
    const text = note.trim();
    if (mode === 'revise') {
      if (text) run(api.brainRevise(projectId, entry.id, text));
    } else if (mode === 'takeup') {
      // The matter is settled in that session's conversation: go there.
      if (text) run(api.brainTakeUp(projectId, entry.id, text).then((id) => useStore.getState().open(id)));
    } else if (pending || auto) {
      run(api.brainVerdict(projectId, entry.id, false, text || undefined));
    } else {
      run(api.brainRetract(projectId, entry.id, text || undefined));
    }
  };

  useEffect(() => {
    if (!props.command) return;
    const { action } = props.command;
    if (action === 'approve' && (pending || auto)) approve();
    else if (action === 'reject' && (pending || auto)) setMode('note');
    else if (action === 'edit') edit();
    else if (action === 'revise' && pending) setMode('revise');
    else if (action === 'takeup' && (pending || auto)) setMode('takeup');
  }, [props.command?.n]);
  useEffect(() => {
    if (props.selected) ref.current?.scrollIntoView({ block: 'nearest' });
  }, [props.selected]);

  const cancelOnEscape = (e: React.KeyboardEvent) => {
    if (e.key === 'Escape') {
      e.stopPropagation();
      setMode('view');
    }
  };

  return (
    <article
      ref={ref}
      className={`entry entry-${entry.status} ${props.selected ? 'selected' : ''}`}
      data-entry={entry.id}
    >
      <div className="entry-head">
        <span className="entry-id">{entry.id}</span>
        <span className="badge">{entry.kind}</span>
        <StatusBadge entry={entry} />
        {entry.affects && (
          <span className="badge" title="What it touches, as the agent that proposed it says">
            {AFFECTS[entry.affects] ?? entry.affects}
          </span>
        )}
        {entry.proof.length > 0 && (
          <span className="badge" title="Comes with the tool output it rests on">
            proof
          </span>
        )}
        {entry.orphaned && accepted && <span className="badge badge-red">scope gone</span>}
        {entry.touched && accepted && <span className="badge badge-accent">files changed</span>}
        <span className="spacer" />
        {busy && <Spinner size={11} />}
        {(pending || auto) && (
          <IconButton
            title={auto ? 'Confirm: make it binding' : 'Approve: agents treat it as binding'}
            className="approve"
            disabled={busy}
            onClick={approve}
          >
            <Check size={15} />
          </IconButton>
        )}
        {(pending || auto) && (
          <IconButton title={auto ? 'Undo' : 'Reject'} className="reject" disabled={busy} onClick={() => setMode('note')}>
            <X size={15} />
          </IconButton>
        )}
        {(pending || auto) && (
          <IconButton
            title="Take it up with the agent that proposed it: say what you want instead, or ask"
            disabled={busy}
            onClick={() => setMode('takeup')}
          >
            <MessagesSquare size={13} />
          </IconButton>
        )}
        {pending && (
          <IconButton title="Ask the agent that proposed it to reword it" disabled={busy} onClick={() => setMode('revise')}>
            <Sparkles size={13} />
          </IconButton>
        )}
        {(pending || accepted) && (
          <IconButton title="Edit the wording and scope" disabled={busy} onClick={edit}>
            <Pencil size={13} />
          </IconButton>
        )}
        {accepted && !auto && (
          <IconButton title="Retract: it no longer holds" disabled={busy} onClick={() => setMode('note')}>
            <Undo2 size={13} />
          </IconButton>
        )}
      </div>

      {mode === 'edit' ? (
        <div className="entry-form" onKeyDown={cancelOnEscape}>
          <div className="entry-label">For you, in plain words</div>
          <textarea className="input" rows={2} value={brief} onChange={(e) => setBrief(e.target.value)} autoFocus />
          <input
            className="input"
            value={instead}
            placeholder="Instead of: what it was chosen over"
            onChange={(e) => setInstead(e.target.value)}
          />
          <div className="entry-label">For agents, in the code's terms</div>
          <textarea className="input" rows={2} value={statement} onChange={(e) => setStatement(e.target.value)} />
          <textarea className="input" rows={3} value={why} placeholder="Why" onChange={(e) => setWhy(e.target.value)} />
          <input
            className="input mono"
            value={scope}
            placeholder="Scope: paths or globs, comma separated. Empty means project-wide."
            onChange={(e) => setScope(e.target.value)}
          />
          <div className="entry-actions">
            <button type="button" className="btn" onClick={() => setMode('view')}>
              Cancel
            </button>
            <button
              type="button"
              className="btn primary"
              disabled={busy || !statement.trim()}
              onClick={() =>
                run(
                  api.brainAmend(projectId, entry.id, {
                    statement: statement.trim(),
                    brief: brief.trim(),
                    instead: instead.trim(),
                    why: why.trim(),
                    scope: commas(scope),
                  }),
                )
              }
            >
              Save
            </button>
          </div>
        </div>
      ) : (
        <button type="button" className="entry-statement" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
          <ChevronRight size={12} className={`entry-chevron ${open ? 'rot' : ''}`} />
          <span>{entry.brief || entry.statement}</span>
        </button>
      )}
      {mode !== 'edit' && entry.brief && entry.instead && (
        <div className="entry-instead">
          <span className="entry-label">Instead of</span> {entry.instead}
        </div>
      )}

      {(entry.subjects.length > 0 || (entry.scope.length > 0 && (open || !entry.brief))) && (
        <div className="entry-meta">
          {entry.subjects.map((s) => (
            <span key={s} className="chip">
              {s}
            </span>
          ))}
          {/* File paths are for agents: beside a brief they wait in the details. */}
          {(open || !entry.brief) &&
            entry.scope.map((s) => (
              <span key={s} className="mono entry-scope">
                {s}
              </span>
            ))}
        </div>
      )}

      {replaces && replacesYours && (
        <div className="entry-flag">
          <span>
            Approving this retires {replaces.id}, which you approved: “{replaces.brief || replaces.statement}”
          </span>
        </div>
      )}
      {accepted && entry.touched && (
        <div className="entry-flag">
          <span>
            Turn {entry.touched.turn} of <SessionLink id={entry.touched.session_id} /> changed{' '}
            <span className="mono">{entry.touched.files.join(', ')}</span>.
          </span>
          <button type="button" className="link" onClick={() => run(api.brainDismiss(projectId, entry.id))}>
            Still holds
          </button>
        </div>
      )}
      {accepted && entry.orphaned && (
        <div className="entry-flag">Its scope matches no file any more. Edit the scope, or retract it.</div>
      )}
      {(pending || auto) && entry.revision && (
        <div className="entry-flag">
          {entry.revision.take_up ? (
            <span>
              Taken up with <SessionLink id={entry.revision.session_id} />: “{entry.revision.note}”. It stays here until
              it is replaced, or you approve or reject it.
            </span>
          ) : (
            <span>
              Asked <SessionLink id={entry.revision.session_id} /> to reword it: “{entry.revision.note}”
            </span>
          )}
        </div>
      )}

      {(mode === 'note' || mode === 'revise' || mode === 'takeup') && (
        <div className="entry-form" onKeyDown={cancelOnEscape}>
          <input
            className="input"
            value={note}
            autoFocus
            placeholder={
              mode === 'revise'
                ? 'What should change? The agent that proposed it rewrites it.'
                : mode === 'takeup'
                  ? 'What do you want instead, or what do you want to know? The agent that proposed it takes it from there.'
                  : pending || auto
                  ? 'Why not? Agents see this and will not propose it again.'
                  : 'Why does it no longer hold?'
            }
            onChange={(e) => setNote(e.target.value)}
            onKeyDown={(e) => e.key === 'Enter' && submitNote()}
          />
          <div className="entry-actions">
            <button type="button" className="btn" onClick={() => setMode('view')}>
              Cancel
            </button>
            {mode === 'revise' || mode === 'takeup' ? (
              <button type="button" className="btn primary" disabled={busy || !note.trim()} onClick={submitNote}>
                {mode === 'revise' ? 'Ask to reword' : 'Take it up'}
              </button>
            ) : (
              <button type="button" className="btn danger" disabled={busy} onClick={submitNote}>
                {pending ? 'Reject' : auto ? 'Undo' : 'Retract'}
              </button>
            )}
          </div>
        </div>
      )}

      {open && mode !== 'edit' && (
        <div className="entry-details">
          {entry.previous && entry.previous.statement !== entry.statement && (
            <Field label="Before">
              <span className="entry-before">{entry.previous.statement}</span>
            </Field>
          )}
          {entry.brief && <Field label="For agents">{entry.statement}</Field>}
          {entry.why && <Field label="Why">{entry.why}</Field>}
          {entry.previous && entry.previous.why !== entry.why && entry.previous.why && (
            <Field label="Why, before">
              <span className="entry-before">{entry.previous.why}</span>
            </Field>
          )}
          {entry.proof.length > 0 && (
            <div className="entry-proof">
              <div className="entry-label">Proof: what the agent ran, with the lines it cites marked</div>
              {entry.proof.map((p, i) => (
                <ProofCall key={`${p.call_id}:${i}`} proof={p} sessionId={entry.provenance.session_id} />
              ))}
            </div>
          )}
          {entry.rejected.length > 0 && (
            <Field label="Rejected">
              <ul>
                {entry.rejected.map((r) => (
                  <li key={r}>{r}</li>
                ))}
              </ul>
            </Field>
          )}
          {entry.evidence && <Field label="Evidence">{entry.evidence}</Field>}
          {entry.quote && (
            <Field label="Your words">
              “{entry.quote}”{' '}
              <span className="muted">
                {entry.quote_verified ? '(matches what you typed)' : '(not found in what you typed)'}
              </span>
            </Field>
          )}
          {entry.note && <Field label={entry.status === 'rejected' ? 'Rejected because' : 'Note'}>{entry.note}</Field>}
          {entry.supersedes && <Field label="Replaces">{entry.supersedes}</Field>}
          {entry.topics.length > 0 && <Field label="Topics">{entry.topics.join(', ')}</Field>}
          <Field label="Basis">
            {entry.basis === 'user_said' ? 'you said so' : entry.basis}, {entry.reversibility} to reverse
          </Field>
          <Field label="From">
            <SessionLink id={entry.provenance.session_id} />
            <span className="muted">
              {' '}
              · turn {entry.provenance.turn}
              {entry.provenance.branch ? ` · ${entry.provenance.branch}` : ''} · {timeAgo(entry.created_at)}
            </span>
          </Field>
        </div>
      )}
    </article>
  );
});

// ---- autonomy ----------------------------------------------------------------

/** `judgment/narrow/easy` in words. */
function classLabel(cls: string): string {
  const [basis, reach, undo] = cls.split('/');
  return [
    basis === 'evidence' ? 'backed by evidence' : 'judgment calls',
    reach === 'narrow' ? 'narrow scope' : 'project-wide',
    undo === 'easy' ? 'easy to undo' : 'costly to undo',
  ].join(', ');
}

function Offers({ classes, projectId }: { classes: BrainClass[]; projectId: string }) {
  const fail = useStore((s) => s.fail);
  return (
    <>
      {classes
        .filter((c) => c.offer)
        .map((c) => (
          <div className="brain-offer" key={c.class}>
            <div>
              You approved {c.approved} of {c.approved + c.rejected} proposals of this kind:{' '}
              <strong>{classLabel(c.class)}</strong>. Accept them without review from now on? You can undo any of them.
            </div>
            <div className="entry-actions">
              <button type="button" className="btn" onClick={() => api.brainPolicy(projectId, c.class, false).catch(fail)}>
                Keep reviewing
              </button>
              <button type="button" className="btn primary" onClick={() => api.brainPolicy(projectId, c.class, true).catch(fail)}>
                Accept automatically
              </button>
            </div>
          </div>
        ))}
    </>
  );
}

/** One brain setting the user turns on or off. By default, something they can let in without review. */
function Switch(props: {
  name: string;
  title: string;
  hint: string;
  on: boolean;
  set: (on: boolean) => void;
  /** What the badge says while it is on. */
  onBadge?: string;
  /** What the link that turns it on says. */
  turnOn?: string;
}) {
  return (
    <div className="brain-row" data-setting={props.name}>
      <div className="brain-row-main">
        <div>{props.title}</div>
        <div className="muted">{props.hint}</div>
      </div>
      <div className="brain-row-side">
        {props.on ? (
          <>
            <span className="badge badge-green">{props.onBadge ?? 'accepted automatically'}</span>
            <button type="button" className="link" onClick={() => props.set(false)}>
              Turn off
            </button>
          </>
        ) : (
          <button type="button" className="link" onClick={() => props.set(true)}>
            {props.turnOn ?? 'Accept automatically'}
          </button>
        )}
      </div>
    </div>
  );
}

function Autonomy(props: { classes: BrainClass[]; settings: BrainSettings; projectId: string }) {
  const { classes, settings, projectId } = props;
  const fail = useStore((s) => s.fail);
  const set = (c: BrainClass, auto: boolean) => api.brainPolicy(projectId, c.class, auto).catch(fail);
  const change = (patch: Partial<BrainSettings>) => api.brainSettings(projectId, { ...settings, ...patch }).catch(fail);
  return (
    <>
      <div className="brain-about">
        The brain is yours: people on this project who do not use Oak cannot read it. So agents cite its entries only
        to you, and keep entry IDs and mentions of the brain out of code, commits and pull requests, unless you let
        them here.
      </div>
      <Switch
        name="cite_publicly"
        on={settings.cite_publicly}
        set={(on) => change({ cite_publicly: on })}
        title="Cite the brain in code, commits and pull requests"
        hint="Turn on when everyone on this project uses Oak. Running sessions hear of a change with their next prompt."
        onBadge="cited publicly"
        turnOn="Allow"
      />
      <div className="brain-about">
        An agent can attach proof to a proposal: lines of tool output from its session. Oak finds the calls that printed
        them and shows each command and its output beside the entry. Proof shows what ran, not that the statement
        follows from it, so a proved entry waits for you unless you let it in here.
      </div>
      <Switch
        name="accept_proved"
        on={settings.accept_proved}
        set={(on) => change({ accept_proved: on })}
        title="Facts and findings that come with proof"
        hint="Only with a narrow scope, easy to undo, and overlapping nothing accepted. Decisions and constraints always wait for you."
      />
      <div className="brain-about">
        Every proposal says what it touches. What you see, your data and how work is done need your call. The rest
        are details: only how the code is arranged. They wait in the queue too, folded so you can approve a turn's
        worth in one go, unless you let them in here.
      </div>
      <Switch
        name="accept_details"
        on={settings.accept_details}
        set={(on) => change({ accept_details: on })}
        title="Details: only how the code is arranged"
        hint="Only with a narrow scope, easy to undo, and overlapping nothing accepted. Rules always wait for you. The agent says what is a detail, so look at what it let in now and then."
      />
      <div className="brain-about">
        A kind of proposal can skip review once you have approved nearly all of them: {classes[0]?.needed ?? 20} verdicts,
        95% approvals. What you say in your own words is always accepted. Anything costly to undo, project-wide judgment
        calls, and anything that overlaps an accepted entry always waits for you.
      </div>
      {classes.length === 0 && <div className="changes-empty">No verdicts yet.</div>}
      {classes.map((c) => {
        const total = c.approved + c.rejected;
        let state: ReactNode;
        if (!c.eligible) state = <span className="muted">always reviewed</span>;
        else if (c.enabled && c.earned) {
          state = (
            <>
              <span className="badge badge-green">accepted automatically</span>
              <button type="button" className="link" onClick={() => set(c, false)}>
                Turn off
              </button>
            </>
          );
        } else if (c.enabled) {
          state = (
            <>
              <span className="badge badge-accent">paused: approvals fell below 95%</span>
              <button type="button" className="link" onClick={() => set(c, false)}>
                Turn off
              </button>
            </>
          );
        } else if (c.earned) {
          state = (
            <button type="button" className="link" onClick={() => set(c, true)}>
              Accept automatically
            </button>
          );
        } else state = <span className="muted">reviewed</span>;
        return (
          <div className="brain-row" key={c.class} data-class={c.class}>
            <div className="brain-row-main">
              <div>{classLabel(c.class)}</div>
              <div className="muted">
                {c.approved} of {total} approved
                {c.eligible && total < c.needed ? ` · ${c.needed - total} more verdicts to qualify` : ''}
              </div>
            </div>
            <div className="brain-row-side">{state}</div>
          </div>
        );
      })}
    </>
  );
}

// ---- subjects ----------------------------------------------------------------

function SubjectRow({ subject, count, projectId }: { subject: BrainSubject; count: number; projectId: string }) {
  const fail = useStore((s) => s.fail);
  const setDialog = useStore((s) => s.setDialog);
  const [editing, setEditing] = useState(false);
  const [form, setForm] = useState({ name: '', description: '', paths: '', aliases: '', external: false });
  const start = () => {
    setForm({
      name: subject.name,
      description: subject.description,
      paths: subject.paths.join(', '),
      aliases: subject.aliases.join(', '),
      external: subject.external,
    });
    setEditing(true);
  };
  const save = () =>
    api
      .brainSubjectSave(projectId, subject.name, {
        name: form.name.trim(),
        description: form.description.trim(),
        paths: commas(form.paths),
        aliases: commas(form.aliases),
        external: form.external,
      })
      .then(() => setEditing(false))
      .catch(fail);
  const remove = () =>
    setDialog({
      type: 'confirm',
      title: `Remove ${subject.name}?`,
      body: `The subject is removed. Its ${count} ${count === 1 ? 'entry stays' : 'entries stay'}, untagged.`,
      action: 'Remove',
      danger: true,
      onConfirm: () => api.brainSubjectRemove(projectId, subject.name).catch(fail),
    });

  if (editing) {
    return (
      <div className="brain-row brain-row-form" data-subject={subject.name}>
        <div className="entry-form">
          <input
            className="input"
            value={form.name}
            placeholder="Name. Renaming to an existing subject merges them."
            onChange={(e) => setForm({ ...form, name: e.target.value })}
          />
          <input
            className="input"
            value={form.description}
            placeholder="One line saying what it is"
            onChange={(e) => setForm({ ...form, description: e.target.value })}
          />
          <input
            className="input mono"
            value={form.paths}
            placeholder="Paths or globs, comma separated"
            onChange={(e) => setForm({ ...form, paths: e.target.value })}
          />
          <input
            className="input"
            value={form.aliases}
            placeholder="Other names, comma separated"
            onChange={(e) => setForm({ ...form, aliases: e.target.value })}
          />
          <label className="brain-check">
            <input type="checkbox" checked={form.external} onChange={(e) => setForm({ ...form, external: e.target.checked })} />
            Its code is not in this project
          </label>
          <div className="entry-actions">
            <button type="button" className="btn" onClick={() => setEditing(false)}>
              Cancel
            </button>
            <button type="button" className="btn primary" disabled={!form.name.trim()} onClick={save}>
              Save
            </button>
          </div>
        </div>
      </div>
    );
  }
  return (
    <div className="brain-row" data-subject={subject.name}>
      <div className="brain-row-main">
        <div>
          <strong>{subject.name}</strong> {subject.external && <span className="badge">external</span>}{' '}
          <span className="muted">
            {count} {count === 1 ? 'entry' : 'entries'}
          </span>
        </div>
        <div className="muted">{subject.description}</div>
        {subject.paths.length > 0 && <div className="mono entry-scope">{subject.paths.join(', ')}</div>}
        {subject.aliases.length > 0 && <div className="muted">also: {subject.aliases.join(', ')}</div>}
      </div>
      <div className="brain-row-side">
        <IconButton title="Edit, rename or merge" onClick={start}>
          <Pencil size={13} />
        </IconButton>
        <IconButton title="Remove the subject" onClick={remove}>
          <Trash2 size={13} />
        </IconButton>
      </div>
    </div>
  );
}

// ---- review queue ------------------------------------------------------------

/** Entries grouped by the turn that proposed them, newest turn first. */
function byTurn(entries: BrainEntry[]): BrainEntry[][] {
  const groups = new Map<string, BrainEntry[]>();
  for (const e of entries) {
    const key = `${e.provenance.session_id}:${e.provenance.turn}`;
    groups.set(key, [...(groups.get(key) ?? []), e]);
  }
  return [...groups.values()].sort((a, b) => b[0].created_at - a[0].created_at);
}

/** Pending entries: first what needs the user's call, then the details, each grouped by turn. */
function ReviewQueue({ entries, projectId }: { entries: BrainEntry[]; projectId: string }) {
  const sessions = useStore((s) => s.app?.sessions);
  const fail = useStore((s) => s.fail);
  const root = useRef<HTMLDivElement>(null);
  const [cursor, setCursor] = useState<string | null>(null);
  const [command, setCommand] = useState<Command | null>(null);
  /** The entry the last command was for; the cursor may already have moved on. */
  const [target, setTarget] = useState<string | null>(null);
  const calls = useMemo(() => byTurn(entries.filter((e) => !isDetail(e))), [entries]);
  const details = useMemo(() => byTurn(entries.filter(isDetail)), [entries]);
  const order = useMemo(() => [...calls, ...details].flat().map((e) => e.id), [calls, details]);
  const selected = cursor && order.includes(cursor) ? cursor : null;

  useEffect(() => root.current?.focus(), []);

  const approveAll = async (group: BrainEntry[]) => {
    for (const e of group) await api.brainVerdict(projectId, e.id, true).catch(fail);
  };

  // Triage from the keyboard: j and k move, a approves, x rejects, t takes it up, e edits, r asks for a rewrite.
  const onKey = (e: React.KeyboardEvent) => {
    if ((e.target as HTMLElement).closest('input, textarea') || e.metaKey || e.ctrlKey || e.altKey) return;
    const at = selected ? order.indexOf(selected) : -1;
    const move = (to: number) => {
      const id = order[Math.min(Math.max(to, 0), order.length - 1)];
      if (id) setCursor(id);
    };
    const act = (action: Action) => {
      const id = selected ?? order[0];
      if (!id) return;
      // An approved entry leaves the queue: step to its neighbour first.
      if (action === 'approve') setCursor(order[order.indexOf(id) + 1] ?? order[order.indexOf(id) - 1] ?? null);
      else setCursor(id);
      setCommand({ action, n: Date.now() });
      setTarget(id);
    };
    switch (e.key) {
      case 'j':
      case 'ArrowDown':
        move(at + 1);
        break;
      case 'k':
      case 'ArrowUp':
        move(at < 0 ? 0 : at - 1);
        break;
      case 'a':
        act('approve');
        break;
      case 'x':
        act('reject');
        break;
      case 'e':
        act('edit');
        break;
      case 'r':
        act('revise');
        break;
      case 't':
        act('takeup');
        break;
      default:
        return;
    }
    e.preventDefault();
  };
  const section = (groups: BrainEntry[][], detail: boolean) =>
    groups.map((group) => {
      const { session_id, turn } = group[0].provenance;
      const title = sessions?.find((s) => s.id === session_id)?.title ?? 'A deleted session';
      return (
        <section className="brain-group" key={`${session_id}:${turn}`}>
          <div className="brain-group-head">
            <span className="brain-group-title" title={title}>
              {title}
            </span>
            <span className="muted">turn {turn}</span>
            <span className="spacer" />
            {/* A turn's details are approved together; a call is weighed on its own. */}
            {(detail || group.length > 1) && (
              <button type="button" className="link" onClick={() => void approveAll(group)}>
                {group.length > 1 ? `Approve all ${group.length}` : 'Approve'}
              </button>
            )}
          </div>
          {group.map((e) => (
            <Entry
              key={e.id}
              entry={e}
              projectId={projectId}
              // The brief is what there is to weigh. Without one, the reasoning has to stand in.
              startOpen={!e.brief}
              selected={e.id === selected}
              command={e.id === target ? command : null}
            />
          ))}
        </section>
      );
    });
  const count = (groups: BrainEntry[][]) => groups.reduce((n, group) => n + group.length, 0);
  return (
    <div className="brain-queue" ref={root} tabIndex={0} onKeyDown={onKey}>
      {calls.length > 0 && (
        <div className="brain-section" data-section="calls">
          <span className="brain-section-title">Needs your call</span>
          <span className="seg-count">{count(calls)}</span>
          <span className="muted">What you see, your data, or how work is done.</span>
        </div>
      )}
      {section(calls, false)}
      {details.length > 0 && (
        <div className="brain-section" data-section="details">
          <span className="brain-section-title">Details</span>
          <span className="seg-count">{count(details)}</span>
          <span className="muted">Only how the code is arranged. Nothing you see or keep changes.</span>
        </div>
      )}
      {section(details, true)}
      <div className="brain-hint">
        <kbd>j</kbd> <kbd>k</kbd> move · <kbd>a</kbd> approve · <kbd>x</kbd> reject · <kbd>t</kbd> take up ·{' '}
        <kbd>e</kbd> edit · <kbd>r</kbd> ask to reword
      </div>
    </div>
  );
}

/** What the node picked in the graph holds: the entry itself, or the entries it ties together. */
function GraphDetail({ node, brain, projectId }: { node: string | null; brain: BrainView; projectId: string }) {
  const hint = (
    <div className="brain-hint">
      Point at a node to read it, click it to open it here. Drag a node to move it, the background to pan, and scroll to
      zoom.
    </div>
  );
  if (!node) return hint;
  const entry = brain.entries.find((e) => e.id === node);
  if (entry) return <Entry key={entry.id} entry={entry} projectId={projectId} startOpen />;
  if (node === 'project') {
    return <div className="brain-about">The project. Its subjects hang off it, and so do entries that belong to no subject.</div>;
  }
  const key = node.slice(node.indexOf(':') + 1);
  let head: ReactNode;
  let tied: BrainEntry[];
  if (node.startsWith('subject:')) {
    const subject = brain.subjects.find((s) => s.name === key);
    if (!subject) return hint;
    tied = brain.entries.filter((e) => e.subjects.includes(key));
    head = <SubjectRow subject={subject} projectId={projectId} count={tied.length} />;
  } else if (node.startsWith('file:')) {
    tied = brain.entries.filter((e) => e.scope.includes(key));
    head = (
      <div className="brain-about">
        Entries that govern <span className="mono">{key}</span>
      </div>
    );
  } else {
    tied = brain.entries.filter((e) => e.provenance.session_id === key);
    head = (
      <div className="brain-about">
        Entries that came out of <SessionLink id={key} />
      </div>
    );
  }
  // What is in force first; what was turned down or replaced stays readable below it.
  const live = (e: BrainEntry) => e.status === 'pending' || e.status === 'accepted';
  const listed = tied.filter((e) => e.kind !== 'overview').sort((a, b) => Number(live(b)) - Number(live(a)) || b.created_at - a.created_at);
  return (
    <>
      {head}
      {listed.map((e) => (
        <Entry key={e.id} entry={e} projectId={projectId} startOpen={false} />
      ))}
    </>
  );
}

export function Brain({ session }: { session: Session }) {
  const projectId = session.project_id;
  const brain = useStore((s) => s.brains[projectId]);
  const project = useStore((s) => s.app?.projects.find((p) => p.id === projectId));
  const loadBrain = useStore((s) => s.loadBrain);
  const width = useStore((s) => s.changesWidth);
  const focused = useStore((s) => s.pane === 'changes');
  const setPrefs = useStore((s) => s.setPrefs);
  const enabled = useStore((s) => s.app?.settings.brain ?? true);
  const [picked, setPicked] = useState<Tab | null>(null);
  const [subject, setSubject] = useState('');
  /** The node picked in the graph. */
  const [node, setNode] = useState<string | null>(null);

  useEffect(() => {
    void loadBrain(projectId);
  }, [projectId]);

  const entries = useMemo(() => {
    const all = brain?.entries ?? [];
    const shown = subject ? all.filter((e) => e.subjects.includes(subject)) : all;
    return [...shown].sort((a, b) => b.created_at - a.created_at);
  }, [brain, subject]);
  const pending = entries.filter((e) => e.status === 'pending');
  // Entries that want a look come first: scope gone, then files changed, then automatic ones.
  const accepted = useMemo(() => {
    const rank = (e: BrainEntry) => (e.orphaned ? 0 : e.touched ? 1 : e.authority === 'auto' ? 2 : 3);
    return entries.filter((e) => e.status === 'accepted').sort((a, b) => rank(a) - rank(b));
  }, [entries]);
  const flagged = accepted.filter((e) => e.orphaned || e.touched).length;
  // Open on the queue when something waits, otherwise on the picture of what is known.
  const tab = picked ?? (pending.length || !entries.length ? 'review' : 'graph');
  const about = brain?.subjects.find((s) => s.name === subject);
  // Kept the same from one render to the next, or the graph would lay itself out again each time.
  const drawn = useMemo(() => (about ? [about] : (brain?.subjects ?? [])), [about, brain]);
  const classes = brain?.classes ?? [];
  const settings = brain?.settings ?? { accept_proved: false, accept_details: false, cite_publicly: false };

  const button = (value: Tab, label: string, count: number, alert = 0) => (
    <button type="button" className={`seg-btn ${tab === value ? 'on' : ''}`} onClick={() => setPicked(value)}>
      {label}
      {count > 0 && <span className="seg-count">{count}</span>}
      {alert > 0 && <span className="seg-alert" title={`${alert} want a look`} />}
    </button>
  );

  let body: ReactNode;
  if (!brain) {
    body = (
      <div className="changes-empty">
        <Spinner />
      </div>
    );
  } else if (tab === 'review') {
    body = pending.length ? (
      <ReviewQueue entries={pending} projectId={projectId} />
    ) : (
      <div className="changes-empty">
        Nothing waits for review. Agents propose entries as they work, and proposals land here.
      </div>
    );
  } else if (tab === 'graph') {
    body = entries.length ? (
      <>
        <BrainGraph
          entries={entries}
          subjects={drawn}
          projectName={project?.name ?? 'project'}
          selected={node}
          onSelect={setNode}
        />
        <GraphDetail node={node} brain={brain} projectId={projectId} />
      </>
    ) : (
      <div className="changes-empty">The brain is empty.</div>
    );
  } else if (tab === 'subjects') {
    body = brain.subjects.length ? (
      brain.subjects.map((s) => (
        <SubjectRow
          key={s.name}
          subject={s}
          projectId={projectId}
          count={brain.entries.filter((e) => e.subjects.includes(s.name)).length}
        />
      ))
    ) : (
      <div className="changes-empty">
        No subjects yet. Agents define one when they record something about a component or an external service.
      </div>
    );
  } else if (tab === 'autonomy') {
    body = <Autonomy classes={classes} settings={settings} projectId={projectId} />;
  } else {
    const list = tab === 'accepted' ? accepted : entries;
    body = list.length ? (
      list.map((e) => <Entry key={e.id} entry={e} projectId={projectId} startOpen={false} />)
    ) : (
      <div className="changes-empty">{tab === 'accepted' ? 'Nothing is accepted yet.' : 'The brain is empty.'}</div>
    );
  }

  const lists = tab === 'review' || tab === 'accepted' || tab === 'all';
  return (
    <aside className={`changes brain ${focused ? 'pane-on' : ''}`} style={{ width }} tabIndex={-1}>
      <div className="resize" onMouseDown={(e) => startResize(e, width, (w) => setPrefs({ changesWidth: w }))} />
      <header className="changes-head">
        <div className="seg">
          {button('review', 'Review', pending.length)}
          {button('graph', 'Graph', 0)}
          {button('accepted', 'Accepted', accepted.length, flagged)}
          {button('all', 'All', 0)}
        </div>
        <span className="spacer" />
        {(lists || tab === 'graph') && brain && brain.subjects.length > 0 && (
          <Picker
            title="Show one subject"
            value={subject}
            onChange={setSubject}
            options={[
              { value: '', label: 'All subjects' },
              ...brain.subjects.map((s) => ({ value: s.name, label: s.name, hint: s.description })),
            ]}
          />
        )}
        <IconButton title="Subjects" active={tab === 'subjects'} onClick={() => setPicked(tab === 'subjects' ? null : 'subjects')}>
          <Tags size={14} />
        </IconButton>
        <IconButton
          title="Brain settings: citing and what is accepted without review"
          active={tab === 'autonomy'}
          onClick={() => setPicked(tab === 'autonomy' ? null : 'autonomy')}
        >
          <SlidersHorizontal size={14} />
        </IconButton>
        <IconButton title="Hide the brain" hotkey="q" onClick={() => setPrefs(onlyPanel(null))}>
          <X size={14} />
        </IconButton>
      </header>
      <div className="brain-body" data-hints="brain">
        {!enabled && (
          <div className="brain-about">
            <strong>Turned off in Settings.</strong>
            Agents get no instructions about the brain and no tools for it. What it holds stays, and you can still review it.
          </div>
        )}
        {lists && (
          <div className="brain-about">
            {about ? (
              <>
                <strong>{about.name}</strong>
                {about.external && <span className="badge">external</span>} {about.description}
                {about.paths.length > 0 && <span className="mono entry-scope"> {about.paths.join(', ')}</span>}
              </>
            ) : (
              <>What agents know about {project?.name ?? 'this project'} beyond its code.</>
            )}
          </div>
        )}
        {/* Shown on every list: the queue is often empty by the time a class has earned it. */}
        {lists && <Offers classes={classes} projectId={projectId} />}
        {body}
      </div>
    </aside>
  );
}
