import { memo, useState, type ReactNode } from 'react';
import {
  Bot,
  Brain,
  ChevronRight,
  CircleHelp,
  FilePen,
  FilePlus,
  FileText,
  Globe,
  ListTodo,
  Map as MapIcon,
  Plug,
  Search,
  Shapes,
  Sparkles,
  Terminal,
  Wrench,
} from 'lucide-react';
import { useStore } from '../store';
import type { FileChange, Item, ToolItem } from '../types';
import { agentWorked } from '../lib/agents';
import { describe, EDIT_TOOLS, type ToolIcon } from '../lib/tools';
import { changePatch, duration, editPatch, relPath, resultImages, resultText } from '../lib/format';
import { PatchView, SnippetDiff } from './Diff';
import { AgentText, Markdown } from './Markdown';
import { Spinner, Stats } from './ui';

export const ICONS: Record<ToolIcon, typeof Terminal> = {
  terminal: Terminal,
  read: FileText,
  edit: FilePen,
  create: FilePlus,
  search: Search,
  web: Globe,
  agent: Bot,
  todo: ListTodo,
  question: CircleHelp,
  plan: MapIcon,
  skill: Sparkles,
  brain: Brain,
  plug: Plug,
  tool: Wrench,
};

const MAX_LINES = 60;

function Output({ text, error }: { text: string; error?: boolean }) {
  const [all, setAll] = useState(false);
  if (!text.trim()) return null;
  const lines = text.replace(/\n+$/, '').split('\n');
  const clipped = !all && lines.length > MAX_LINES;
  return (
    <div className={`tool-output ${error ? 'is-error' : ''}`}>
      <pre>{clipped ? lines.slice(0, MAX_LINES).join('\n') : lines.join('\n')}</pre>
      {clipped && (
        <button type="button" className="link" onClick={() => setAll(true)}>
          Show all {lines.length} lines
        </button>
      )}
    </div>
  );
}

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="tool-field">
      <div className="tool-label">{label}</div>
      {children}
    </div>
  );
}

/** The diff an edit tool made, or will make if it has not run yet. */
export function EditPreview({ name, input, structured, cwd, home }: {
  name: string;
  input: any;
  structured?: any;
  cwd?: string;
  home?: string;
}) {
  if (name === 'Patch') {
    const changes: FileChange[] = Array.isArray(input?.changes) ? input.changes : [];
    const patch = changes.map((c) => changePatch(c, relPath(c.path, cwd, home))).join('');
    return patch ? <PatchView patch={patch} header={changes.length > 1} /> : null;
  }
  const file = relPath(input?.file_path ?? input?.notebook_path ?? structured?.filePath, cwd, home) || 'file';
  if (structured && (Array.isArray(structured.structuredPatch) || structured.type === 'create')) {
    const hunks = Array.isArray(structured.structuredPatch) ? structured.structuredPatch : [];
    const created = structured.type === 'create' || (structured.originalFile === null && !hunks.length);
    const patch = editPatch({ toolId: '', path: file, created, hunks, content: structured.content ?? input?.content }, file);
    if (patch) return <PatchView patch={patch} />;
  }
  if (name === 'Write') return <SnippetDiff name={file} before="" after={String(input?.content ?? '')} />;
  if (name === 'MultiEdit' && Array.isArray(input?.edits)) {
    return (
      <>
        {input.edits.map((e: any, i: number) => (
          <SnippetDiff key={i} name={file} before={String(e.old_string ?? '')} after={String(e.new_string ?? '')} />
        ))}
      </>
    );
  }
  if (name === 'NotebookEdit') return <SnippetDiff name={file} before="" after={String(input?.new_source ?? '')} />;
  return <SnippetDiff name={file} before={String(input?.old_string ?? '')} after={String(input?.new_string ?? '')} />;
}

