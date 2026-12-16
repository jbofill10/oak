import { useEffect } from 'react';
import { installKeys } from './keys';
import { diffPaged, panelOf, sidebarShown, useSession, useStore } from './store';
import { Artifacts } from './components/Artifacts';
import { Brain } from './components/Brain';
import { Changes } from './components/Changes';
import { Chat } from './components/Chat';
import { Dialogs } from './components/Dialogs';
import { KeyBar } from './components/KeyBar';
import { Sidebar } from './components/Sidebar';
import { Spinner } from './components/ui';

export function App() {
  const activeId = useStore((s) => s.activeId);
  const session = useSession(activeId);
  const view = useStore((s) => (activeId ? s.views[activeId] : undefined));
  const status = useStore((s) => (activeId ? s.statuses[activeId] : undefined));
  const panel = useStore(panelOf);
  const toast = useStore((s) => s.toast);
  const ready = useStore((s) => s.app !== null);
  const pane = useStore((s) => s.pane);
  const insert = useStore((s) => s.insert);
  const sidebar = useStore(sidebarShown);
  // The diff view: the changes across the whole window, over the session on screen.
  const page = useStore(diffPaged) && !!session;

  useEffect(() => {
    void useStore.getState().init();
  }, []);
  useEffect(() => installKeys(), []);

  // Resolve the theme preference and keep following the system when asked to.
  const theme = useStore((s) => s.theme);
  useEffect(() => {
    const media = window.matchMedia('(prefers-color-scheme: dark)');
    const apply = () => {
      const appearance = theme === 'system' ? (media.matches ? 'dark' : 'light') : theme;
      document.documentElement.dataset.theme = appearance;
      useStore.setState({ appearance });
    };
    apply();
    media.addEventListener('change', apply);
    return () => media.removeEventListener('change', apply);
  }, [theme]);

  return (
    <div className={`app ${insert ? '' : 'nav'} ${sidebar ? '' : 'sidebar-off'} ${page ? 'diff-page' : ''}`}>
      <div className="panes">
        <Sidebar />
        <main className={`main ${pane === 'chat' ? 'pane-on' : ''}`} tabIndex={-1}>
          {session ? (
            // One frame per session: switching between its tabs keeps the header and the strip in place.
            <Chat key={session.tab_of ?? session.id} session={session} />
          ) : (
            <div className="welcome">
              {ready && (
                <>
                  <div className="welcome-title">Oak</div>
                  <div className="welcome-sub">Pick a session, or start one with + next to a project.</div>
                </>
              )}
            </div>
          )}
        </main>
        {session && view && panel === 'artifacts' && <Artifacts key={session.id} session={session} view={view} />}
        {session && panel === 'brain' && <Brain key={session.project_id} session={session} />}
        {session && view && panel === 'changes' && <Changes key={session.id} session={session} view={view} status={status} page={page} />}
        {/* The diff view keeps the window while the conversation it moved to loads. */}
        {session && !view && page && (
          <aside className="changes changes-page">
            <div className="changes-empty">
              <Spinner />
            </div>
          </aside>
        )}
      </div>
      <KeyBar />
      <Dialogs />
      {toast && (
        <div className="toast" role="alert" onClick={() => useStore.setState({ toast: null })}>
          {toast}
        </div>
      )}
    </div>
  );
}
