// The messages queued in a conversation, above its composer: what goes out
// next, whether the queue is paused and why, and what can be done with each.
//
// The keyboard reaches them as well: with its cursor on a message, that
// message's buttons and the queue's own each answer to a key (keys.ts).

import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { ArrowUp, CornerDownRight, ListOrdered, Pause, Pencil, Play, SkipForward, X } from 'lucide-react';
import { api } from '../api';
import { queueDone } from '../keys';
import { startSort } from '../lib/sortable';
import { useStore } from '../store';
import type { HoldReason, QueueAction, Queued, QueueView } from '../types';
import { Cap, IconButton } from './ui';

const PAUSED: Record<HoldReason, string> = {
  paused: 'Paused',
  interrupted: 'Paused because the turn was interrupted',
  failed: 'Paused because the turn failed',
  exited: 'Paused because the agent stopped mid-turn',
};

/** The message a drag moved, and where to: the one whose removal leaves both orders the same. */
export function movedIn(before: string[], after: string[]): { id: string; index: number } | null {
  for (const id of before) {
    const index = after.indexOf(id);
    if (index < 0 || index === before.indexOf(id)) continue;
    const rest = (list: string[]) => list.filter((x) => x !== id).join('\n');
    if (rest(before) === rest(after)) return { id, index };
  }
  return null;
}

const rowOf = (id: string) => document.querySelector<HTMLElement>(`.queue-item[data-queued=${JSON.stringify(id)}]`);

/**
 * Keeps the keyboard's cursor in the queue while the queue changes under it.
 * When the message it is on goes out or is removed, the cursor moves to the
 * neighbour, and when that was the last one the keyboard goes back where it
 * came into the queue from.
 */
function useQueueCursor(sessionId: string, ids: string[]) {
  const at = useStore((s) => s.queueAt);
  /** The conversation the cursor was last seen in, and its place in that queue. */
  const seen = useRef({ sessionId, index: 0 });
  const order = ids.join('\n');
  useLayoutEffect(() => {
    const drop = () => useStore.setState({ queueAt: null });
    const cursor = useStore.getState().queueAt;
    const moved = seen.current.sessionId !== sessionId;
    seen.current.sessionId = sessionId;
    if (!cursor) return;
    // Another conversation came on screen: its queue is not where the keyboard was.
    if (moved) return drop();
    const index = ids.indexOf(cursor);
    if (index >= 0) {
      seen.current.index = index;
      // A message put in another place can lose the keyboard on the way.
      if (document.activeElement === document.body) rowOf(cursor)?.focus({ preventScroll: true });
      return;
    }
    const next = ids[Math.min(seen.current.index, ids.length - 1)];
    // A dialog over the queue keeps the keyboard; it is just no longer on a message.
    if (useStore.getState().dialog) drop();
    else if (next) rowOf(next)?.focus({ preventScroll: true });
    else queueDone();
  }, [at, order, sessionId]);
  // The queue going away with its conversation leaves no message for the keyboard to be on.
  useLayoutEffect(
    () => () => {
      if (useStore.getState().queueAt) useStore.setState({ queueAt: null });
    },
    [],
  );
}

export function QueueTray({ sessionId, queue, running }: { sessionId: string; queue: QueueView; running: boolean }) {
  const fail = useStore((s) => s.fail);
  const [editing, setEditing] = useState<string | null>(null);
  const [clearing, setClearing] = useState(false);
  // A message on its way out or off the queue is not sent or removed again by a second press.
  const leaving = useRef(new Set<string>());
  const act = (action: QueueAction) => {
    const item = action.op === 'steer' || action.op === 'now' || action.op === 'remove' ? action.item : null;
    if (item && leaving.current.has(item)) return Promise.resolve();
    if (item) leaving.current.add(item);
    return api
      .queue(sessionId, action)
      .catch(fail)
      .finally(() => item && leaving.current.delete(item));
  };
  useQueueCursor(
    sessionId,
    queue.items.map((q) => q.id),
  );

  // "Clear" asks once more; the question goes away when left alone.
  useEffect(() => {
    if (!clearing) return;
    const t = setTimeout(() => setClearing(false), 3000);
    return () => clearTimeout(t);
  }, [clearing]);
  useEffect(() => setEditing(null), [sessionId]);

  const { items, held } = queue;
  if (!items.length) return null;

  const state = held ? PAUSED[held] : running ? 'Next one goes when this turn ends' : 'Waiting to be sent';
  const ids = items.map((q) => q.id);

  return (
    <div className={`queue ${held ? 'is-held' : ''}`} aria-label="Queued messages">
      <div className="queue-head">
        <ListOrdered size={12} />
        <span className="queue-count" title="q puts the keyboard on the queued messages, and takes it back off">
          {items.length} queued
          <Cap k="q" />
        </span>
        <span className="queue-state">{state}</span>
        <span className="queue-tools">
          {held || !running ? (
            <button
              type="button"
              className="queue-btn"
              data-hotkey="p"
              title={`${running ? 'Send the next one when this turn ends' : 'Send the next one now'} (p)`}
              onClick={() => act({ op: 'hold', held: false })}
            >
              <Play size={11} />
              {running ? 'Resume' : 'Send next'}
            </button>
          ) : (
            <button
              type="button"
              className="queue-btn"
              data-hotkey="p"
              title="Keep them here when this turn ends (p)"
              onClick={() => act({ op: 'hold', held: true })}
            >
              <Pause size={11} />
              Pause
            </button>
          )}
          <button
            type="button"
            className={`queue-btn ${clearing ? 'is-danger' : ''}`}
            data-hotkey="X"
            title="Remove every queued message (X, twice)"
            onClick={() => {
              if (!clearing) return setClearing(true);
              setClearing(false);
              act({ op: 'clear' });
            }}
          >
            {clearing ? `Remove all ${items.length}?` : 'Clear'}
          </button>
        </span>
      </div>
      <ol className="queue-list">
        {items.map((q, i) => (
          <QueueRow
            key={q.id}
            item={q}
            n={i + 1}
            next={i === 0 && !held}
            running={running}
            editing={editing === q.id}
            onEdit={(on) => setEditing(on ? q.id : null)}
            onSort={(e) =>
              editing !== q.id &&
              startSort(e, 'data-queued', (order) => {
                const moved = movedIn(ids, order);
                if (moved) act({ op: 'move', item: moved.id, index: moved.index });
              })
            }
            act={act}
          />
        ))}
      </ol>
    </div>
  );
}

