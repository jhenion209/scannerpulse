import { describe, expect, it } from 'vitest';
import { editStartText, MAX_TEXT, sharedCallId, shareUrl, textProblem } from './actions';

describe('editing a call\'s text', () => {
  it('accepts plain text with new lines, up to 4,000 characters', () => {
    expect(MAX_TEXT).toBe(4000);
    expect(textProblem('Engine 7 responding.\nSecond line.')).toBeNull();
    expect(textProblem('é'.repeat(4000))).toBeNull();
  });

  it('refuses what the server refuses, in the server\'s words', () => {
    expect(textProblem('x'.repeat(4001))).toBe('a transcript has at most 4000 characters');
    expect(textProblem('a <b> tag')).toBe('a transcript cannot contain < or >');
    expect(textProblem('tab\there')).toBe('a transcript cannot contain control characters other than a new line');
  });
});

describe('sharing a call', () => {
  it('links to the call\'s own page', () => {
    expect(shareUrl('https://scanner.example.org', 31015)).toBe('https://scanner.example.org/calls/31015');
  });

  it('reads the call a page\'s path names, and nothing else', () => {
    expect(sharedCallId('/calls/31015')).toBe(31015);
    expect(sharedCallId('/calls/31015/')).toBe(31015);
    expect(sharedCallId('/')).toBeNull();
    expect(sharedCallId('/calls/abc')).toBeNull();
    expect(sharedCallId('/calls/99999999999999999999')).toBeNull();
    expect(sharedCallId('/admin/calls/7')).toBeNull();
  });
});

describe('the text the edit box opens with', () => {
  it('is the machine\'s text for a call outside the evaluation sets', () => {
    expect(editStartText({ transcript: 'engine five', origin: 'machine', in_eval_set: false })).toBe('engine five');
    expect(editStartText({ transcript: null, origin: null, in_eval_set: false })).toBe('');
  });

  it('is empty for an evaluation call the machine transcribed', () => {
    expect(editStartText({ transcript: 'engine five', origin: 'machine', in_eval_set: true })).toBe('');
  });

  it('is the person\'s text for an evaluation call a person already corrected', () => {
    expect(editStartText({ transcript: 'engine nine', origin: 'human', in_eval_set: true })).toBe('engine nine');
  });
});
