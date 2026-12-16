import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { ArrowUp, CodeXml, CornerDownRight, Gauge, ListPlus, Shield, Square, X } from 'lucide-react';
import { api } from '../api';
import { queueEnter } from '../keys';
import { useInfo, useKind, useStore } from '../store';
import type { Session, SlashCommand, Status, View } from '../types';
import { MODES, effortChoices, effortLabel, findModel, modelLabel } from '../lib/modes';
import { refLabel, refNote, refTitle, withRefs, type CodeRef } from '../lib/refs';
import { QueueTray } from './Queue';
import { Picker, type Option } from './ui';

const NO_REFS: CodeRef[] = [];

function matchCommands(commands: SlashCommand[], query: string): SlashCommand[] {
  const q = query.toLowerCase();
  const starts: SlashCommand[] = [];
  const contains: SlashCommand[] = [];
  for (const c of commands) {
    const names = [c.name, ...(c.aliases ?? [])].map((n) => n.toLowerCase());
    if (names.some((n) => n.startsWith(q))) starts.push(c);
    else if (names.some((n) => n.includes(q))) contains.push(c);
  }
  return [...starts, ...contains].slice(0, 8);
}

export function Composer({ session, view, status }: { session: Session; view: View; status: Status | undefined }) {
  const info = useInfo(session);
  const kind = useKind(session);
  const draft = useStore((s) => s.drafts[session.id] ?? '');
  const setDraft = useStore((s) => s.setDraft);
  // Lines picked in a diff. They go out with the message, under what is typed.
  const refs = useStore((s) => s.refs[session.id]) ?? NO_REFS;
  const setRefs = useStore((s) => s.setRefs);
  const send = useStore((s) => s.send);
  const enqueue = useStore((s) => s.enqueue);
  const fail = useStore((s) => s.fail);
  const sendKey = useStore((s) => s.sendKey);
  const ref = useRef<HTMLTextAreaElement>(null);
  const [pick, setPick] = useState(0);
  const [menuOff, setMenuOff] = useState(false);

  const running = status?.state === 'running' || status?.state === 'awaiting';

  // Take the cursor when the session comes on screen, unless the keyboard is navigating.
  useEffect(() => {
    if (useStore.getState().compose) ref.current?.focus();
  }, [session.id]);

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight, 260)}px`;
  }, [draft, session.id]);

  // The slash menu is open while the draft is a bare "/command" with no arguments yet.
  const slash = /^\/([\w:.-]*)$/.exec(draft);
  const matches = useMemo(
    () => (slash && !menuOff ? matchCommands(info?.commands ?? [], slash[1]) : []),
    [slash?.[1], menuOff, info?.commands],
  );
  useEffect(() => setPick(0), [slash?.[1]]);
  useEffect(() => {
    if (!slash) setMenuOff(false);
  }, [!!slash]);

  const complete = (c: SlashCommand) => {
    setDraft(session.id, `/${c.name} `);
    ref.current?.focus();
  };

  /**
   * While a turn runs a message is queued for when it ends, unless `steer`
   * puts it into the running turn now. Otherwise it is sent.
   */
  const submit = (steer = false) => {
    const words = draft.trim();
    // Over this protocol the harness answers a bare /mcp with a count and a pointer to its
    // terminal, so Oak shows the servers itself. With arguments the command is the harness's.
    if (kind === 'claude' && words === '/mcp' && !refs.length) {
      setDraft(session.id, '');
      useStore.getState().setDialog({ type: 'mcp', sessionId: session.id });
      return;
    }
    const text = withRefs(words, refs);
    if (!text) return;
    setDraft(session.id, '');
    setRefs(session.id, []);
    const go = running && !steer ? enqueue : send;
    // A message that did not go through waits in the composer as it was, references and all.
    go(session.id, text).catch(() => {
      setDraft(session.id, words);
      setRefs(session.id, refs);
    });
  };

  // There is something to send: words, or lines picked in a diff.
  const typed = !!draft.trim() || refs.length > 0;
  const waiting = view.queue.items;
  /** With nothing typed, "now" is for the message at the head of the queue: into the running turn, or as a prompt. */
  const sendNext = () => {
    if (waiting.length) api.queue(session.id, { op: 'steer', item: waiting[0].id }).catch(fail);
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (matches.length) {
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault();
        const step = e.key === 'ArrowDown' ? 1 : -1;
        setPick((p) => (p + step + matches.length) % matches.length);
        return;
      }
      if (e.key === 'Tab' || (e.key === 'Enter' && !e.shiftKey)) {
        e.preventDefault();
        complete(matches[pick] ?? matches[0]);
        return;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        setMenuOff(true);
        return;
      }
    }
    // Backspace with nothing typed takes the last reference off.
    if (e.key === 'Backspace' && !draft && refs.length) {
      e.preventDefault();
      setRefs(session.id, refs.slice(0, -1));
      return;
    }
    // Up from an empty composer is the queue above it, on the message nearest by.
    if (e.key === 'ArrowUp' && !draft && waiting.length && !e.shiftKey && !e.altKey && !e.ctrlKey && !e.metaKey) {
      e.preventDefault();
      queueEnter(true);
      return;
    }
    // Escape is left alone: it stops typing and hands the keyboard to navigation.
    // With "mod-enter", a plain Enter is a new line and Ctrl/Cmd+Enter sends.
    // Alt+Enter steers the running turn with the message, in either. With
    // nothing typed it sends the next queued message now instead.
    if (e.key !== 'Enter' || e.nativeEvent.isComposing) return;
    if (e.altKey) {
      e.preventDefault();
      // A held key does not go through the queue.
      if (typed) submit(true);
      else if (!e.repeat) sendNext();
      return;
    }
    const sends = sendKey === 'mod-enter' ? e.ctrlKey || e.metaKey : !e.shiftKey;
    if (sends) {
      e.preventDefault();
      submit();
    }
  };

  const models: Option[] = useMemo(
    () => (info?.models ?? []).map((m) => ({ value: m.value, label: modelLabel(m), hint: m.description })),
    [info?.models],
  );
  // The session record is kept current by the backend, including changes the
  // harness makes mid-turn. The view only knows what the log's last init said.
  // The harness reports a resolved id; show it under the alias the user would pick.
  const liveModel = session.model ?? view.meta.model ?? undefined;
  const current = useMemo(() => findModel(info, session, liveModel), [info?.models, session.model, liveModel]);
  const modelValue = current?.value ?? (liveModel ? undefined : 'default');
  // What the harness says it runs at, else what Oak will ask for when it starts.
  const effort = session.effort_applied ?? session.effort ?? undefined;
  const efforts = useMemo(() => {
    // A model the harness lists without effort support has nothing to pick.
    if (current && !current.supportsEffort) return [];
    const list = effortChoices(kind, current);
    return !effort || list.some((o) => o.value === effort) ? list : [...list, { value: effort, label: effortLabel(effort) }];
  }, [kind, current, effort]);
  const known = MODES[kind] ?? MODES.claude;
  const mode = session.permission_mode ?? view.meta.permissionMode ?? known[0].value;
  const modes = known.some((m) => m.value === mode) ? known : [...known, { value: mode, label: mode }];
  const hasCommands = (info?.commands?.length ?? 0) > 0;

  const sendKeys = sendKey === 'mod-enter' ? 'ctrl+enter' : 'enter';

  return (
    <>
      <QueueTray sessionId={session.id} queue={view.queue} running={running} />
      <div className="composer">
        {matches.length > 0 && (
          <div className="slash-menu" role="listbox">
            {matches.map((c, i) => (
              <button
                type="button"
                key={c.name}
                role="option"
                aria-selected={i === pick}
                className={`slash-item ${i === pick ? 'active' : ''}`}
                onMouseEnter={() => setPick(i)}
                onMouseDown={(e) => {
                  e.preventDefault();
                  complete(c);
                }}
              >
                <span className="slash-name">
                  /{c.name}
                  {c.argumentHint && <span className="slash-arg"> {c.argumentHint}</span>}
                </span>
                <span className="slash-desc">{c.description}</span>
              </button>
            ))}
          </div>
        )}
        <div className="composer-box">
          {refs.length > 0 && (
            <div className="composer-refs" data-hints="refs">
              {refs.map((picked, i) => (
                <span key={`${picked.path}:${picked.kind}:${picked.start}-${picked.end}:${i}`} className="ref-chip" title={refTitle(picked)}>
                  <CodeXml size={11} />
                  <span className="ref-chip-name">{refLabel(picked)}</span>
                  {refNote(picked) && <span className="ref-chip-note">{refNote(picked)}</span>}
                  <button
                    type="button"
                    className="ref-chip-drop"
                    aria-label={`Take off the reference to ${refLabel(picked)}`}
                    title="Take this reference off the message"
                    onClick={() => {
                      setRefs(session.id, refs.filter((_, at) => at !== i));
                      ref.current?.focus();
                    }}
                  >
                    <X size={11} />
                  </button>
                </span>
              ))}
            </div>
          )}
          <textarea
            ref={ref}
            rows={1}
            value={draft}
            placeholder={
              running
                ? 'Queue a follow-up for when this turn ends, or steer it with Alt+Enter'
                : session.worktree_pending
                  ? 'Describe the work. The branch is named from it.'
                  : hasCommands
                    ? 'Ask for something, or type / for commands'
                    : 'Ask for something'
            }
            onChange={(e) => setDraft(session.id, e.target.value)}
            onKeyDown={onKeyDown}
            spellCheck={false}
          />
          <div className="composer-bar">
            {models.length > 0 && (
              <Picker
                up
                title="Model"
                value={modelValue}
                placeholder={liveModel ?? 'Model'}
                options={models}
                onChange={(m) => api.setModel(session.id, m).catch(fail)}
              />
            )}
            {efforts.length > 0 && (
              <Picker
                up
                title="Effort"
                icon={<Gauge size={12} />}
                value={effort}
                placeholder="Effort"
                options={efforts}
                onChange={(e) => api.setEffort(session.id, e).catch(fail)}
              />
            )}
            <Picker
              up
              title="Permission mode"
              icon={<Shield size={12} />}
              value={mode}
              options={modes}
              onChange={(m) => api.setPermissionMode(session.id, m).catch(fail)}
            />
            <span className="composer-hint">
              {running
                ? typed
                  ? `${sendKeys} queues · alt+enter steers`
                  : waiting.length
                    ? '↑ queue · alt+enter sends the next now'
                    : 'ctrl+c to interrupt'
                : waiting.length && !typed
                  ? '↑ queue · alt+enter sends the next'
                  : sendKey === 'mod-enter'
                    ? 'ctrl+enter to send'
                    : ''}
            </span>
            {running ? (
              <>
                {typed && (
                  <>
                    <button
                      type="button"
                      className="send steer"
                      title="Steer: send into the running turn now (Alt+Enter)"
                      onClick={() => submit(true)}
                    >
                      <CornerDownRight size={14} />
                    </button>
                    <button type="button" className="send" title={`Queue for when this turn ends (${sendKeys})`} onClick={() => submit()}>
                      <ListPlus size={15} />
                    </button>
                  </>
                )}
                <button type="button" className="send stop" title="Interrupt (Ctrl+C)" onClick={() => api.interrupt(session.id).catch(fail)}>
                  <Square size={12} fill="currentColor" />
                </button>
              </>
            ) : (
              <button type="button" className="send" title="Send" disabled={!typed} onClick={() => submit()}>
                <ArrowUp size={15} />
              </button>
            )}
          </div>
        </div>
      </div>
    </>
  );
}
