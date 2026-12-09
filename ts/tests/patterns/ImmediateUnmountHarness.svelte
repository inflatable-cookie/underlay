<script lang="ts">
	import { untrack } from "svelte";
	import {
		createAiRoutingOpsController,
		type AiRoutingOpsController,
		type AiRoutingOpsSource,
	} from "../../src/patterns/ai-routing-ops.svelte";
	import {
		createPaginationController,
		type ServerPaginationResult,
	} from "../../src/patterns/pagination-server.svelte";
	import type {
		CursorPaginatedResponse,
		CursorPaginationParams,
	} from "../../src/patterns/pagination-types";

	interface Props {
		paginationFetcher?: (
			fetchFn: typeof fetch,
			token: string,
			params: CursorPaginationParams,
		) => Promise<CursorPaginatedResponse<{ id: string }>>;
		onPaginationReady?: (controller: ServerPaginationResult<{ id: string }>) => void;
		aiSource?: AiRoutingOpsSource;
		onAiReady?: (controller: AiRoutingOpsController) => void;
	}

	let { paginationFetcher, onPaginationReady, aiSource, onAiReady }: Props = $props();
	const initialProps = untrack(() => ({
		paginationFetcher,
		onPaginationReady,
		aiSource,
		onAiReady,
	}));

	if (initialProps.paginationFetcher) {
		const pagination = createPaginationController<{ id: string }>(initialProps.paginationFetcher, {
			getToken: () => "tok-1",
		});
		initialProps.onPaginationReady?.(pagination);
	}

	if (initialProps.aiSource) {
		const ai = createAiRoutingOpsController(initialProps.aiSource);
		initialProps.onAiReady?.(ai);
	}
</script>
