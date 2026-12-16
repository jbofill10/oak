import { useEffect, useRef, useState, type ReactNode } from 'react';
import {
  Check,
  ChevronDown,
  CircleCheck,
  CircleQuestionMark,
  ClipboardCheck,
  CornerDownLeft,
  Hourglass,
  LoaderCircle,
  Moon,
  ShieldAlert,
  type LucideIcon,
} from 'lucide-react';
import { useStore } from '../store';
import type { Status } from '../types';

export function Spinner({ size = 12 }: { size?: number }) {
  return <span className="spinner" style={{ width: size, height: size }} aria-label="working" />;
}

/** How a session is doing, as an icon: asleep, ready, at work, or waiting on the user, and for what. */
export function StatusIcon({ status, size = 13 }: { status: Status | undefined; size?: number }) {
  const [Icon, tone, label] = statusLook(status);
  return (
    <span className={`status-icon is-${tone}`} title={label} aria-label={label} style={{ width: size + 1 }}>
      <Icon size={size} strokeWidth={2.2} className={tone === 'working' ? 'is-spinning' : undefined} />
    </span>
  );
}

function statusLook(status: Status | undefined): [LucideIcon, string, string] {
  const state = status?.state ?? 'offline';
  if (state === 'awaiting') {
    if (status?.ask === 'question') return [CircleQuestionMark, 'asking', 'has a question for you'];
    if (status?.ask === 'plan') return [ClipboardCheck, 'asking', 'has a plan for you to approve'];
    return [ShieldAlert, 'asking', 'asks permission'];
  }
  if (state === 'running') return [LoaderCircle, 'working', 'working'];
  // Background tasks keep running between turns; show that as work, not rest.
  if (status && status.background > 0) return [Hourglass, 'background', 'working in the background'];
  if (state === 'idle') return [CircleCheck, 'ready', 'ready'];
  return [Moon, 'asleep', 'asleep'];
}

export function Stats({ add, del }: { add: number; del: number }) {
  if (!add && !del) return null;
  return (
    <span className="stats">
      {add > 0 && <span className="add">+{add}</span>}
      {del > 0 && <span className="del">−{del}</span>}
    </span>
  );
}

/** Key caps, as in "Ctrl P". */
export function Keys({ caps }: { caps: string[] }) {
  return (
    <span className="keys">
      {caps.map((cap, i) => (
        <kbd key={i}>{cap}</kbd>
      ))}
    </span>
  );
}

/**
 * The key that presses a button, as a small key cap after its label. It is
 * for the few buttons that have a label and the room: the answers to a
 * prompt, a dialog's action. Toolbar and icon buttons name their key in the
 * tooltip and the key bar instead.
 *
 * The cap is dimmed while the key would not reach the button: another pane
 * has the keyboard, or a text field does. A key that works `anywhere` is
 * never dimmed.
 */
export function Cap({ k, anywhere }: { k: string; anywhere?: boolean }) {
  return (
    <kbd className={`cap ${anywhere ? 'cap-anywhere' : ''}`} aria-hidden>
      {k}
    </kbd>
  );
}

/** On the button Enter presses from anywhere in a form: the key's arrow. */
export function EnterMark() {
  return <CornerDownLeft size={12} strokeWidth={2.4} className="btn-enter" aria-hidden />;
}

export function IconButton(props: {
  title: string;
  onClick?: (e: React.MouseEvent) => void;
  active?: boolean;
  disabled?: boolean;
  className?: string;
  /** Key that presses this button while its pane has the keyboard. */
  hotkey?: string;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      className={`icon-btn ${props.active ? 'active' : ''} ${props.className ?? ''}`}
      title={props.hotkey ? `${props.title} (${props.hotkey})` : props.title}
      aria-label={props.title}
      data-hotkey={props.hotkey}
      disabled={props.disabled}
      onClick={props.onClick}
    >
      {props.children}
    </button>
  );
}

/**
 * Whether Enter belongs to the control the keyboard is on: a new line in a
 * text area, a press of a button. A choice is one of a set, like a radio
 * button, where Enter is the form's and Space picks.
 */
function keepsEnter(el: EventTarget | null): boolean {
  return el instanceof HTMLElement && (el.isContentEditable || el.matches('textarea, a[href], button:not(.choice)'));
}

/** The controls of a dialog that Tab stops at, in the order they come. */
function tabStops(box: HTMLElement): HTMLElement[] {
  return Array.from(box.querySelectorAll<HTMLElement>('a[href], button, input, select, textarea, [tabindex]')).filter(
    (el) => el.tabIndex >= 0 && !el.matches(':disabled') && el.getClientRects().length > 0 && getComputedStyle(el).visibility !== 'hidden',
  );
}

/**
 * A dialog over the window. Escape closes it. With `onEnter`, Enter does what
 * the dialog is for from anywhere in it, unless the control under the keyboard
 * has its own use for the key. With the keys that stand in for the mouse
 * turned on, Tab goes round the dialog's controls and never out of it.
 */
