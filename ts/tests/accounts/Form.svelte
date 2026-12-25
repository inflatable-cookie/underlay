<script lang="ts">
	import Leaves from "./Leaves.svelte";

	let { make, open = true }: { make: () => unknown; open?: boolean } = $props();
</script>

{#if open}
	<Leaves {make} />
{/if}
