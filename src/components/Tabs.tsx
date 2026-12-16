import { useEffect, useRef, useState } from 'react';
import { Archive, ArchiveRestore, Check, ChevronDown, Plus, Trash2, X } from 'lucide-react';
import { api } from '../api';
import { focusPane } from '../keys';
import { useStore, useTabs } from '../store';
import type { Client, Session } from '../types';
import { timeAgo } from '../lib/format';
import { clientsFor } from '../lib/hosts';
import { startedHint, tabLabel, tabStarted } from '../lib/tabs';
import { IconButton, NameInput, StatusIcon } from './ui';

/**
 * One tab of the strip. `n` is its place among the tabs in use, or 0 for a tab
 * that was put away and is only on screen to be read.
 */
function Tab(props: { tab: Session; n: number; active: boolean; closable: boolean; clients: Client[]; showClient: boolean }) {
  const { tab, n, active, closable, clients } = props;
  const status = useStore((s) => s.statuses[tab.id]);
  const open = useStore((s) => s.open);
  const closeTab = useStore((s) => s.closeTab);
  const fail = useStore((s) => s.fail);
  const [editing, setEditing] = useState(false);

  const archived = !!tab.tab_archived_at;
  const label = tabLabel(tab, clients);
  const client = clients.find((c) => c.id === tab.client_id)?.name;
  const about = [label, client !== label && client, archived && 'archived', n > 0 && n <= 9 && `Ctrl+${n}`].filter(Boolean).join(' · ');
  // Under it, what this conversation was started for.
  const hint = [about, startedHint(tabStarted(tab))].filter(Boolean).join('\n\n');
  // A tab that was never used has nothing to keep, so closing it just removes it.
  const closes = tab.turn_count ? 'Archive tab: put it away, keeping everything' : 'Close tab';
  return (
    <div
      className={`chat-tab ${active ? 'is-on' : ''} ${archived ? 'is-archived' : ''}`}
      role="tab"
      aria-selected={active}
      title={editing ? undefined : hint}
      data-tab={tab.id}
      onClick={() => !editing && !active && void open(tab.id)}
      onDoubleClick={() => setEditing(true)}
      onAuxClick={(e) => e.button === 1 && closable && closeTab(tab.id)}
    >
      {archived ? <Archive size={11} className="chat-tab-away" /> : <StatusIcon status={status} size={11} />}
      {editing ? (
        <NameInput
          className="chat-tab-edit"
          value={label}
          onSave={(title) => api.renameTab(tab.id, title).catch(fail)}
          onClose={() => setEditing(false)}
        />
      ) : (
        <>
          <span className="chat-tab-label">{label}</span>
          {props.showClient && tab.tab_title && client && <span className="chat-tab-client">{client}</span>}
        </>
      )}
      {archived && !editing && (
        <button
          type="button"
          className="chat-tab-close"
          title="Unarchive: back among the session's tabs"
          aria-label={`Unarchive ${label}`}
          onClick={(e) => {
            e.stopPropagation();
            api.unarchiveTab(tab.id).catch(fail);
          }}
        >
          <ArchiveRestore size={11} />
        </button>
      )}
      {closable && !editing && (
        <button
          type="button"
          className="chat-tab-close"
          title={`${closes} (x)`}
          aria-label={`${tab.turn_count ? 'Archive' : 'Close'} ${label}`}
          data-hotkey={active ? 'x' : undefined}
          onClick={(e) => {
            e.stopPropagation();
            closeTab(tab.id);
          }}
        >
          <X size={11} />
        </button>
      )}
    </div>
  );
}

