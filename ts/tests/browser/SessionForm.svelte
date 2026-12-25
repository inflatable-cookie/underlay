<script lang="ts">
	import type * as runtime from "../../src/runtime/accounts";
	import OwnedFlow from "./OwnedFlow.svelte";
	import { shown } from "./shown.svelte";

	let { name, args }: { name: keyof typeof runtime; args: unknown[] } = $props();
	let closed = $state(false);
	$effect(() => {
		if (shown.who !== "") closed = true;
	});
</script>

{#if !closed}
	<OwnedFlow {name} {args} />
{/if}
