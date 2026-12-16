import type { Spend, Usage, UsageWindow, View } from '../types';
import { timeAgo } from './format';

/**
 * The limits still running. One whose period has ended started over, and how
 * much of the new period is used is not known until the harness says.
 */
export function liveWindows(usage: Usage | undefined, now = Date.now()): UsageWindow[] {
  return (usage?.windows ?? []).filter((w) => w.resets_at === null || w.resets_at > now);
}

/** A limit's name as a status line writes it: "5h", "wk", or the model it is for. */
export function windowLabel(w: UsageWindow): string {
  if (w.key === 'five_hour') return '5h';
  if (w.key === 'seven_day') return 'wk';
  return w.model ?? w.key;
}

function windowName(w: UsageWindow): string {
  if (w.key === 'five_hour') return '5-hour limit';
  if (w.key === 'seven_day') return 'Weekly limit';
  if (w.model) return `Weekly limit for ${w.model}`;
  return `${w.key} limit`;
}

export function percent(used: number): string {
  return `${Math.round(used)}%`;
}

/** How close a limit is: '' with room left, then 'is-warn', then 'is-high'. */
export function usageLevel(used: number): '' | 'is-warn' | 'is-high' {
  return used >= 90 ? 'is-high' : used >= 75 ? 'is-warn' : '';
}

/** "resets in 2h 14m" within a day, the day and time after that. */
export function resetText(resetsAt: number, now = Date.now()): string {
  const minutes = Math.max(1, Math.round((resetsAt - now) / 60_000));
  if (minutes < 60) return `resets in ${minutes}m`;
  if (minutes < 24 * 60) return `resets in ${Math.floor(minutes / 60)}h${minutes % 60 ? ` ${minutes % 60}m` : ''}`;
  // To the minute: the harness reports one period's end a second early or late.
  const when = new Date(Math.round(resetsAt / 60_000) * 60_000);
  const day = when.toLocaleDateString(undefined, { weekday: 'short', day: 'numeric', month: 'short' });
  const time = when.toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' });
  return `resets ${day}, ${time}`;
}

/** "max" as "Max plan". */
export function planName(plan: string): string {
  return `${plan.charAt(0).toUpperCase()}${plan.slice(1)} plan`;
}

/** One limit in words: what it is, how much is used, when it starts over and how old the figure is. */
export function limitTitle(w: UsageWindow, reportedAt: number, now = Date.now()): string {
  const parts = [`${windowName(w)}: ${percent(w.used)} used`];
  if (w.resets_at !== null) parts.push(resetText(w.resets_at, now));
  const age = timeAgo(reportedAt, now);
  parts.push(age === 'now' ? 'just reported' : `reported ${age} ago`);
  return parts.join(' · ');
}

/** When the month `now` is in began, and when it ends, in ms. */
function month(now: number): [number, number] {
  const day = new Date(now);
  return [new Date(day.getFullYear(), day.getMonth(), 1).getTime(), new Date(day.getFullYear(), day.getMonth() + 1, 1).getTime()];
}

/**
 * What the account has been billed this month. An amount reported in a month
 * that is over is not this month's, which starts from nothing.
 */
export function liveSpend(usage: Usage | undefined, now = Date.now()): Spend | undefined {
  return usage?.spend && usage.at >= month(now)[0] ? usage.spend : undefined;
}

/** An amount of money, without decimals when it has none: "$500", "$271.40". */
function money(amount: number, currency: string): string {
  const digits = Number.isInteger(amount) ? 0 : undefined;
  try {
    return new Intl.NumberFormat(undefined, {
      style: 'currency',
      currency,
      currencyDisplay: 'narrowSymbol',
      minimumFractionDigits: digits,
      maximumFractionDigits: digits,
    }).format(amount);
  } catch {
    // Not a currency the browser knows.
    return `${currency} ${amount.toFixed(digits ?? 2)}`;
  }
}

/** How much of its cap a month's spend has used, in percent. Undefined without a cap. */
export function spendPercent(spend: Spend): number | undefined {
  if (spend.limit === null) return undefined;
  return spend.limit > 0 ? (spend.used / spend.limit) * 100 : 100;
}

/** The month's spend as a status line writes it: "mo $271.40 / $500", or "mo $12.40" without a cap. */
export function spendLabel(spend: Spend): string {
  const used = money(spend.used, spend.currency);
  return spend.limit === null ? `mo ${used}` : `mo ${used} / ${money(spend.limit, spend.currency)}`;
}

/** The month's spend in words: how much of what cap, when it starts over and how old the figure is. */
export function spendTitle(spend: Spend, reportedAt: number, now = Date.now()): string {
  const used = money(spend.used, spend.currency);
  const share = spendPercent(spend);
  const parts = [
    spend.limit === null || share === undefined
      ? `Billed for use this month: ${used}, with no spend limit set`
      : `Billed for use this month: ${used} of a ${money(spend.limit, spend.currency)} spend limit (${percent(share)})`,
  ];
  // The harness's own usage screen counts the month to the 1st of the next.
  parts.push(`starts over ${new Date(month(now)[1]).toLocaleDateString(undefined, { day: 'numeric', month: 'short' })}`);
  const age = timeAgo(reportedAt, now);
  parts.push(age === 'now' ? 'just reported' : `reported ${age} ago`);
  return parts.join(' · ');
}

/** Every running limit and the month's spend on one line: "5h 12% · wk 36% · Fable 66% · mo $271.40 / $500". */
export function usageLine(usage: Usage | undefined, now = Date.now()): string {
  const spend = liveSpend(usage, now);
  return [...liveWindows(usage, now).map((w) => `${windowLabel(w)} ${percent(w.used)}`), ...(spend ? [spendLabel(spend)] : [])].join(' · ');
}

/**
 * What a conversation has cost so far at list prices, when its harness says.
 * The finished turns add up across processes; the harness's own total at the
 * last result also covers turns from before it reported one per turn. The
 * turn that is running adds what it has cost so far.
 */
export function conversationCost(view: View | undefined): number | undefined {
  if (!view) return undefined;
  const turns = view.turns.reduce((sum, t) => sum + (t.costUsd ?? 0), 0);
  const total = Math.max(turns, view.meta.costUsd ?? 0) + (view.meta.runningCostUsd ?? 0);
  return total > 0 ? total : undefined;
}

export function dollars(amount: number): string {
  return amount < 0.01 ? '<$0.01' : `$${amount.toFixed(2)}`;
}
