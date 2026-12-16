import { useEffect, useRef } from 'react';
import { Search, X } from 'lucide-react';
import { focusPane } from '../keys';
import type { Find, Pane } from '../store';
import { IconButton } from './ui';

/**
 * A find box: `/` opens it, Enter keeps the matches and returns to the pane it
 * searches. The conversation and the changes panel each have one.
 */
export function FindBar(props: {
  state: Find | null;
  pane: Pane;
  placeholder: string;
  className?: string;
  onQuery: (query: string) => void;
  onStep: (d: number) => void;
  onClear: () => void;
}) {
  const { state, pane } = props;
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (!state?.focus) return;
    input.current?.focus();
    input.current?.select();
  }, [state?.focus]);
  if (!state) return null;
  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      focusPane(pane);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      props.onClear();
      focusPane(pane);
    } else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      props.onStep(e.key === 'ArrowDown' ? 1 : -1);
    }
  };
  return (
    <div className={`find ${props.className ?? ''}`}>
      <Search size={13} />
      <input
        ref={input}
        value={state.query}
        placeholder={props.placeholder}
        spellCheck={false}
        onChange={(e) => props.onQuery(e.target.value)}
        onKeyDown={onKeyDown}
      />
      <span className="find-count">
        {state.index >= 0 ? `${state.index + 1} of ${state.count}` : state.count ? `${state.count} found` : state.query ? 'No matches' : ''}
      </span>
      <IconButton title="Clear the find (Esc)" onClick={props.onClear}>
        <X size={13} />
      </IconButton>
    </div>
  );
}