function QueueRow(props: {
  item: Queued;
  n: number;
  next: boolean;
  running: boolean;
  editing: boolean;
  onEdit: (on: boolean) => void;
  onSort: (e: React.PointerEvent<HTMLLIElement>) => void;
  act: (action: QueueAction) => Promise<unknown>;
}) {
  const { item, running, editing, act } = props;
  const row = useRef<HTMLLIElement>(null);
  return (
    <li
      ref={row}
      className={`queue-item ${props.next ? 'is-next' : ''} ${editing ? 'is-editing' : ''}`}
      data-queued={item.id}
      // The keyboard's cursor in the queue is focus on one of its messages.
      tabIndex={0}
      onPointerDown={props.onSort}
      onDoubleClick={() => !editing && props.onEdit(true)}
    >
      <span className="queue-n" title={props.next ? 'Goes next' : undefined}>
        {props.n}
      </span>
      {editing ? (
        <QueueEdit
          text={item.text}
          onDone={(text, keyed) => {
            props.onEdit(false);
            if (text !== null && text.trim() && text.trim() !== item.text) act({ op: 'edit', item: item.id, text });
            // An edit ended from the keyboard leaves it nowhere; it goes back on the message.
            if (keyed) setTimeout(() => document.activeElement === document.body && row.current?.focus({ preventScroll: true }), 0);
          }}
        />
      ) : (
        <div className="queue-text" title={item.text}>
          {item.text}
        </div>
      )}
      {!editing && (
        <span className="queue-actions">
          {running ? (
            <>
              <IconButton
                title="Steer: send it into the running turn now"
                hotkey="Enter"
                onClick={() => act({ op: 'steer', item: item.id })}
              >
                <CornerDownRight size={13} />
              </IconButton>
              <IconButton title="Interrupt the turn and send this instead" hotkey="!" onClick={() => act({ op: 'now', item: item.id })}>
                <SkipForward size={13} />
              </IconButton>
            </>
          ) : (
            <IconButton title="Send it now" hotkey="Enter" onClick={() => act({ op: 'steer', item: item.id })}>
              <ArrowUp size={13} />
            </IconButton>
          )}
          <IconButton title="Edit, or double-click" hotkey="e" onClick={() => props.onEdit(true)}>
            <Pencil size={12} />
          </IconButton>
          <IconButton title="Remove from the queue" hotkey="x" onClick={() => act({ op: 'remove', item: item.id })}>
            <X size={13} />
          </IconButton>
        </span>
      )}
    </li>
  );
}

/**
 * A queued message being edited in place. Enter keeps the change and Escape
 * drops it, both `keyed`; leaving the field keeps it too.
 */
function QueueEdit({ text, onDone }: { text: string; onDone: (text: string | null, keyed: boolean) => void }) {
  const [value, setValue] = useState(text);
  const ref = useRef<HTMLTextAreaElement>(null);
  const done = useRef(false);
  const finish = (result: string | null, keyed = false) => {
    if (done.current) return;
    done.current = true;
    onDone(result, keyed);
  };
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    el.focus();
    el.setSelectionRange(el.value.length, el.value.length);
  }, []);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight, 200)}px`;
  }, [value]);
  return (
    <textarea
      ref={ref}
      className="queue-input"
      rows={1}
      value={value}
      spellCheck={false}
      onChange={(e) => setValue(e.target.value)}
      onBlur={() => finish(value)}
      onKeyDown={(e) => {
        if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
          e.preventDefault();
          finish(value, true);
        } else if (e.key === 'Escape') {
          // Leaves the field for the message it is in, not for the conversation.
          e.preventDefault();
          e.stopPropagation();
          finish(null, true);
        }
      }}
    />
  );
}
