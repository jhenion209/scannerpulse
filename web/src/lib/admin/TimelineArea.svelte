<script lang="ts">
  import { onMount } from 'svelte';
  import { fetchFilterChoices, fetchTimeline, type TalkgroupGroup } from '../api';
  import { saveFile } from '../exporting';
  import { tell } from '../notice.svelte';
  import { siteZone } from '../status.svelte';
  import { matchGroups, toggle } from '../talkgroups';
  import { isSuper, session, why } from './session.svelte';
  import { timelineAsk } from './timeline';

  let groups = $state<TalkgroupGroup[]>([]);
  let picked = $state<number[]>([]);
  let search = $state('');
  let from = $state('');
  let until = $state('');
  let problem = $state<string | null>(null);
  let busy = $state(false);
  const shown = $derived(matchGroups(groups, search));

  onMount(async () => {
    try {
      groups = (await fetchFilterChoices()).talkgroup_groups;
    } catch (error) {
      problem = `The talkgroups could not be read: ${why(error)}`;
    }
  });

  async function make(event: SubmitEvent) {
    event.preventDefault();
    if (busy) return;
    const ask = timelineAsk(picked, from, until, siteZone());
    if ('problem' in ask) {
      problem = ask.problem;
      return;
    }
    problem = null;
    busy = true;
    tell('Making the hourly timeline…');
    try {
      const file = await fetchTimeline(ask.body, session.csrf);
      saveFile(file.blob, file.name);
      tell(file.note ?? `Saved ${file.name}.`);
    } catch (error) {
      problem = why(error);
      tell('');
    } finally {
      busy = false;
    }
  }
</script>

<section class="area" aria-labelledby="timeline-title">
  <h1 id="timeline-title">Timeline export</h1>
  <p class="lead">
    A zip with one mp3 per talkgroup per clock hour: each call at its own time, silence between them.
    At most 48 talkgroup-hours at once. Times are the site's ({siteZone()}).
  </p>
  {#if !isSuper()}
    <p>Only a super admin may export a timeline.</p>
  {:else}
    <form class="editor" onsubmit={make}>
      <fieldset>
        <legend>Talkgroups ({picked.length} chosen)</legend>
        <input type="search" aria-label="Find a talkgroup" placeholder="Find a talkgroup" bind:value={search}
          onkeydown={(event) => { if (event.key === 'Enter') event.preventDefault(); }} />
        <div class="groups">
          {#each shown as group (group.system_id)}
            <div role="group" aria-label={group.system}>
              <div class="system">{group.system}</div>
              {#each group.talkgroups as talkgroup (talkgroup.id)}
                <label class="talkgroup">
                  <input type="checkbox" checked={picked.includes(talkgroup.id)} onchange={() => (picked = toggle(picked, talkgroup.id))} />
                  {talkgroup.name} <span class="number">{talkgroup.number}</span>
                </label>
              {/each}
            </div>
          {/each}
        </div>
      </fieldset>
      <label for="timeline-from">From</label>
      <input id="timeline-from" type="datetime-local" bind:value={from} />
      <label for="timeline-until">Until</label>
      <input id="timeline-until" type="datetime-local" bind:value={until} />
      <div class="row">
        <button type="submit" class="primary" disabled={busy}>{busy ? 'Making…' : 'Download the timeline (zip)'}</button>
      </div>
      {#if problem}<p class="problem" role="alert">Not made: {problem}</p>{/if}
    </form>
  {/if}
</section>

<style>
  .editor { display: grid; gap: 0.4rem; max-width: 32rem; margin: 0.5rem 0; }
  label { font-weight: 600; }
  fieldset { border: 1px solid var(--line); border-radius: 4px; padding: 0.5rem 0.7rem; display: grid; gap: 0.4rem; min-width: 0; }
  legend { font-weight: 600; }
  .groups { max-height: 18rem; overflow: auto; }
  .system { margin-top: 0.4rem; color: var(--muted); font-weight: 600; }
  .talkgroup { display: flex; gap: 0.4rem; align-items: center; font-weight: 400; padding: 0.1rem 0; }
  .number { color: var(--muted); }
</style>
