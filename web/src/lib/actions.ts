// The actions on one call: correcting its text, downloading it and sharing a
// link to it.

/** The longest text the server keeps. */
export const MAX_TEXT = 4000;

/** Why the server would refuse this text, in its own words; null when it would not. */
export function textProblem(text: string): string | null {
  if ([...text].length > MAX_TEXT) return `a transcript has at most ${MAX_TEXT} characters`;
  if (/[<>]/.test(text)) return 'a transcript cannot contain < or >';
  // Control characters other than a new line (the server's rule).
  if ([...text].some((c) => c !== '\n' && /\p{Cc}/u.test(c))) {
    return 'a transcript cannot contain control characters other than a new line';
  }
  return null;
}

/** The text the edit box opens with. A call in an evaluation set opens
 * empty unless a person's text is already there: a box prefilled with the
 * machine's text pulls the person's text toward it, and the set's scores
 * with it. */
export function editStartText(detail: { transcript: string | null; origin: string | null; in_eval_set: boolean }): string {
  if (detail.in_eval_set && detail.origin !== 'human') return '';
  return detail.transcript ?? '';
}

/** The address of a call's own page. */
export const shareUrl = (origin: string, id: number) => `${origin}/calls/${id}`;

/** The call a page's path names (`/calls/<id>`); null for any other path. */
export function sharedCallId(pathname: string): number | null {
  const match = /^\/calls\/(\d+)\/?$/.exec(pathname);
  if (!match) return null;
  const id = Number(match[1]);
  return Number.isSafeInteger(id) ? id : null;
}
