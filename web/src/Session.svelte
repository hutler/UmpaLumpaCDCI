<script lang="ts">
  import App from './App.svelte';

  // The entire UI belongs to one login. Discard its component tree, including
  // nested forms and polling effects, even if a reload would fail offline.
  let login = $state.raw({expired:false});
</script>

{#key login}
  <App expired={login.expired} reset={expired=>login={expired}} />
{/key}
