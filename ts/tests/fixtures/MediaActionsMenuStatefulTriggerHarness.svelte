<script lang="ts">
  import MediaActionsMenu from "../../src/templates/MediaActionsMenu.svelte";

  const media = {
    id: "media-1",
    title: "Example image",
    originalFilename: "example.png",
    deletedAt: null
  };
</script>

<MediaActionsMenu {media} onReplaceRequest={() => {}}>
  {#snippet trigger({ expanded, hasPopup })}
    <button
      type="button"
      data-testid="stateful-trigger"
      aria-expanded={expanded}
      aria-haspopup={hasPopup}
    >
      Stateful media actions
    </button>
  {/snippet}
</MediaActionsMenu>
