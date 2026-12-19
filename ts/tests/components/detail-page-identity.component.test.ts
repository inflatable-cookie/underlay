import { beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen, waitFor } from "@testing-library/svelte";
import { configureAuth } from "../../src/patterns/auth";
import ErrorLogDetailPage from "../../src/templates/ErrorLogDetailPage.svelte";
import SystemJobDetailPage from "../../src/templates/SystemJobDetailPage.svelte";
import SystemScheduledTaskDetailPage from "../../src/templates/SystemScheduledTaskDetailPage.svelte";
import UserActivityList from "../../src/templates/UserActivityList.svelte";
import UserSessionsList from "../../src/templates/UserSessionsList.svelte";

beforeEach(() => {
	configureAuth({
		getToken: () => "token",
		onRefresh: async () => "token",
		getAuthLoading: () => false,
		getCurrentUser: () => ({ id: "admin" }) as never,
	});
});

/** A loader whose responses the test settles by id, in any order. */
function deferredLoader<T>(build: (id: string) => T) {
	const pending = new Map<string, (value: T) => void>();
	const loader = vi.fn(
		(id: string, ..._rest: unknown[]) => new Promise<T>((resolve) => pending.set(id, resolve)),
	);
	const settle = async (id: string) => {
		await waitFor(() => expect(pending.has(id)).toBe(true));
		pending.get(id)?.(build(id));
		await new Promise((resolve) => setTimeout(resolve, 0));
	};
	return { loader, settle };
}

const at = "2026-12-19T12:00:00Z";

const pages = [
	{
		name: "SystemJobDetailPage",
		component: SystemJobDetailPage,
		build: (id: string) => ({
			id,
			jobType: `job_${id}`,
			status: "succeeded",
			attempts: 1,
			maxAttempts: 3,
			createdAt: at,
		}),
		title: (id: string) => `Job ${id.toUpperCase()}`,
	},
	{
		name: "SystemScheduledTaskDetailPage",
		component: SystemScheduledTaskDetailPage,
		build: (id: string) => ({
			id,
			name: `task_${id}`,
			schedule: "0 0 * * * *",
			jobType: "test",
			enabled: true,
			createdAt: at,
			updatedAt: at,
		}),
		title: (id: string) => `Task ${id.toUpperCase()}`,
	},
	{
		name: "ErrorLogDetailPage",
		component: ErrorLogDetailPage,
		build: (id: string) => ({
			id,
			occurredAt: at,
			statusCode: 500,
			method: "GET",
			endpoint: `/api/${id}`,
			errorCode: "internal",
			message: "Boom",
			correlationId: "corr",
		}),
		title: (id: string) => `GET /api/${id}`,
	},
];

describe.each(pages)("$name identity", ({ component, build, title }) => {
	it("reloads when the id changes and ignores the previous id's late response", async () => {
		const { loader, settle } = deferredLoader(build);
		const view = render(component as never, { id: "a", dataLoader: loader } as never);
		const heading = (id: string) => screen.queryByRole("heading", { name: title(id) });

		await settle("a");
		expect(heading("a")).toBeTruthy();

		await view.rerender({ id: "b" } as never);
		expect(heading("a")).toBeNull();
		await view.rerender({ id: "c" } as never);
		await settle("c");
		expect(heading("c")).toBeTruthy();

		await settle("b");
		expect(heading("c")).toBeTruthy();
		expect(heading("b")).toBeNull();
		expect(loader.mock.calls.map(([id]) => id)).toEqual(["a", "b", "c"]);
	});
});

describe("user tab lists", () => {
	const lists = [
		{
			name: "UserSessionsList",
			component: UserSessionsList,
			row: (id: string) => ({
				id: `session-${id}`,
				status: "active",
				ipAddress: null,
				userAgent: `agent-${id}`,
				createdAt: at,
				lastUsedAt: at,
			}),
			text: (id: string) => `agent-${id}`,
		},
		{
			name: "UserActivityList",
			component: UserActivityList,
			row: (id: string) => ({
				id: `entry-${id}`,
				occurredAt: at,
				action: `action-${id}`,
				resourceType: "user",
			}),
			text: (id: string) => `action-${id}`,
		},
	];

	it.each(lists)("$name never shows the previous user's rows", async ({ component, row, text }) => {
		const { loader, settle } = deferredLoader((id) => ({ data: [row(id)], total: 1 }));
		const view = render(component as never, { userId: "a", dataLoader: loader } as never);

		await settle("a");
		expect(screen.getByText(text("a"))).toBeTruthy();

		await view.rerender({ userId: "b" } as never);
		expect(screen.queryByText(text("a"))).toBeNull();
		await view.rerender({ userId: "c" } as never);
		await settle("b");
		expect(screen.queryByText(text("b"))).toBeNull();
		await settle("c");
		expect(await screen.findByText(text("c"))).toBeTruthy();
	});
});
