<script lang="ts">
  import { keepListFocus } from "../../src/templates/list-focus";

  interface Props {
    onRemove?: (name: string) => void;
  }

  let { onRemove }: Props = $props();

  let names = $state(["one", "two", "three"]);
  let disabledName = $state<string | null>(null);
  let replacedName = $state<string | null>(null);

  function remove(name: string): void {
    onRemove?.(name);
    names = names.filter((entry) => entry !== name);
  }
</script>

<h2>Things</h2>

<div use:keepListFocus>
  <ul>
    {#each names as name (name)}
      <li data-underlay-list-item>
        {#if replacedName === name}
          <button type="button">View {name}</button>
        {:else}
          <button type="button" disabled={disabledName === name} onclick={() => remove(name)}>
            Remove {name}
          </button>
        {/if}
      </li>
    {/each}
  </ul>
</div>

<button type="button">Outside</button>
<p data-testid="blank">Blank space</p>
<!-- Removes without a focus or pointer event of its own, like a background refresh. -->
<span data-testid="remove-two-later" onclickcapture={() => remove("two")}></span>
<span data-testid="remove-three-later" onclickcapture={() => remove("three")}></span>
<span data-testid="disable-one" onclickcapture={() => (disabledName = "one")}></span>
<span data-testid="replace-one" onclickcapture={() => (replacedName = "one")}></span>
