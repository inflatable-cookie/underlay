import { describe, expect, it, vi } from "vitest";

type ListModule = typeof import("../../src/patterns/list-controller.svelte");

// Teardowns from the $effect stub, so tests can simulate component unmount.
let effectTeardowns: Array<() => void> = [];

function disposeListEffects(): void {
	for (const teardown of effectTeardowns) teardown();
	effectTeardowns = [];
}

async function loadListControllerModule(options?: { mockAuthNull?: boolean }): Promise<ListModule> {
	vi.resetModules();
	effectTeardowns = [];
	(globalThis as any).$state = <T>(initial: T) => initial;
	(globalThis as any).$effect = (fn: () => void | (() => void)) => {
		const teardown = fn();
		if (typeof teardown === "function") effectTeardowns.push(teardown);
	};

	if (options?.mockAuthNull) {
		vi.doMock("../../src/patterns/auth", () => ({
			getAuthConfig: () => null,
		}));
	}

	return await import("../../src/patterns/list-controller.svelte");
}

async function flush(): Promise<void> {
	await new Promise((resolve) => setTimeout(resolve, 0));
}

describe("patterns/list-controller.svelte.ts", () => {
	it("defers missing getToken to the fetch path so setup stays SSR-safe", async () => {
		const { createListController } = await loadListControllerModule({ mockAuthNull: true });
		const controller = createListController(async () => [], {});
		expect(controller.error).toBeNull();

		await controller.tryFetch(false, { id: "u1" });
		expect(controller.error).toMatch(/getToken is required/);
		expect(controller.loading).toBe(false);
	});

	it("gates fetch by auth readiness and token presence", async () => {
		const { createListController } = await loadListControllerModule();
		const fetcher = vi.fn(async () => [{ id: "1", name: "A" }]);
		const onSuccess = vi.fn();
		const onItemsChange = vi.fn();

		let token: string | null = null;
		const controller = createListController(fetcher as any, {
			getToken: () => token,
			onSuccess,
			onItemsChange,
		});

		await controller.tryFetch(true, { id: "u1" });
		expect(fetcher).not.toHaveBeenCalled();

		await controller.tryFetch(false, null);
		expect(fetcher).not.toHaveBeenCalled();

		await controller.tryFetch(false, { id: "u1" });
		expect(fetcher).not.toHaveBeenCalled();
		expect(controller.loading).toBe(false);

		token = "token-1";
		await controller.tryFetch(false, { id: "u1" });
		expect(fetcher).toHaveBeenCalledTimes(1);
		expect(controller.fetched).toBe(true);
		expect(controller.items).toEqual([{ id: "1", name: "A" }]);
		expect(onSuccess).toHaveBeenCalledTimes(1);
		expect(onItemsChange).toHaveBeenCalledTimes(1);
		expect(controller.loading).toBe(false);
		expect(controller.refetching).toBe(false);
	});

	it("supports refresh, filter updates, resetFilters, and local item updates", async () => {
		const { createListController } = await loadListControllerModule();
		const fetcher = vi.fn(
			async (_fetch: typeof fetch, _token: string, filters: Record<string, unknown>) => [
				{ id: "a", filters: { ...filters } },
			],
		);
		const onItemsChange = vi.fn();
		const onSuccess = vi.fn();

		const controller = createListController(fetcher as any, {
			getToken: () => "token-1",
			initialFilters: { query: "alpha", archived: false } as any,
			onItemsChange,
			onSuccess,
		});

		await controller.tryFetch(false, { id: "u1" });
		expect(controller.filters).toEqual({ query: "alpha", archived: false });
		expect(fetcher).toHaveBeenCalledTimes(1);

		await controller.refresh();
		expect(fetcher).toHaveBeenCalledTimes(2);

		controller.setFilters({ query: "beta" } as any);
		await flush();
		expect(fetcher).toHaveBeenCalledTimes(3);
		expect(controller.filters).toEqual({ query: "beta", archived: false });

		controller.setFilter("archived" as any, true as any);
		await flush();
		expect(fetcher).toHaveBeenCalledTimes(4);
		expect(controller.filters).toEqual({ query: "beta", archived: true });

		controller.updateItems((items) => [...items, { id: "local", filters: {} } as any]);
		expect(controller.items.some((item: any) => item.id === "local")).toBe(true);

		controller.removeItem("local");
		expect(controller.items.some((item: any) => item.id === "local")).toBe(false);

		controller.updateItems(() => [{ slug: "x-1" } as any, { slug: "x-2" } as any]);
		controller.removeItem("x-1", "slug");
		expect(controller.items).toEqual([{ slug: "x-2" }]);

		await controller.resetFilters();
		expect(controller.filters).toEqual({ query: "alpha", archived: false });
		expect(fetcher).toHaveBeenCalledTimes(5);
		expect(onSuccess).toHaveBeenCalledTimes(5);
		expect(onItemsChange).toHaveBeenCalled();
	});

	it("starts one initial fetch and requires an explicit retry after failure", async () => {
		const { createListController } = await loadListControllerModule();
		let rejectFetch: (reason: Error) => void = () => {};
		const fetcher = vi.fn(
			() =>
				new Promise<{ id: number }[]>((_resolve, reject) => {
					rejectFetch = reject;
				}),
		);
		const controller = createListController(fetcher, { getToken: () => "token" });
		const user = { id: "u1" };

		const first = controller.tryFetch(false, user);
		const concurrent = controller.tryFetch(false, user);
		expect(fetcher).toHaveBeenCalledTimes(1);

		rejectFetch(new Error("Request failed"));
		await Promise.all([first, concurrent]);
		await controller.tryFetch(false, user);
		expect(fetcher).toHaveBeenCalledTimes(1);
		expect(controller.fetched).toBe(true);
		expect(controller.error).toBe("Request failed");

		fetcher.mockResolvedValueOnce([{ id: 1 }]);
		await controller.refresh();
		expect(controller.items).toEqual([{ id: 1 }]);
	});

	it("removes string and numeric IDs across either representation", async () => {
		const { createListController } = await loadListControllerModule();
		const controller = createListController(
			async () => [{ id: 10, slug: "20" }, { id: "11", slug: "21" }, { id: 12 }],
			{ getToken: () => "token" },
		);

		await controller.tryFetch(false, { id: "u1" });
		controller.removeItem("10");
		controller.removeItem(21, "slug");
		expect(controller.items).toEqual([{ id: 12 }]);
	});

	it("supports manual filter mode when autoFetchOnFilterChange is disabled", async () => {
		const { createListController } = await loadListControllerModule();
		const fetcher = vi.fn(async () => [{ id: "1" }]);

		const controller = createListController(fetcher as any, {
			getToken: () => "token-1",
			initialFilters: { term: "a" } as any,
			autoFetchOnFilterChange: false,
		});

		await controller.tryFetch(false, { id: "u1" });
		expect(fetcher).toHaveBeenCalledTimes(1);

		controller.setFilters({ term: "b" } as any);
		await flush();
		expect(fetcher).toHaveBeenCalledTimes(1);

		await controller.refresh();
		expect(fetcher).toHaveBeenCalledTimes(2);

		await controller.resetFilters();
		expect(controller.filters).toEqual({ term: "a" });

		const fallbackController = createListController(fetcher as any, {
			getToken: () => "token-1",
			autoFetchOnFilterChange: false,
		});
		await fallbackController.tryFetch(false, { id: "u1" });
		fallbackController.setFilters({ term: "x" } as any);
		await fallbackController.resetFilters();
		expect(fallbackController.filters).toEqual({});
	});

	it("handles 401 refresh success and failure paths", async () => {
		const { createListController } = await loadListControllerModule();

		const fetcher = vi
			.fn()
			.mockRejectedValueOnce({ status: 401 })
			.mockResolvedValueOnce([{ id: "recovered" }]);
		const onRefresh = vi.fn(async () => "fresh-token");
		const onError = vi.fn();
		const onSuccess = vi.fn();

		const controller = createListController(fetcher as any, {
			getToken: () => "expired",
			onRefresh,
			onError,
			onSuccess,
		});

		await controller.tryFetch(false, { id: "u1" });
		expect(onRefresh).toHaveBeenCalledTimes(1);
		expect(onSuccess).toHaveBeenCalledTimes(1);
		expect(onError).not.toHaveBeenCalled();
		expect(controller.error).toBeNull();
		expect(controller.items).toEqual([{ id: "recovered" }]);
	});

	it("handles refresh retry errors, session expiry, and non-401 errors", async () => {
		const { createListController } = await loadListControllerModule();

		const fetcherRetryError = vi
			.fn()
			.mockRejectedValueOnce({ status: 401 })
			.mockRejectedValueOnce("retry failed");
		const onErrorRetry = vi.fn();
		const controllerRetry = createListController(fetcherRetryError as any, {
			getToken: () => "expired",
			onRefresh: async () => "fresh-token",
			onError: onErrorRetry,
		});
		await controllerRetry.tryFetch(false, { id: "u1" });
		expect(controllerRetry.error).toBe("Failed to load data");
		expect(onErrorRetry).toHaveBeenCalledTimes(1);

		const fetcherSessionExpired = vi.fn().mockRejectedValue({ status: 401 });
		const onErrorSession = vi.fn();
		const controllerSession = createListController(fetcherSessionExpired as any, {
			getToken: () => "expired",
			onRefresh: async () => null,
			onError: onErrorSession,
		});
		await controllerSession.tryFetch(false, { id: "u1" });
		expect(controllerSession.error).toBe("Session expired");
		expect(onErrorSession).toHaveBeenCalledTimes(1);

		const originalUnauthorized = Object.assign(new Error("original unauthorized"), { status: 401 });
		const fetcherWithoutRefresh = vi.fn().mockRejectedValue(originalUnauthorized);
		const controllerWithoutRefresh = createListController(fetcherWithoutRefresh as any, {
			getToken: () => "old-user-token",
		});
		await controllerWithoutRefresh.tryFetch(false, { id: "old-user" });
		expect(fetcherWithoutRefresh).toHaveBeenCalledTimes(1);
		expect(controllerWithoutRefresh.error).toBe("original unauthorized");

		const fetcherGenericError = vi.fn().mockRejectedValue("boom");
		const onErrorGeneric = vi.fn();
		const controllerGeneric = createListController(fetcherGenericError as any, {
			getToken: () => "token",
			onError: onErrorGeneric,
		});
		await controllerGeneric.tryFetch(false, { id: "u1" });
		expect(controllerGeneric.error).toBe("Failed to load data");
		expect(onErrorGeneric).toHaveBeenCalledTimes(1);

		const fetcherRetryErrorInstance = vi
			.fn()
			.mockRejectedValueOnce({ status: 401 })
			.mockRejectedValueOnce(new Error("retry boom"));
		const controllerRetryErrorInstance = createListController(fetcherRetryErrorInstance as any, {
			getToken: () => "expired",
			onRefresh: async () => "fresh-token",
			onError: vi.fn(),
		});
		await controllerRetryErrorInstance.tryFetch(false, { id: "u1" });
		expect(controllerRetryErrorInstance.error).toBe("retry boom");

		const fetcherGenericErrorInstance = vi.fn().mockRejectedValue(new Error("direct boom"));
		const controllerGenericErrorInstance = createListController(
			fetcherGenericErrorInstance as any,
			{
				getToken: () => "token",
				onError: vi.fn(),
			},
		);
		await controllerGenericErrorInstance.tryFetch(false, { id: "u1" });
		expect(controllerGenericErrorInstance.error).toBe("direct boom");
	});

	it("ignores fetches and results after the owning component unmounts", async () => {
		const { createListController } = await loadListControllerModule();
		const fetcher = vi.fn(async () => [{ id: "1" }]);
		const onSuccess = vi.fn();
		const controller = createListController(fetcher as any, {
			getToken: () => "token",
			onSuccess,
		});

		disposeListEffects();

		await controller.tryFetch(false, { id: "u1" });
		await controller.refresh();
		expect(fetcher).not.toHaveBeenCalled();
		expect(onSuccess).not.toHaveBeenCalled();
		expect(controller.items).toEqual([]);
	});

	it("routes auto-fetch rejections from setFilters into the error state", async () => {
		const { createListController } = await loadListControllerModule();
		const onError = vi.fn();
		const fetcher = vi
			.fn()
			.mockResolvedValueOnce([{ id: "1" }])
			.mockImplementationOnce(async () => {
				throw new Error("filter boom");
			});
		const controller = createListController(fetcher as any, {
			getToken: () => "token",
			onError,
		});

		await controller.tryFetch(false, { id: "u1" });
		controller.setFilters({ query: "beta" } as any);
		await new Promise((resolve) => setTimeout(resolve, 0));

		expect(controller.error).toBe("filter boom");
		expect(onError).toHaveBeenCalledTimes(1);
	});
});
