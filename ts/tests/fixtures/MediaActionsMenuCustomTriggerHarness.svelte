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
  {#snippet trigger()}
    <button type="button">Custom media actions</button>
  {/snippet}
</MediaActionsMenu>
