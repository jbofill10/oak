import { useMemo } from 'react';
import { useUsage } from '../store';
import type { Session, View } from '../types';
import { compact } from '../lib/format';
import {
  conversationCost,
  dollars,
  limitTitle,
  liveSpend,
  liveWindows,
  percent,
  spendLabel,
  spendPercent,
  spendTitle,
  usageLevel,
  windowLabel,
} from '../lib/usage';

/**
 * The line under the composer, after the harness's own status line: what the
 * conversation has cost at list prices, how full its context is, how much of
 * the account's plan is used, and what the account has been billed for use
 * this month. Each figure is there only when the harness reports it, and the
 * line is not there without any.
 */
export function StatusLine({ session, view }: { session: Session; view: View }) {
  const usage = useUsage(session);
  const cost = useMemo(() => conversationCost(view), [view.turns, view.meta.costUsd, view.meta.runningCostUsd]);
  const tokens = view.meta.contextTokens;
  const window = view.meta.contextWindow;
  const now = Date.now();
  const limits = liveWindows(usage, now);
  const spend = liveSpend(usage, now);
  if (cost === undefined && !limits.length && !tokens && !spend) return null;
  return (
    <div className="status-line">
      {cost !== undefined && (
        <span
          title={`Estimated cost of this conversation at API list prices${
            // An account billed for use may well be billed for this.
            usage?.plan && !usage.spend ? '. A subscription is not billed for it.' : ''
          }`}
        >
          {dollars(cost)}
        </span>
      )}
      {tokens ? (
        <span title="Context used">
          ctx {compact(tokens)}
          {window ? ` / ${compact(window)}` : ''}
        </span>
      ) : null}
      {limits.map((w) => (
        <span key={w.key} className={usageLevel(w.used)} title={limitTitle(w, usage?.at ?? now, now)}>
          {windowLabel(w)} {percent(w.used)}
        </span>
      ))}
      {spend && (
        <span className={usageLevel(spendPercent(spend) ?? 0)} title={spendTitle(spend, usage?.at ?? now, now)}>
          {spendLabel(spend)}
        </span>
      )}
    </div>
  );
}
