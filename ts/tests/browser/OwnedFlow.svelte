<script lang="ts">
	import * as runtime from "../../src/runtime/accounts";
	import { shown } from "./shown.svelte";

	let { name, args }: { name: keyof typeof runtime; args: unknown[] } = $props();
	const Flow = runtime[name] as unknown as new (...all: unknown[]) => runtime.Flow<any>;
	const flow = new Flow(
		(globalThis as unknown as { app: { accounts: unknown } }).app.accounts,
		...args,
	);
	shown.flow = flow;
</script>
