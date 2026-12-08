// The admin page's timeline export: what it asks the server for, from the
// talkgroups ticked and the two date pickers, read in the site's time zone.

import { zonedInstant } from '../format';

/** The request's body, or what is missing before it can be sent. */
export function timelineAsk(
  talkgroups: number[],
  from: string,
  until: string,
  zone: string,
): { body: Record<string, string> } | { problem: string } {
  if (talkgroups.length === 0) return { problem: 'Choose a talkgroup.' };
  const start = zonedInstant(from, zone);
  const end = zonedInstant(until, zone);
  if (!start || !end) return { problem: 'Set a from and an until time.' };
  if (end <= start) return { problem: 'The until time must be after the from time.' };
  return { body: { talkgroups: talkgroups.join(','), from: start.toISOString(), until: end.toISOString() } };
}
