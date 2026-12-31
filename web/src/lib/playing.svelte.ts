import { SvelteSet } from 'svelte/reactivity';
import type { Call } from './api';
import { view } from './calls.svelte';
import { step, type Direction } from './playback';

/** The call in the player and the way the listener was moving through the list. */
export const player = $state({
  call: null as Call | null,
  direction: 'newer' as Direction,
  /** Sound is coming out: "Play new calls" waits for it to stop. */
  busy: false,
  /** Counts every request to play; asking for the call already loaded still loads it again. */
  request: 0,
  /** The search panel is playing a result, or the edit dialog its call: the
   * live player waits, and goes on where it stopped once the hold ends. */
  held: false,
  /** Counts the times the listener started the live player by hand during a
   * hold: the panel stops its result then. */
  takenBack: 0,
});

/** Calls played or failed in this visit; nothing is kept after the page closes. */
export const played = new SvelteSet<number>();
export const failed = new SvelteSet<number>();

export function play(call: Call, direction: Direction = 'newer') {
  player.call = call;
  player.direction = direction;
  player.request += 1;
  played.add(call.id);
  // Playing a call that failed is a retry.
  failed.delete(call.id);
}

/** Plays the next row up or down; nothing at the page's edge. */
export function stepTo(direction: Direction) {
  const next = step(view.calls, player.call?.id ?? null, direction);
  if (next) play(next, direction);
}
