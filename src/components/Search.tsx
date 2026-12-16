import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { FilePen, Search as SearchIcon, Sparkles, SquareTerminal, User } from 'lucide-react';
import { api } from '../api';
import { compose, focusPane, type Command } from '../keys';
import { useStore } from '../store';
import type { Project, SearchHit, Session, SessionHits, Status } from '../types';
import { commands } from '../lib/commands';
import { relPath, timeAgo } from '../lib/format';
import { groupStatus, lastUsed, rootOf, tabLabel, tabsOf } from '../lib/tabs';
import { Keys, Spinner, StatusIcon } from './ui';

/**
 * A session, or one of its tabs when the tab itself was found: by its own
 * name or by something said in it. `session` is the conversation a row opens.
 */
type Row =
  | { key: string; kind: 'session'; session: Session; project?: Project; more: number; tab?: string; status?: Status; used: number; said: boolean; archived: boolean }
  | { key: string; kind: 'hit'; session: Session; hit: SearchHit }
  | { key: string; kind: 'command'; command: Command };

const ICON = { user: User, assistant: Sparkles, command: SquareTerminal, file: FilePen };
const WHO = { user: 'You said', assistant: 'Reply', command: 'Command', file: 'Edited file' };
/** A prompt you wrote says more about a session than a command it ran. */
const WEIGHT = { user: 3, assistant: 2, command: 1, file: 1 };

function marked(text: string, terms: string[]): ReactNode {
  if (!terms.length) return text;
  const words = terms.map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'));
  // Splitting on a captured group leaves the matches at the odd positions.
  return text.split(new RegExp(`(${words.join('|')})`, 'gi')).map((part, i) => (i % 2 ? <mark key={i}>{part}</mark> : part));
}

/**
 * Jump to a session by name, or by something that was said in it. Names match
 * as you type; conversation text comes from the backend a beat later.
 *
 * With the keys that stand in for the mouse turned on, a ">" in front makes
 * what is typed the name of a command to run. `commands` starts it that way.
 */
