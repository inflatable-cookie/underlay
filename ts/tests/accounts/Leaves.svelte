<script lang="ts">
	let { make }: { make: () => unknown } = $props();
	// svelte-ignore state_referenced_locally
	make();
</script>
