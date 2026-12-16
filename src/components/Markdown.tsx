import { memo, useRef, useState, type ReactNode } from 'react';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { openUrl } from '@tauri-apps/plugin-opener';
import { Check, Copy } from 'lucide-react';
import { isMarkdown } from '../lib/markdown';

function Link(props: { href?: string; children?: ReactNode }) {
  return (
    <a
      href={props.href}
      onClick={(e) => {
        e.preventDefault();
        // Never navigate the app window; hand links to the system browser.
        if (props.href && /^https?:\/\//.test(props.href)) void openUrl(props.href).catch(() => {});
      }}
    >
      {props.children}
    </a>
  );
}

function Pre(props: { children?: ReactNode }) {
  const ref = useRef<HTMLPreElement>(null);
  const [copied, setCopied] = useState(false);
  const copy = () => {
    const text = ref.current?.innerText ?? '';
    void navigator.clipboard.writeText(text).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1200);
    });
  };
  return (
    <div className="code-block">
      <button type="button" className="code-copy" title="Copy" onClick={copy}>
        {copied ? <Check size={13} /> : <Copy size={13} />}
      </button>
      <pre ref={ref}>{props.children}</pre>
    </div>
  );
}

/**
 * Model output can contain image links. Fetching them would tell a remote
 * server whatever is in the URL, so only inline data is ever loaded.
 */
function Image(props: { src?: string; alt?: string }) {
  if (props.src?.startsWith('data:image/')) return <img src={props.src} alt={props.alt ?? ''} />;
  return <Link href={props.src}>{props.alt || props.src}</Link>;
}

interface Node {
  type: string;
  value?: string;
  children?: Node[];
}

/**
 * Keeps a line break wherever the text has one, as GitHub does in a pull
 * request body. Markdown alone runs the lines of a paragraph together, which
 * loses a title set on its own line above the body.
 */
function keepBreaks() {
  const walk = (node: Node) => {
    if (!node.children) return;
    node.children = node.children.flatMap((child) => {
      if (child.type !== 'text' || !child.value?.includes('\n')) {
        walk(child);
        return [child];
      }
      return child.value.split(/\r?\n/).flatMap((line, n) => [...(n ? [{ type: 'break' }] : []), { type: 'text', value: line }]);
    });
  };
  return (tree: Node) => walk(tree);
}

const components = { a: Link, pre: Pre, img: Image };
const plugins = [remarkGfm];
const pluginsKeepingBreaks = [remarkGfm, keepBreaks];

export const Markdown = memo(function Markdown({ text, breaks }: { text: string; breaks?: boolean }) {
  return (
    <div className="md">
      <ReactMarkdown remarkPlugins={breaks ? pluginsKeepingBreaks : plugins} components={components}>
        {text}
      </ReactMarkdown>
    </div>
  );
});

/**
 * Text an agent wrote into a field with no format of its own: a question, the
 * preview of an option. Markdown is drawn as Markdown. Anything else keeps its
 * lines as they are, and with `code` (it may be code or a mockup) its columns too.
 */
export const AgentText = memo(function AgentText({ text, code }: { text: string; code?: boolean }) {
  // Blank lines around the text are not part of it; the first line's indent is.
  const body = text.replace(/^\s*\n/, '').trimEnd();
  if (isMarkdown(body, code)) return <Markdown text={body} breaks />;
  return <div className={`plain-text ${code ? 'is-mono' : ''}`}>{body}</div>;
});