/** What a tool call was given and what came back. Without `renderItems`, an agent's own steps are left out. */
export function ToolBody({ tool, cwd, home, renderItems }: Omit<Props, 'renderItems'> & Partial<Pick<Props, 'renderItems'>>) {
  const i = tool.input ?? {};
  const text = resultText(tool.result);
  const failed = tool.status === 'error' || tool.status === 'denied';
  const images = resultImages(tool.result);

  if (EDIT_TOOLS.has(tool.name)) {
    return (
      <div className="tool-body">
        <EditPreview name={tool.name} input={i} structured={failed ? undefined : tool.structured} cwd={cwd} home={home} />
        {failed && <Output text={text} error />}
      </div>
    );
  }
  if (tool.name === 'Bash') {
    const s = tool.structured;
    const out = s && typeof s === 'object' && typeof s.stdout === 'string' ? s.stdout : text;
    const err = s && typeof s === 'object' && typeof s.stderr === 'string' ? s.stderr : '';
    return (
      <div className="tool-body">
        <pre className="tool-cmd">{String(i.command ?? '')}</pre>
        <Output text={out} error={failed} />
        {err && <Output text={err} error />}
      </div>
    );
  }
  if (tool.name === 'Read') {
    const content = tool.structured?.file?.content;
    return (
      <div className="tool-body">
        <Output text={typeof content === 'string' ? content : text} error={failed} />
        {images.map((src, n) => (
          <img key={n} className="tool-image" src={src} alt="" />
        ))}
      </div>
    );
  }
  if (tool.name === 'Task' || tool.name === 'Agent') {
    return (
      <div className="tool-body">
        {i.prompt && (
          <Field label="Prompt">
            <Markdown text={String(i.prompt)} />
          </Field>
        )}
        {renderItems && tool.children.length > 0 && <div className="tool-children">{renderItems(tool.children)}</div>}
        {/* For a subagent that was not waited for, the result only says it was started. */}
        {text && !(tool.agent?.background && !failed) && (
          <Field label="Result">
            <Markdown text={text} />
          </Field>
        )}
      </div>
    );
  }
  if (tool.name === 'SubagentHandback' && typeof i.message === 'string') {
    return (
      <div className="tool-body">
        <Field label="Report">
          <Markdown text={i.message} />
        </Field>
        {failed && <Output text={text} error />}
      </div>
    );
  }
  if (tool.name === 'ExitPlanMode') {
    return (
      <div className="tool-body">
        <Markdown text={String(i.plan ?? '')} />
      </div>
    );
  }
  if (tool.name === 'AskUserQuestion') {
    const answers = i.answers ?? tool.structured?.answers ?? {};
    return (
      <div className="tool-body">
        {(i.questions ?? []).map((q: any, n: number) => {
          const answer = answers[q.question];
          // The text the answer approved stays with it.
          const chosen = (q.options ?? []).find((o: any) => o.label === answer && typeof o.preview === 'string' && o.preview.trim());
          return (
            <Field key={n} label={q.header || 'Question'}>
              <AgentText text={String(q.question ?? '')} />
              {answer !== undefined && <div className="answer">{String(answer)}</div>}
              {chosen && (
                <div className="question-preview">
                  <AgentText text={chosen.preview} code />
                </div>
              )}
            </Field>
          );
        })}
        {failed && <Output text={text} error />}
      </div>
    );
  }
  const hasInput = i && typeof i === 'object' && Object.keys(i).length > 0;
  return (
    <div className="tool-body">
      {hasInput && (
        <Field label="Input">
          <pre className="tool-json">{JSON.stringify(i, null, 2)}</pre>
        </Field>
      )}
      <Output text={text} error={failed} />
      {images.map((src, n) => (
        <img key={n} className="tool-image" src={src} alt="" />
      ))}
    </div>
  );
}

interface Props {
  tool: ToolItem;
  cwd?: string;
  home?: string;
  renderItems: (items: Item[]) => ReactNode;
}

