import { useEffect } from 'react';
import { BINDS, GROUPS, barBinds, bound, keycaps, placeOf, type When } from '../keys';
import { diffPaged, useStore } from '../store';
import { openTabs } from '../lib/tabs';
import { Keys, Modal } from './ui';

const PLACE: Partial<Record<When, string>> = {
  sidebar: 'sessions',
  chat: 'conversation',
  queue: 'queue',
  changes: 'changes',
  brain: 'brain',
  artifacts: 'artifacts',
};

/** The strip along the bottom: where the keyboard is and the keys that matter there. */
export function KeyBar() {
  const place = useStore(placeOf);
  const insert = useStore((s) => s.insert);
  const dialog = useStore((s) => s.dialog?.type);
  const setDialog = useStore((s) => s.setDialog);
  const hints = useStore((s) => s.hinting);
  // Some keys are only there while the keys that stand in for the mouse are turned on.
  useStore((s) => s.mouseless);
  // Some keys are only offered while a turn runs or a request waits, or with an artifact open.
  useStore((s) => (s.activeId ? s.statuses[s.activeId] : undefined));
  useStore((s) => (s.activeId ? s.shown[s.activeId] : undefined));
  // The subagent keys come with the Subagents tab, which a conversation gets with its first subagent.
  useStore((s) => (s.activeId ? s.lens[s.activeId] : undefined));
  useStore((s) => (s.activeId ? s.agentShown[s.activeId] : undefined));
  useStore((s) => (s.activeId ? (s.views[s.activeId]?.agents.length ?? 0) > 0 : false));
  // The queue's keys are offered once the conversation on screen has something queued.
  useStore((s) => (s.activeId ? (s.views[s.activeId]?.queue.items.length ?? 0) > 0 : false));
  // The sidebar's key is offered while a conversation is up: without one the sidebar stays.
  useStore((s) => !!s.activeId);
  // In the diff view the changes are the page, and the conversation's keys are down to the dock's.
  const page = useStore(diffPaged);
  // The tab keys are offered once the session on screen has tabs to move between.
  useStore((s) => (s.activeId ? openTabs(s.app?.sessions ?? [], s.activeId).length : 0));
  return (
    <footer className="keybar">
      <span className="keybar-mode">{hints ? 'hints' : dialog === 'search' ? 'search' : dialog ? 'dialog' : insert ? 'typing' : page && place === 'changes' ? 'diff view' : PLACE[place]}</span>
      <div className="keybar-keys">
        {barBinds(place, insert, dialog, hints).map((b) => (
          <span className="keybar-item" key={`${b.when}:${b.keys[0]}`} title={b.label}>
            <Keys caps={keycaps(b)} />
            {b.bar}
          </span>
        ))}
      </div>
      {!dialog && !hints && (
        <button type="button" className="keybar-all" title="Show every key" onClick={() => setDialog({ type: 'keys' })}>
          <Keys caps={insert ? ['Ctrl', '/'] : ['?']} />
          all keys
        </button>
      )}
    </footer>
  );
}

/** Every key, grouped by where it works. */
export function KeysDialog() {
  const close = () => useStore.getState().setDialog(null);
  // The keys of an experiment are listed while it is on, and a group with none of its keys is left out.
  const groups = GROUPS.map((group) => ({ ...group, binds: BINDS.filter((b) => b.when === group.when && bound(b)) })).filter((g) => g.binds.length);
  useEffect(() => {
    // The key that opened the sheet also puts it away.
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== '?' && !(e.ctrlKey && e.key === '/')) return;
      e.preventDefault();
      close();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);
  return (
    <Modal title="Keys" onClose={close} width={1000}>
      <p className="modal-text">
        Plain keys work while you are navigating. From a text field, press <Keys caps={['Esc']} /> first; the{' '}
        <Keys caps={['Ctrl']} /> keys work everywhere.
      </p>
      <div className="keys-sheet">
        {groups.map((group) => (
          <section key={group.when}>
            <h3>{group.title}</h3>
            {group.binds.map((b, i) => (
              // The same keys can mean two things in one place, depending on what is up there.
              <div className="keys-row" key={`${i}:${b.keys.join(' ')}`}>
                <Keys caps={keycaps(b)} />
                <span>{b.label}</span>
              </div>
            ))}
          </section>
        ))}
      </div>
    </Modal>
  );
}
