// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/svelte";
import { configureAuth } from "../../src/patterns/auth";
import { clearNavigationContext } from "../../src/patterns/navigation";
import EntityList from "../../src/templates/EntityList.svelte";
import ErrorLogListPage from "../../src/templates/ErrorLogListPage.svelte";
import UsersListPage from "../../src/templates/UsersListPage.svelte";

beforeEach(() => {
	clearNavigationContext();
	configureAuth({
		getToken: () => "token",
		onRefresh: async () => "token",
		getAuthLoading: () => false,
		getCurrentUser: () => ({ id: "user-1" }) as never,
	});
});

const project = { id: "1", name: "Project Mars" };

describe("shared table row links", () => {
	it("links rows and keeps selection and row actions independent", async () => {
		const navigate = vi.fn();
		const handler = vi.fn(async () => {});
		render(EntityList<typeof project>, {
			title: "Projects",
			columns: [{ id: "name", label: "Name" }],
			presentation: "table",
			dataLoader: async () => ({ data: [project], total: 1 }),
			rowHref: (row) => `/projects/${row.id}`,
			rowNavigate: navigate,
			rowActions: () => [{ value: "archive", label: "Archive" }],
			onRowActionSelect: (row, action) => {
				if (action.value === "archive") handler(row.id);
			},
			batchActions: [{ id: "delete", label: "Delete", handler: async () => {} }],
		});

		const link = await screen.findByRole("link", { name: "Project Mars" });
		expect(link.getAttribute("href")).toBe("/projects/1");
		expect(link.closest("a")).toBe(link);
		expect(link.querySelector("a, button, input")).toBeNull();

		await fireEvent.click(screen.getByRole("button", { name: "Select items" }));
		const checkbox = screen.getByRole("checkbox", { name: "Select row Project Mars" });
		await fireEvent.click(checkbox);
		expect((checkbox as HTMLInputElement).checked).toBe(true);
		expect(navigate).not.toHaveBeenCalled();

		await fireEvent.click(screen.getByRole("button", { name: "Archive Project Mars" }));
		expect(handler).toHaveBeenCalledWith("1");
		expect(navigate).not.toHaveBeenCalled();

		await fireEvent.click(link);
		expect(navigate).toHaveBeenCalledExactlyOnceWith("/projects/1");
	});

	it("links user rows to their detail page", async () => {
		const navigate = vi.fn();
		render(UsersListPage, {
			query: { page: 1, limit: 30 },
			onQueryChange: vi.fn(),
			navigate,
			dataLoader: async () => ({
				data: [
					{
						id: "user-1",
						email: "ada@example.com",
						displayName: "Ada",
						role: "admin",
						status: "active",
						createdAt: "2026-12-19T12:00:00Z",
					},
				],
				total: 1,
			}),
		});

		const link = await screen.findByRole("link", { name: "ada@example.com" });
		expect(link.getAttribute("href")).toBe("/users/user-1");
		expect(screen.getAllByRole("link", { name: "ada@example.com" })).toHaveLength(1);
		await fireEvent.click(link);
		expect(navigate).toHaveBeenCalledExactlyOnceWith("/users/user-1");
	});

	it("links error log rows to their detail page while keeping the expand control", async () => {
		const navigate = vi.fn();
		const loadDetail = vi.fn(async () => ({
			id: "error-1",
			occurredAt: "2026-12-19T12:00:00Z",
			statusCode: 500,
			method: "GET",
			endpoint: "/api/projects",
			errorCode: "internal",
			message: "Boom",
			correlationId: "corr-1",
		}));
		render(ErrorLogListPage, {
			query: { page: 1, limit: 30 },
			onQueryChange: vi.fn(),
			navigate,
			loadList: async () => ({
				data: [
					{
						id: "error-1",
						occurredAt: "2026-12-19T12:00:00Z",
						statusCode: 500,
						method: "GET",
						endpoint: "/api/projects",
						errorCode: "internal",
						message: "Boom",
					},
				],
				total: 1,
			}),
			loadDetail,
		});

		const link = await screen.findByRole("link", { name: "GET /api/projects" });
		expect(link.getAttribute("href")).toBe("/system/errors/error-1");

		const expand = screen.getByRole("button", { name: "Expand error details" });
		await fireEvent.click(expand);
		expect(loadDetail).toHaveBeenCalledWith("error-1", fetch, "token");
		expect(navigate).not.toHaveBeenCalled();

		await fireEvent.click(link);
		expect(navigate).toHaveBeenCalledExactlyOnceWith("/system/errors/error-1");
	});
});
