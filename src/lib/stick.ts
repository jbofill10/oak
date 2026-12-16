import { useEffect, useLayoutEffect, useRef, useState } from 'react';

/**
 * Keeps a scrolling view on its newest content while that grows, until the
 * user scrolls up. `key` names what is shown; a new one starts at the bottom.
 */
export function useStick(key: string) {
  const scroller = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  /** Whether the view follows new content. Set it to false to hold a position. */
  const stick = useRef(true);
  const [away, setAway] = useState(false);

  const toBottom = () => {
    const el = scroller.current;
    if (el) el.scrollTop = el.scrollHeight;
  };

  useLayoutEffect(() => {
    stick.current = true;
    setAway(false);
    toBottom();
  }, [key]);

  /** Whether the view is at its end, which is also true when everything fits. */
  const measure = () => {
    const el = scroller.current;
    if (!el) return;
    const near = el.scrollHeight - el.scrollTop - el.clientHeight < 60;
    stick.current = near;
    setAway(!near);
  };

  useEffect(() => {
    const inner = content.current;
    const outer = scroller.current;
    if (!inner || !outer) return;
    const ro = new ResizeObserver(() => {
      if (stick.current) toBottom();
      // Content that shrank may have brought the end into view without a scroll.
      else measure();
    });
    ro.observe(inner);
    // The viewport shrinks when a permission prompt docks above the composer.
    ro.observe(outer);
    return () => ro.disconnect();
  }, [key]);

  /** Go to the newest content and follow it again. */
  const follow = () => {
    stick.current = true;
    setAway(false);
    toBottom();
  };

  return { scroller, content, stick, away, onScroll: measure, follow };
}
