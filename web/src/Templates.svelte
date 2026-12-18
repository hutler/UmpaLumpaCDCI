<script lang="ts">
  import example from '../../examples/smelter.yml?raw';
  let template = $state('Build and verify');
  let mode = $state('Release');
  const content = $derived(template==='Build and verify' ? example.replace('mode: Debug','mode: '+mode) :
    'version: 1\njobs:\n  tools:\n    command: [cmake, --version]\n    timeout_secs: 30\n');
</script>
<h1>Pipeline templates</h1>
<p>Save a starting point for a registered project. Review it with your administrator before running it.</p>
<div class="siblings">
  {#each ['Build and verify','Check CMake'] as name}
    <button class:primary={template===name} onclick={()=>template=name}>{name}</button>
  {/each}
</div>
{#if template==='Build and verify'}
  <label>Build mode <select bind:value={mode}><option>Debug</option><option>Release</option></select></label>
{/if}
<div class="terminal">
  <div class="summary"><h2>smelter.yml</h2>
    <a download="smelter.yml" href={'data:text/plain;charset=utf-8,'+encodeURIComponent(content)}>Download YAML ↓</a>
  </div>
  <pre>{content}</pre>
</div>
<style>
  p {margin:8px 0 22px}
  select {margin-left:8px; padding:6px; border-radius:6px; color:inherit; background:var(--panel)}
  a {color:var(--accent)}
  pre {height:auto}
</style>