/** The plus at the end of the strip, and with several clients the list to pick one from. */
function AddTab({ session, clients }: { session: Session; clients: Client[] }) {
  const newTab = useStore((s) => s.newTab);
  const [menu, setMenu] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!menu) return;
    const away = (e: MouseEvent) => {
      if (!box.current?.contains(e.target as Node)) setMenu(false);
    };
    const key = (e: KeyboardEvent) => e.key === 'Escape' && setMenu(false);
    window.addEventListener('mousedown', away);
    window.addEventListener('keydown', key);
    return () => {
      window.removeEventListener('mousedown', away);
      window.removeEventListener('keydown', key);
    };
  }, [menu]);

  const own = clients.find((c) => c.id === session.client_id);
  return (
    <div className="chat-tab-add" ref={box}>
      <button
        type="button"
        className="icon-btn"
        title={`New tab${own ? ` on ${own.name}` : ''}: another conversation in this session, working in the same place (Ctrl+T)`}
        aria-label="New tab"
        onClick={() => void newTab(session.id, session.client_id)}
      >
        <Plus size={14} />
      </button>
      {clients.length > 1 && (
        <button
          type="button"
          className="icon-btn chat-tab-with"
          title="New tab on another client"
          aria-label="New tab on another client"
          aria-expanded={menu}
          onClick={() => setMenu((on) => !on)}
        >
          <ChevronDown size={12} />
        </button>
      )}
      {menu && (
        <div className="menu" role="menu" aria-label="New tab on">
          {clients.map((c) => (
            <button
              type="button"
              key={c.id}
              role="menuitem"
              className="menu-item"
              onClick={() => {
                setMenu(false);
                void newTab(session.id, c.id);
              }}
            >
              <span className="menu-check">{c.id === session.client_id && <Check size={12} />}</span>
              <span className="menu-label">{c.name}</span>
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

/**
 * The session's tabs that were put away, behind one button at the end of the
 * strip. It works as the archive of sessions does: open one to read it, bring
 * it back, or delete it. The list has its own keys while it is open.
 */
function TabArchive({ tabs, clients, activeId }: { tabs: Session[]; clients: Client[]; activeId: string }) {
  const [open, setOpen] = useState(false);
  const openTab = useStore((s) => s.open);
  const deleteTab = useStore((s) => s.deleteTab);
  const fail = useStore((s) => s.fail);
  const box = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const away = (e: MouseEvent) => {
      if (!box.current?.contains(e.target as Node)) setOpen(false);
    };
    window.addEventListener('mousedown', away);
    // The list takes the keyboard, on its first tab.
    (list.current?.querySelector<HTMLElement>('[data-archived]') ?? list.current)?.focus({ preventScroll: true });
    return () => window.removeEventListener('mousedown', away);
  }, [open]);

  const close = () => {
    setOpen(false);
    button.current?.focus({ preventScroll: true });
  };
  const read = (tab: Session) => {
    setOpen(false);
    // Reading, not typing: a message would bring it back.
    void openTab(tab.id, false);
    setTimeout(() => focusPane('chat'), 0);
  };
  const unarchive = (tab: Session) => api.unarchiveTab(tab.id).catch(fail);

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    // While the list is open, plain keys are its own and not the conversation's.
    e.stopPropagation();
    const rows = Array.from(list.current?.querySelectorAll<HTMLElement>('[data-archived]') ?? []);
    const at = rows.indexOf(document.activeElement as HTMLElement);
    const tab = tabs.find((t) => t.id === rows[at]?.dataset.archived);
    const step = e.key === 'ArrowDown' || e.key === 'j' ? 1 : e.key === 'ArrowUp' || e.key === 'k' ? -1 : 0;
    if (e.key === 'Escape' || e.key === 'q') close();
    else if (step && rows.length) rows[Math.min(Math.max(at + step, 0), rows.length - 1)].focus();
    else if (e.key === 'Enter' && tab) read(tab);
    else if (e.key === 'u' && tab) {
      // The row goes back to the strip, so the cursor moves to the one after it.
      (rows[at + 1] ?? rows[at - 1] ?? list.current)?.focus();
      void unarchive(tab);
    } else return;
    e.preventDefault();
  };

  const sorted = [...tabs].sort((a, b) => (b.tab_archived_at ?? 0) - (a.tab_archived_at ?? 0));
  return (
    <div className="archive chat-tabs-archive" ref={box}>
      <button
        ref={button}
        type="button"
        className={`icon-btn archive-btn ${open ? 'active' : ''}`}
        title="Archived tabs of this session (A)"
        aria-label="Archived tabs of this session"
        aria-expanded={open}
        data-hotkey="A"
        onClick={() => setOpen((o) => !o)}
      >
        <Archive size={14} />
        <span className="archive-count">{tabs.length}</span>
      </button>
      {open && (
        <div className="archive-menu" role="menu" aria-label="Archived tabs" ref={list} tabIndex={-1} onKeyDown={onKeyDown}>
          <div className="archive-about">Tabs put away, with everything kept. Open one to read it; a message brings it back.</div>
          {sorted.map((tab) => {
            const label = tabLabel(tab, clients);
            return (
              <div
                className={`archived-row ${tab.id === activeId ? 'active' : ''}`}
                key={tab.id}
                role="menuitem"
                tabIndex={0}
                data-archived={tab.id}
                onClick={() => read(tab)}
                title={label}
              >
                <span className="archived-title">{label}</span>
                <span className="archived-when" title={`Archived ${new Date(tab.tab_archived_at ?? 0).toLocaleString()}`}>
                  {timeAgo(tab.tab_archived_at ?? 0)}
                </span>
                <IconButton
                  title="Unarchive: back among the tabs (u)"
                  className="archived-act"
                  onClick={(e) => {
                    e.stopPropagation();
                    void unarchive(tab);
                  }}
                >
                  <ArchiveRestore size={12} />
                </IconButton>
                <IconButton
                  title="Delete the tab and its conversation"
                  className="archived-act"
                  onClick={(e) => {
                    e.stopPropagation();
                    setOpen(false);
                    deleteTab(tab.id);
                  }}
                >
                  <Trash2 size={12} />
                </IconButton>
              </div>
            );
          })}
          <div className="archive-keys">
            <kbd>Enter</kbd> read <kbd>u</kbd> unarchive <kbd>Esc</kbd> close
          </div>
        </div>
      )}
    </div>
  );
}

/**
 * The conversations of a session, side by side. Each tab is an agent of its
 * own working in the session's worktree; the plus adds one. Closing a tab
 * archives it: it leaves the strip for the list behind the button at its end.
 */
export function TabStrip({ session }: { session: Session }) {
  const tabs = useTabs(session);
  const clients = useStore((s) => s.app?.clients);
  const app = useStore((s) => s.app);
  const list = useRef<HTMLDivElement>(null);
  const inUse = tabs.filter((t) => !t.tab_archived_at);
  const archived = tabs.filter((t) => t.tab_archived_at);
  // An archived tab is in the strip only while it is the one being read.
  const shown = tabs.filter((t) => !t.tab_archived_at || t.id === session.id);
  // The tab on screen stays in view when the strip is too full to show them
  // all: after a switch, and when the strip narrows as a panel opens beside it.
  useEffect(() => {
    const el = list.current;
    if (!el) return;
    const show = () => el.querySelector('.chat-tab.is-on')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    show();
    const resized = new ResizeObserver(show);
    resized.observe(el);
    return () => resized.disconnect();
  }, [session.id, shown.length]);
  if (!clients) return null;
  // Which client a tab runs on is worth the room only when they differ.
  const mixed = new Set(shown.map((t) => t.client_id)).size > 1;
  return (
    <div className="chat-tabs">
      <div className="chat-tabs-list" role="tablist" aria-label="Conversations in this session" ref={list} data-hints="tabs">
        {shown.map((tab) => (
          <Tab
            key={tab.id}
            tab={tab}
            n={inUse.indexOf(tab) + 1}
            active={tab.id === session.id}
            closable={!tab.tab_archived_at && inUse.length > 1}
            clients={clients}
            showClient={mixed}
          />
        ))}
      </div>
      {/* Every tab works where the session does, so on a client of that machine. */}
      <AddTab session={session} clients={clientsFor(app, session.project_id)} />
      <span className="spacer" />
      {archived.length > 0 && <TabArchive tabs={archived} clients={clients} activeId={session.id} />}
    </div>
  );
}
