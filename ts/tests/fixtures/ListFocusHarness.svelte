<script lang="ts">
  import { keepListFocus } from "../../src/templates/list-focus";

  interface Props {
    onRemove?: (name: string) => void;
  }

  let { onRemove }: Props = $props();

  let names = $state(["one", "two", "three"]);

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
        <button type="button" onclick={() => remove(name)}>Remove {name}</button>
      </li>
    {/each}
  </ul>
</div>

<button type="button">Outside</button>
<p data-testid="blank">Blank space</p>
<!-- Removes without a focus or pointer event of its own, like a background refresh. -->
<span data-testid="remove-two-later" onclickcapture={() => remove("two")}></span>
<span data-testid="remove-three-later" onclickcapture={() => remove("three")}></span>