export function SearchBox(props: { commands?: boolean }) {
  const app = useStore((s) => s.app);
  const statuses = useStore((s) => s.statuses);
  const activeId = useStore((s) => s.activeId);
  const mouseless = useStore((s) => s.mouseless);
  const [query, setQuery] = useState(mouseless && props.commands ? '>' : '');
  const [found, setFound] = useState<{ query: string; hits: SessionHits[] }>({ query: '', hits: [] });
  const [picked, setPicked] = useState<string | null>(null);
  const list = useRef<HTMLDivElement>(null);
  const close = () => useStore.getState().setDialog(null);

  const commanding = mouseless && query.startsWith('>');
  const text = (commanding ? query.slice(1) : query).trim();
  const terms = useMemo(() => text.toLowerCase().split(/\s+/).filter(Boolean), [text]);
  // Listed once, as the window was before this box covered it.
  const listed = useMemo(() => (commanding ? commands() : []), [commanding]);

  useEffect(() => {
    // The name of a command is not looked for in the conversations.
    if (commanding) return;
    let stale = false;
    // One letter matches nearly everything. The empty search still runs: it reads the logs ahead of the first real one.
    const ask = text.length < 2 ? '' : text;
    const timer = setTimeout(() => {
      api.search(ask).then(
        (hits) => !stale && setFound({ query: text, hits }),
        (e) => !stale && useStore.getState().fail(e),
      );
    }, ask ? 120 : 0);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [text, commanding]);

  const rows = useMemo(() => {
    if (commanding) {
      return listed
        .filter((c) => terms.every((t) => `${c.where} ${c.name}`.toLowerCase().includes(t)))
        .map((command, i): Row => ({ key: `>${i}`, kind: 'command', command }));
    }
    const hits = new Map(found.hits.map((h) => [h.session_id, h]));
    const all = app?.sessions ?? [];
    const groups = all
      .map((session) => {
        const project = app?.projects.find((p) => p.id === session.project_id);
        const tabs = session.tab_of ? [session] : tabsOf(all, session.id);
        // A session goes by its title, project and branch. A tab goes by its
        // own name only, so naming a session lists it once and not per tab.
        const tab = session.tab_of ? tabLabel(session, app?.clients ?? []) : undefined;
        const name = (tab ?? `${session.title} ${project?.name ?? ''} ${session.worktree?.branch ?? ''} ${session.discovery ? 'discovery' : ''} ${session.tab_title ?? ''}`).toLowerCase();
        const named = terms.every((t) => name.includes(t)) && (!tab || terms.length > 0);
        const said = terms.length ? hits.get(session.id) : undefined;
        const status = groupStatus(tabs.map((t) => statuses[t.id]));
        const state = status?.state;
        // With nothing typed, what needs you comes first, then what is working.
        const rank = terms.length
          ? (named ? 10 : 0) + Math.max(0, ...(said?.hits ?? []).map((h) => WEIGHT[h.role]))
          : state === 'awaiting'
            ? 2
            : state === 'running'
              ? 1
              : 0;
        // Put away as a session, or as a tab of one still in use.
        const archived = !!session.archived_at || (!!tab && !!session.tab_archived_at);
        return { session, project, named, said, rank, tab, status, archived, used: lastUsed(tabs) };
      })
      .filter((g) => g.named || g.said)
      // Archived sessions and tabs are found like any other, after the ones in use.
      .sort((a, b) => b.rank - a.rank || Number(a.archived) - Number(b.archived) || b.used - a.used);
    const out: Row[] = [];
    for (const g of groups.slice(0, 40)) {
      const shown = g.said?.hits ?? [];
      out.push({
        key: g.session.id,
        kind: 'session',
        session: g.session,
        project: g.project,
        more: (g.said?.total ?? 0) - shown.length,
        tab: g.tab,
        status: g.status,
        used: g.used,
        said: !!g.said,
        archived: g.archived,
      });
      shown.forEach((hit, i) => out.push({ key: `${g.session.id}:${i}`, kind: 'hit', session: g.session, hit }));
    }
    return out;
  }, [app, statuses, terms, found, commanding, listed]);

  // Until something is picked the cursor sits on the first result, or with
  // nothing typed on the first session other than the one already open.
  const onScreen = rootOf(app?.sessions ?? [], activeId)?.id;
  let at = rows.findIndex((r) => r.key === picked);
  if (at < 0) at = terms.length ? 0 : Math.max(0, rows.findIndex((r) => r.kind !== 'command' && r.session.id !== onScreen));

  useEffect(() => {
    list.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' });
  }, [at, rows]);

  const choose = (row: Row) => {
    const s = useStore.getState();
    s.setDialog(null);
    if (row.kind === 'command') {
      // Once the keyboard is back where it was: a key's command acts on what is under it.
      setTimeout(row.command.run, 0);
      return;
    }
    if (s.collapsed[row.session.project_id]) s.toggleProject(row.session.project_id);
    if (row.kind === 'hit') {
      // Land on the message, reading rather than typing.
      useStore.setState({
        jump: { sessionId: row.session.id, seq: row.hit.seq, tool: row.hit.tool, terms, nonce: Date.now() },
      });
      void s.open(row.session.id, false);
      setTimeout(() => focusPane('chat'), 0);
    } else {
      // A session found by its name opens on the tab it was left on. Found by
      // what was said in it, or as a tab, it opens on that conversation.
      if (row.tab || row.said) void s.open(row.session.id);
      else void s.openSession(row.session.id);
      setTimeout(compose, 0);
    }
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    const ctrl = e.ctrlKey && !e.altKey && !e.shiftKey;
    const down = e.key === 'ArrowDown' || (e.key === 'Tab' && !e.shiftKey) || (ctrl && (e.key === 'n' || e.key === 'j'));
    const up = e.key === 'ArrowUp' || (e.key === 'Tab' && e.shiftKey) || (ctrl && (e.key === 'p' || e.key === 'k'));
    if (down || up) {
      e.preventDefault();
      if (rows.length) setPicked(rows[(at + (down ? 1 : -1) + rows.length) % rows.length].key);
    } else if (e.key === 'Enter') {
      e.preventDefault();
      if (rows[at]) choose(rows[at]);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      close();
    }
  };

  const waiting = !commanding && text.length >= 2 && found.query !== text;
  return (
    <div className="overlay" onMouseDown={(e) => e.target === e.currentTarget && close()}>
      <div className="palette" role="dialog" aria-label="Search">
        <div className="palette-input">
          <SearchIcon size={15} />
          <input
            autoFocus
            value={query}
            placeholder={mouseless ? 'Search sessions and what was said in them, or > for a command' : 'Search sessions and what was said in them'}
            spellCheck={false}
            onChange={(e) => {
              setQuery(e.target.value);
              setPicked(null);
            }}
            onKeyDown={onKeyDown}
          />
          {waiting && <Spinner size={11} />}
        </div>
        <div className="palette-list" role="listbox" ref={list} data-hints="results">
          {rows.map((row, i) => {
            const pick = {
              role: 'option',
              'aria-selected': i === at,
              onMouseMove: () => setPicked(row.key),
              // Keep the cursor in the search field.
              onMouseDown: (e: React.MouseEvent) => {
                e.preventDefault();
                choose(row);
              },
            };
            if (row.kind === 'command') {
              return (
                <div key={row.key} className="palette-row" {...pick}>
                  <span className="palette-title">{marked(row.command.name, terms)}</span>
                  <span className="palette-where">{marked(row.command.where, terms)}</span>
                  <span className="spacer" />
                  {row.command.caps.length > 0 && <Keys caps={row.command.caps} />}
                </div>
              );
            }
            if (row.kind === 'session') {
              const branch = row.session.worktree?.branch;
              return (
                <div key={row.key} className="palette-row" {...pick}>
                  <StatusIcon status={row.status} size={12} />
                  <span className="palette-title">
                    {row.tab ? row.session.title : marked(row.session.title, terms)}
                    {row.tab && <span className="palette-tab"> › {marked(row.tab, terms)}</span>}
                  </span>
                  <span className="palette-where">
                    {marked(row.project?.name ?? '', terms)}
                    {branch && <> · {marked(branch, terms)}</>}
                    {row.session.discovery && <> · {marked('discovery', terms)}</>}
                  </span>
                  <span className="spacer" />
                  {row.archived && <span className="badge">archived</span>}
                  {(row.tab ? row.session.id === activeId : row.session.id === onScreen) && <span className="badge">open</span>}
                  {row.more > 0 && <span className="palette-meta">+{row.more} more</span>}
                  <span className="palette-meta">{timeAgo(row.used)}</span>
                </div>
              );
            }
            const Icon = ICON[row.hit.role];
            const whole = !row.hit.snippet.startsWith('…');
            const snippet = row.hit.role === 'file' && whole ? relPath(row.hit.snippet, row.session.cwd, app?.home) : row.hit.snippet;
            return (
              <div key={row.key} className="palette-row palette-hit" title={WHO[row.hit.role]} {...pick}>
                <Icon size={12} />
                <span className={`palette-snippet ${row.hit.role === 'command' || row.hit.role === 'file' ? 'mono' : ''}`}>
                  {marked(snippet, terms)}
                </span>
                {row.hit.turn > 0 && <span className="palette-meta">turn {row.hit.turn}</span>}
              </div>
            );
          })}
          {!rows.length && (
            <div className="palette-empty">
              {commanding ? 'No command by that name.' : waiting ? 'Searching…' : terms.length ? 'Nothing found.' : 'No sessions yet.'}
            </div>
          )}
        </div>
        <div className="palette-foot">
          <span>
            <Keys caps={['↑', '↓']} /> move
          </span>
          <span>
            <Keys caps={['Enter']} /> {commanding ? 'run' : 'open'}
          </span>
          {mouseless && !commanding && (
            <span>
              <Keys caps={['>']} /> commands
            </span>
          )}
          <span>
            <Keys caps={['Esc']} /> close
          </span>
        </div>
      </div>
    </div>
  );
}