export function Modal(props: { title: string; onClose: () => void; onEnter?: () => void; children: ReactNode; width?: number }) {
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    // Unless a field of the dialog asked for the keyboard, the dialog takes it:
    // a key pressed now is not for whatever had it underneath.
    if (!box.current?.contains(document.activeElement)) box.current?.focus({ preventScroll: true });
  }, []);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.stopPropagation();
        props.onClose();
      }
    };
    window.addEventListener('keydown', onKey, true);
    return () => window.removeEventListener('keydown', onKey, true);
  }, [props.onClose]);
  useEffect(() => {
    // On the way up, so a field that used the key itself has already said so.
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Tab' || e.defaultPrevented || e.ctrlKey || e.altKey || e.metaKey || !useStore.getState().mouseless) return;
      const stops = box.current ? tabStops(box.current) : [];
      if (!stops.length) return;
      // The move is made here rather than left to the engine: some stop only at fields, and all would go on to the page underneath.
      e.preventDefault();
      const at = stops.indexOf(document.activeElement as HTMLElement);
      const next = stops[e.shiftKey ? (at <= 0 ? stops.length - 1 : at - 1) : (at + 1) % stops.length];
      next.focus();
      // As Tab does on its own: what a field holds is selected, ready to be typed over.
      if (next instanceof HTMLInputElement) next.select();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);
  useEffect(() => {
    if (!props.onEnter) return;
    // On the way up, so a field that used the key itself has already said so.
    const onKey = (e: KeyboardEvent) => {
      // 229 is the Enter that ends an input method's composition in WebKit. A held key is not a second press.
      if (e.key !== 'Enter' || e.defaultPrevented || e.isComposing || e.keyCode === 229 || e.repeat) return;
      if (keepsEnter(e.target)) return;
      e.preventDefault();
      props.onEnter?.();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [props.onEnter]);
  return (
    <div className="overlay" onMouseDown={(e) => e.target === e.currentTarget && props.onClose()}>
      <div className="modal" role="dialog" aria-label={props.title} tabIndex={-1} ref={box} style={{ width: props.width ?? 460 }}>
        <div className="modal-title">{props.title}</div>
        {props.children}
      </div>
    </div>
  );
}

/** Inline editor for a name. Enter or leaving the field saves, Escape cancels. */
export function NameInput(props: {
  value: string;
  className?: string;
  onSave: (value: string) => void;
  onClose: () => void;
}) {
  const ref = useRef<HTMLInputElement>(null);
  const done = useRef(false);
  useEffect(() => ref.current?.select(), []);
  const finish = (save: boolean) => {
    // Closing unmounts the field, which can fire a second blur.
    if (done.current) return;
    done.current = true;
    const value = ref.current?.value.trim();
    props.onClose();
    if (save && value && value !== props.value) props.onSave(value);
  };
  return (
    <input
      ref={ref}
      className={props.className}
      defaultValue={props.value}
      spellCheck={false}
      onBlur={() => finish(true)}
      onClick={(e) => e.stopPropagation()}
      onDoubleClick={(e) => e.stopPropagation()}
      onKeyDown={(e) => {
        e.stopPropagation();
        if (e.key === 'Enter') finish(true);
        if (e.key === 'Escape') finish(false);
      }}
    />
  );
}

export interface Option {
  value: string;
  label: string;
  hint?: string;
}

/** Compact dropdown that opens upward or downward depending on `up`. */
export function Picker(props: {
  value: string | undefined;
  options: Option[];
  onChange: (value: string) => void;
  placeholder?: string;
  up?: boolean;
  title?: string;
  icon?: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const close = (e: MouseEvent) => {
      if (!ref.current?.contains(e.target as Node)) setOpen(false);
    };
    const key = (e: KeyboardEvent) => e.key === 'Escape' && setOpen(false);
    window.addEventListener('mousedown', close);
    window.addEventListener('keydown', key);
    return () => {
      window.removeEventListener('mousedown', close);
      window.removeEventListener('keydown', key);
    };
  }, [open]);
  const current = props.options.find((o) => o.value === props.value);
  return (
    <div className="picker" ref={ref}>
      <button type="button" className="picker-btn" title={props.title} onClick={() => setOpen((o) => !o)}>
        {props.icon}
        <span>{current?.label ?? props.placeholder ?? props.value ?? ''}</span>
        <ChevronDown size={12} />
      </button>
      {open && (
        <div className={`menu ${props.up ? 'menu-up' : ''}`} role="listbox">
          {props.options.map((o) => (
            <button
              type="button"
              key={o.value}
              role="option"
              aria-selected={o.value === props.value}
              className="menu-item"
              onClick={() => {
                setOpen(false);
                if (o.value !== props.value) props.onChange(o.value);
              }}
            >
              <span className="menu-check">{o.value === props.value && <Check size={12} />}</span>
              <span className="menu-label">
                {o.label}
                {o.hint && <span className="menu-hint">{o.hint}</span>}
              </span>
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
