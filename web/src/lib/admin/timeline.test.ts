import { describe, expect, it } from 'vitest';
import { timelineAsk } from './timeline';

describe('the timeline export request', () => {
  it('names the ticked talkgroups and the range in UTC', () => {
    expect(timelineAsk([3, 1], '2026-11-10T08:00', '2026-11-10T10:00', 'America/Chicago')).toEqual({
      body: { talkgroups: '3,1', from: '2026-11-10T14:00:00.000Z', until: '2026-11-10T16:00:00.000Z' },
    });
  });

  it('says what is missing instead', () => {
    expect(timelineAsk([], '2026-11-10T08:00', '2026-11-10T10:00', 'UTC')).toEqual({ problem: 'Choose a talkgroup.' });
    expect(timelineAsk([1], '2026-11-10T08:00', '', 'UTC')).toEqual({ problem: 'Set a from and an until time.' });
    expect(timelineAsk([1], '2026-11-10T10:00', '2026-11-10T10:00', 'UTC')).toEqual({
      problem: 'The until time must be after the from time.',
    });
  });
});
