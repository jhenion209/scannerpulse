import { describe, expect, it } from 'vitest';
import { noticeParts } from './siteNotice';

describe('noticeParts', () => {
  it('keeps plain text as one part', () => {
    expect(noticeParts('Sign-in is coming.')).toEqual([{ text: 'Sign-in is coming.' }]);
  });
  it('links https addresses and leaves the sentence end outside the link', () => {
    expect(noticeParts('Request access at https://auth.example.org/if/flow/signup/. Thanks')).toEqual([
      { text: 'Request access at ' },
      { text: 'https://auth.example.org/if/flow/signup/', href: 'https://auth.example.org/if/flow/signup/' },
      { text: '. Thanks' },
    ]);
  });
  it('does not link other schemes', () => {
    expect(noticeParts('javascript:alert(1) http://x.example')).toEqual([{ text: 'javascript:alert(1) http://x.example' }]);
  });
});
