<script lang="ts">
  import { setContext } from "svelte";
  import { createToastStore, UNDERLAY_TOASTS_CONTEXT_KEY } from "../../src/patterns/toasts";
  import MediaActionsMenu from "../../src/templates/MediaActionsMenu.svelte";
  import type { MediaActionsMenuItem } from "../../src/templates";

  interface Props {
    media: MediaActionsMenuItem;
    restoreAction: (media: MediaActionsMenuItem) => Promise<void>;
  }

  let { media, restoreAction }: Props = $props();

  setContext(UNDERLAY_TOASTS_CONTEXT_KEY, createToastStore());
</script>

<MediaActionsMenu {media} {restoreAction} />
