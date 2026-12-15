// The site notice (`notice.text`): plain text whose https:// addresses become
// links. Split here so the banner renders text and links, never HTML.

export type NoticePart = { text: string; href?: string };

const URL = /https:\/\/[^\s<>"]+[^\s<>".,;:!?)]/g;

/** `text` cut into plain runs and links, in order. */
export function noticeParts(text: string): NoticePart[] {
  const parts: NoticePart[] = [];
  let at = 0;
  for (const match of text.matchAll(URL)) {
    if (match.index > at) parts.push({ text: text.slice(at, match.index) });
    parts.push({ text: match[0], href: match[0] });
    at = match.index + match[0].length;
  }
  if (at < text.length) parts.push({ text: text.slice(at) });
  return parts;
}
