<script lang="ts">
	import type { Flow } from "../../src/runtime/accounts";

	let { flow, who }: { flow: Flow<{ step: string }> | null; who: string } = $props();
</script>

<!-- What a page would draw from. The state is not shown whole, because it can hold a secret. -->
<output
	data-step={flow?.state.step}
	data-busy={flow?.busy}
	data-refusal={flow?.refusal?.code ?? ""}
	data-wait={flow?.resendIn}
	data-who={who}
></output>
