import { describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/svelte";
import { configureAuth } from "../../src/patterns/auth";
import SystemScheduledTasksListPage from "../../src/templates/SystemScheduledTasksListPage.svelte";

configureAuth({
	getToken: () => "token",
	onRefresh: async () => null,
	getAuthLoading: () => false,
	getCurrentUser: () => ({ id: "1" }) as never,
});

const props = {
	query: {},
	onQueryChange: () => {},
	dataLoader: async () => ({
		data: [{ id: "one", name: "test_task", jobType: "test", schedule: "daily", enabled: true }],
		total: 1,
	}),
};

describe("scheduled task navigation", () => {
	it("leaves an ordinary link click to the browser", async () => {
		render(SystemScheduledTasksListPage, props);
		const link = await screen.findByRole("link", { name: /test task/i });
		expect(link.getAttribute("href")).toBe("/system/scheduled-tasks/one");
		const event = new MouseEvent("click", { bubbles: true, cancelable: true });
		expect(link.dispatchEvent(event)).toBe(true);
	});
	it("calls a custom navigator once for an ordinary click and preserves modified clicks", async () => {
		const navigate = vi.fn();
		render(SystemScheduledTasksListPage, { ...props, navigate });
		const link = await screen.findByRole("link", { name: /test task/i });
		const modified = new MouseEvent("click", { bubbles: true, cancelable: true, ctrlKey: true });
		expect(link.dispatchEvent(modified)).toBe(true);
		expect(navigate).not.toHaveBeenCalled();
		const click = new MouseEvent("click", { bubbles: true, cancelable: true });
		expect(link.dispatchEvent(click)).toBe(false);
		expect(navigate).toHaveBeenCalledExactlyOnceWith("/system/scheduled-tasks/one");
	});
});
