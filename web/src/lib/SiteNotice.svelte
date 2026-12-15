<script lang="ts">
  import { noticeParts } from './siteNotice';
  import { status } from './status.svelte';

  const text = $derived(status.data?.notice ?? null);
</script>

{#if text}
  <p class="site-notice" role="note">
    {#each noticeParts(text) as part, i (i)}{#if part.href}<a href={part.href}>{part.text}</a>{:else}{part.text}{/if}{/each}
  </p>
{/if}

<style>
  .site-notice {
    grid-area: banner; margin: 0; padding: 0.45rem 0.9rem; padding-left: max(0.9rem, var(--safe-left));
    background: var(--warn-bg); color: var(--warn-text); border-bottom: 1px solid var(--warn-text);
    font-weight: 600; overflow-wrap: anywhere;
  }
  .site-notice a { color: inherit; text-decoration: underline; }
  @media print { .site-notice { display: none; } }
</style>