export const ToolRow = memo(function ToolRow(props: Props) {
  const { tool } = props;
  const [open, setOpen] = useState(false);
  const look = describe(tool, props.cwd, props.home);
  const Icon = ICONS[look.icon];
  // A subagent that was not waited for is still at work after its call has returned.
  const busy = tool.status === 'running' || tool.status === 'streaming' || (tool.status === 'done' && tool.agent?.status === 'running');
  // A subagent's time is what it worked, which for one not waited for is not how long its call took.
  const took = tool.agent
    ? tool.agent.status === 'running'
      ? undefined
      : agentWorked(tool, tool.ts)
    : tool.endTs
      ? tool.endTs - tool.ts
      : undefined;
  const steps = tool.children.filter((c) => c.kind === 'tool').length;
  return (
    <div className={`tool tool-${tool.status} ${open ? 'open' : ''}`} data-tool={tool.id}>
      <button type="button" className="tool-head" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
        <Icon size={14} className="tool-icon" />
        <span className="tool-verb">{look.verb}</span>
        {look.target && <span className={`tool-target ${look.mono ? 'mono' : ''}`}>{look.target}</span>}
        <span className="tool-meta">
          {look.stats && <Stats add={look.stats.add} del={look.stats.del} />}
          {steps > 0 && <span className="muted">{steps === 1 ? '1 step' : `${steps} steps`}</span>}
          {tool.status === 'streaming' && (
            <span className="muted" title="The model is still writing this call. It runs once it is whole.">
              writing
            </span>
          )}
          {tool.checking !== undefined && busy && (
            <span className="muted" title="The harness is checking by itself whether this call may run, which is taking longer than usual.">
              checking permission
            </span>
          )}
          {busy && <Spinner />}
          {tool.agent && (
            // Not a button: it sits inside the row's own.
            <span
              className="tool-made is-agent"
              role="link"
              title="See this subagent on its own, in the Subagents tab"
              onClick={(e) => {
                e.stopPropagation();
                const s = useStore.getState();
                if (s.activeId) s.showAgent(s.activeId, tool.id);
              }}
            >
              <Bot size={11} />
              open
            </span>
          )}
          {tool.made && tool.made.length > 0 && (
            // Not a button: it sits inside the row's own.
            <span
              className="tool-made"
              role="link"
              title="Oak kept this as an artifact. Click to see it."
              onClick={(e) => {
                e.stopPropagation();
                const s = useStore.getState();
                if (s.activeId) s.showArtifact(s.activeId, tool.made![tool.made!.length - 1]);
              }}
            >
              <Shapes size={11} />
              artifact
            </span>
          )}
          {tool.scratch && tool.scratch.length > 0 && (
            <span
              className="tool-made is-scratch"
              role="link"
              title="A scratch file. It is listed with the session's artifacts for as long as it exists."
              onClick={(e) => {
                e.stopPropagation();
                const s = useStore.getState();
                if (s.activeId) s.showArtifact(s.activeId, { path: tool.scratch![tool.scratch!.length - 1] });
              }}
            >
              scratch
            </span>
          )}
          {tool.status === 'awaiting' && <span className="badge badge-accent">needs approval</span>}
          {tool.status === 'error' && <span className="badge badge-red">failed</span>}
          {tool.status === 'denied' && <span className="badge badge-red">denied</span>}
          {tool.status === 'cancelled' && <span className="badge">cancelled</span>}
          {tool.status === 'done' && tool.agent?.status === 'failed' && <span className="badge badge-red">failed</span>}
          {tool.status === 'done' && tool.agent?.status === 'stopped' && <span className="badge">stopped</span>}
          {tool.status === 'done' && took !== undefined && took >= 2000 && <span className="muted">{duration(took)}</span>}
        </span>
        <ChevronRight size={13} className="tool-chevron" />
      </button>
      {open && <ToolBody {...props} />}
    </div>
  );
});
