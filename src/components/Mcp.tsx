import { useCallback, useEffect, useRef, useState } from 'react';
import { RefreshCw } from 'lucide-react';
import { api } from '../api';
import { useSession, useStore } from '../store';
import type { McpAction, McpServerState } from '../types';
import { Modal, Spinner } from './ui';

/** How a server's status reads, and the colour of its mark. */
const STATUS: Record<string, [tone: string, label: string]> = {
  connected: ['ok', 'connected'],
  failed: ['bad', 'failed'],
  'needs-auth': ['warn', 'needs sign-in'],
  pending: ['wait', 'connecting'],
  disabled: ['off', 'turned off'],
};

/** A harness's reason as it reads on a line of its own: some end in a colon with nothing after it. */
const tidy = (reason: string) => reason.replace(/[\s:]+$/, '');

/** What did not happen, for the line that says why. */
function undone(action: McpAction): string {
  if (action.op === 'reconnect') return `${action.server} did not reconnect`;
  if (action.op === 'toggle') return `${action.server} could not be turned ${action.enabled ? 'on' : 'off'}`;
  return 'The servers could not be read';
}

/** How often servers that are still connecting are looked at again, and how many times. */
const AGAIN_MS = 1500;
const AGAIN_TIMES = 20;

function Server(props: { server: McpServerState; busy: boolean; frozen: boolean; run: (action: McpAction) => void }) {
  const { server, busy, frozen, run } = props;
  const [tone, label] = STATUS[server.status] ?? ['wait', server.status];
  const where = [server.scope, server.transport].filter(Boolean).join(' · ');
  const tools = server.tools.length;
  const off = server.status === 'disabled';
  return (
    <li className="mcp-row">
      <div className="mcp-line">
        <span className={`mcp-mark is-${tone}`} aria-hidden />
        <span className="mcp-name">{server.name}</span>
        {where && <span className="mcp-where">{where}</span>}
        <span className="spacer" />
        <span className="mcp-status">
          {busy ? <Spinner size={10} /> : label}
          {!busy && tools > 0 && (
            <span title={server.tools.join('\n')}>
              {' '}
              · {tools} {tools === 1 ? 'tool' : 'tools'}
            </span>
          )}
        </span>
        {!off && (
          <button
            type="button"
            className="btn"
            disabled={frozen || server.status === 'pending'}
            title="Close the connection to this server and make it again"
            onClick={() => run({ op: 'reconnect', server: server.name })}
          >
            Reconnect
          </button>
        )}
        <button
          type="button"
          className="btn"
          disabled={frozen}
          title={off ? 'Connect to this server and give the agent its tools' : "Take this server's tools from the agent, in this conversation"}
          onClick={() => run({ op: 'toggle', server: server.name, enabled: off })}
        >
          {off ? 'Turn on' : 'Turn off'}
        </button>
      </div>
      {server.error && <div className="mcp-error">{tidy(server.error)}</div>}
      {server.status === 'needs-auth' && (
        <div className="mcp-hint">Sign in to it from a terminal (the harness's own /mcp there), then reconnect it here.</div>
      )}
    </li>
  );
}

/**
 * The MCP servers of a conversation, as its harness has them: which are
 * connected, why one is not, and a way to connect to one again or turn it
 * off. It is what `/mcp` shows in the harness's terminal, which the harness
 * cannot show through Oak.
 */
export function McpDialog({ sessionId }: { sessionId: string }) {
  const session = useSession(sessionId);
  const asked = useStore((s) => s.views[sessionId]?.trust?.state === 'asked');
  const close = () => useStore.getState().setDialog(null);
  const [servers, setServers] = useState<McpServerState[] | null>(null);
  /** What went wrong: reading the servers, or the last change to one. */
  const [error, setError] = useState<string | null>(null);
  /** The server being changed, or '' while the servers are read. */
  const [busy, setBusy] = useState<string | null>(null);
  const looks = useRef(0);
  const here = useRef(true);
  useEffect(() => {
    here.current = true;
    return () => {
      here.current = false;
    };
  }, []);

  const run = useCallback(
    (action: McpAction) => {
      setBusy(action.op === 'list' ? '' : action.server);
      api
        .mcp(sessionId, action)
        .then(
          (answer) => {
            if (!here.current) return;
            setServers(answer.servers);
            setError(answer.error ? `${undone(action)}: ${tidy(answer.error)}` : null);
          },
          (e) => here.current && setError(typeof e === 'string' ? e : ((e as Error)?.message ?? String(e))),
        )
        .finally(() => here.current && setBusy(null));
    },
    [sessionId],
  );

  useEffect(() => run({ op: 'list' }), [run]);
  // A server that is still connecting settles by itself: look again until it has.
  useEffect(() => {
    if (busy !== null || !servers?.some((s) => s.status === 'pending') || looks.current >= AGAIN_TIMES) return;
    const timer = setTimeout(() => {
      looks.current += 1;
      run({ op: 'list' });
    }, AGAIN_MS);
    return () => clearTimeout(timer);
  }, [servers, busy, run]);

  if (!session) return null;
  return (
    <Modal title="MCP servers" onClose={close} width={620}>
      {asked && (
        <p className="modal-text">
          Part of this folder's setup is held back until you trust the folder. The question is in the conversation: answer it, and
          the agent starts again with the servers that failed for it.
        </p>
      )}
      {servers === null && !error && (
        <p className="modal-text mcp-reading">
          <Spinner size={11} /> Asking the harness…
        </p>
      )}
      {servers?.length === 0 && (
        <p className="modal-text">
          This conversation has no MCP servers. The harness reads them from the project's .mcp.json and from your own settings.
        </p>
      )}
      {servers && servers.length > 0 && (
        <ul className="mcp-list">
          {servers.map((server) => (
            <Server key={server.name} server={server} busy={busy === server.name} frozen={busy !== null && busy !== ''} run={run} />
          ))}
        </ul>
      )}
      {error && <p className="modal-text mcp-failed">{error}</p>}
      <div className="modal-actions">
        <button
          type="button"
          className="btn"
          disabled={busy !== null}
          title="Ask the harness again how its servers stand"
          onClick={() => {
            looks.current = 0;
            run({ op: 'list' });
          }}
        >
          <RefreshCw size={12} />
          Refresh
        </button>
        <span className="spacer" />
        <button type="button" className="btn primary" onClick={close}>
          Done
        </button>
      </div>
    </Modal>
  );
}
