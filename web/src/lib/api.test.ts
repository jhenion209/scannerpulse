import { afterEach, describe, expect, it, vi } from 'vitest';
import { apiError, fetchTimeline, saveTranscript } from './api';
import { timelineBody, timelineReady } from './exporting';

describe('the error an answer carries', () => {
  it('speaks in the server\'s words: the detail, else the error', async () => {
    const refused = new Response(JSON.stringify({ error: 'bad_text', detail: 'The text has a “<”.' }), { status: 422 });
    expect((await apiError(refused)).message).toBe('The text has a “<”.');
    const plain = new Response(JSON.stringify({ error: 'not_found' }), { status: 404 });
    expect((await apiError(plain)).message).toBe('not_found');
  });

  it('names the HTTP status when the answer has no JSON and no status text (a proxy\'s 502 over HTTP/2)', async () => {
    const proxy = new Response('<html>Bad gateway</html>', { status: 502, statusText: '' });
    const error = await apiError(proxy);
    expect(error.status).toBe(502);
    expect(error.message).toBe('HTTP 502');
  });

  it('keeps the status text when there is one', async () => {
    const proxy = new Response('gateway', { status: 504, statusText: 'Gateway Timeout' });
    expect((await apiError(proxy)).message).toBe('Gateway Timeout');
  });
});

describe('a saved text', () => {
  const saved = () => new Response(JSON.stringify({ id: 3, transcript: 'x', origin: 'human' }), { status: 200 });
  afterEach(() => vi.unstubAllGlobals());

  it("carries a signed-in admin's token, so it is saved under their name", async () => {
    const fetched = vi.fn<typeof fetch>()
      .mockResolvedValueOnce(new Response(JSON.stringify({ login: 'ann', csrf: 'tok' }), { status: 200 }))
      .mockResolvedValueOnce(saved());
    vi.stubGlobal('fetch', fetched);
    await saveTranscript(3, 'x');
    expect(fetched.mock.calls[0][0]).toBe('/api/auth/me');
    expect((fetched.mock.calls[1][1]?.headers as Record<string, string>)['x-csrf-token']).toBe('tok');
  });

  it("is a visitor's when nobody is signed in", async () => {
    const fetched = vi.fn<typeof fetch>()
      .mockResolvedValueOnce(new Response(JSON.stringify({ error: 'unauthorized', detail: '' }), { status: 401 }))
      .mockResolvedValueOnce(saved());
    vi.stubGlobal('fetch', fetched);
    await saveTranscript(3, 'x');
    expect((fetched.mock.calls[1][1]?.headers as Record<string, string>)['x-csrf-token']).toBeUndefined();
  });
});

describe('the hourly timeline export', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('is ready only with a talkgroup and a from and an until time', () => {
    expect(timelineReady(new URLSearchParams('from=a&until=b'))).toBe('Choose a talkgroup');
    expect(timelineReady(new URLSearchParams('talkgroups=1&from=a'))).toBe('Set a from and an until time');
    expect(timelineReady(new URLSearchParams('talkgroups=1&until=b'))).toBe('Set a from and an until time');
    expect(timelineReady(new URLSearchParams('talkgroups=1&from=a&until=b&q=fire'))).toBe('Clear the search text');
    expect(timelineReady(new URLSearchParams('talkgroups=1&from=a&until=b&q=%20'))).toBeNull();
    expect(timelineReady(new URLSearchParams('talkgroups=1,2&from=a&until=b'))).toBeNull();
  });

  it("asks with the list's filter and the mode, without its page", () => {
    const body = timelineBody(new URLSearchParams('talkgroups=1&from=a&until=b&size=50'), 'combined');
    expect(body).toEqual({ talkgroups: '1', from: 'a', until: 'b', mode: 'combined' });
  });

  it('names what was left out in its note', async () => {
    const headers = { 'x-export-missing': '2', 'x-export-skipped': '1', 'x-export-overlaps': '3' };
    vi.stubGlobal('fetch', vi.fn<typeof fetch>().mockResolvedValue(new Response('zip', { status: 200, headers })));
    const file = await fetchTimeline({ mode: 'separate' });
    expect(file.name).toBe('ScannerPulse-timeline.zip');
    expect(file.note).toContain('2 calls could not be read');
    expect(file.note).toContain('1 call in another audio format was left out');
    expect(file.note).toContain('3 calls started before the one before them ended; its tail was cut');
  });

  it('has no note when nothing was left out', async () => {
    vi.stubGlobal('fetch', vi.fn<typeof fetch>().mockResolvedValue(new Response('zip', { status: 200 })));
    expect((await fetchTimeline({ mode: 'separate' })).note).toBeNull();
  });
});
