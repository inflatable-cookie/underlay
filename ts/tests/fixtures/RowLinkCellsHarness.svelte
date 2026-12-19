<script lang="ts">
  import EntityList from "../../src/templates/EntityList.svelte";

  let {
    kind,
    navigate,
    onAction
  }: {
    kind: "text" | "button" | "link";
    navigate?: (href: string) => unknown;
    onAction?: () => void;
  } = $props();

  const project = { id: "1", name: "Project Mars" };
</script>

{#snippet renderCell()}
  {#if kind === "button"}
    <span>{project.name}</span>
    <button type="button" onclick={onAction}>Copy {project.name}</button>
  {:else if kind === "link"}
    <a href="/projects/1">Open {project.name}</a>
  {:else}
    <span>{project.name}</span>
  {/if}
{/snippet}

<EntityList
  title="Projects"
  columns={[{ id: "name", label: "Name" }]}
  presentation="table"
  dataLoader={async () => ({ data: [project], total: 1 })}
  rowHref={() => "/projects/1"}
  rowNavigate={navigate}
  {renderCell}
/>
