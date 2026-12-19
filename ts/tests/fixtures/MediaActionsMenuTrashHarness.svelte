<script lang="ts">
  import { setContext } from "svelte";
  import { createToastStore, UNDERLAY_TOASTS_CONTEXT_KEY } from "../../src/patterns/toasts";
  import MediaActionsMenu from "../../src/templates/MediaActionsMenu.svelte";

  setContext(UNDERLAY_TOASTS_CONTEXT_KEY, createToastStore());

  const media = {
    id: "media-1",
    title: "Example image",
    originalFilename: "example.png",
    deletedAt: null
  };

  let visible = $state(true);

  async function softDeleteAction() {
  }
</script>

{#if visible}
  <MediaActionsMenu {media} {softDeleteAction} onSoftDeleteSuccess={() => { visible = false; }} />
{/if}
