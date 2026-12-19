import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { configureAuth } from "../../src/patterns/auth";
import SystemJobListHarness from "../fixtures/SystemJobListHarness.svelte";

configureAuth({
	getToken: () => "token",
	onRefresh: async () => null,
	getAuthLoading: () => false,
	getCurrentUser: () => ({ id: "1" }) as never,
});

const job = {
	id: "job-1",
	jobType: "test_job",
	status: "failed",
	attempts: 1,
	maxAttempts: 3,
	createdAt: "2026-12-19T12:00:00Z",
	finishedAt: null,
	errorMessage: "Failed",
};

function props(overrides: Record<string, unknown> = {}) {
	return {
		query: {},
		onQueryChange: () => {},
		dataLoader: async () => ({ data: [job], total: 1 }),
		...overrides,
	};
}

describe("system job navigation", () => {
	it("renders a real link and leaves ordinary clicks to the browser", async () => {
		render(SystemJobListHarness, props());
		const link = await screen.findByRole("link", { name: /test job/i });
		expect(link.getAttribute("href")).toBe("/system/jobs/job-1");
		expect(link.querySelector("button, a")).toBeNull();
		const event = new MouseEvent("click", { bubbles: true, cancelable: true });
		expect(link.dispatchEvent(event)).toBe(true);
	});

	it("calls a custom navigator once for an ordinary click and preserves modified clicks", async () => {
		const navigate = vi.fn();
		render(SystemJobListHarness, props({ navigate }));
		const link = await screen.findByRole("link", { name: /test job/i });

		const modified = new MouseEvent("click", {
			bubbles: true,
			cancelable: true,
			ctrlKey: true,
		});
		expect(link.dispatchEvent(modified)).toBe(true);
		expect(navigate).not.toHaveBeenCalled();

		const metaModified = new MouseEvent("click", {
			bubbles: true,
			cancelable: true,
			metaKey: true,
		});
		expect(link.dispatchEvent(metaModified)).toBe(true);
		expect(navigate).not.toHaveBeenCalled();

		const click = new MouseEvent("click", { bubbles: true, cancelable: true });
		expect(link.dispatchEvent(click)).toBe(false);
		expect(navigate).toHaveBeenCalledExactlyOnceWith("/system/jobs/job-1");
	});

	it("keeps row actions working without triggering the row link", async () => {
		const retryAction = vi.fn(async () => {});
		const navigate = vi.fn();
		render(SystemJobListHarness, props({ retryAction, navigate }));

		const link = await screen.findByRole("link", { name: /test job/i });
		const trigger = await screen.findByRole("button", { name: /^Actions for/i });
		expect(link.contains(trigger)).toBe(false);

		await fireEvent.click(trigger);
		await fireEvent.click(await screen.findByRole("menuitem", { name: "Retry" }));

		await waitFor(() => expect(retryAction).toHaveBeenCalledTimes(1));
		expect(navigate).not.toHaveBeenCalled();

		await fireEvent.click(await screen.findByRole("button", { name: /^Actions for/i }));
		await fireEvent.click(await screen.findByRole("menuitem", { name: "View details" }));
		expect(navigate).toHaveBeenCalledExactlyOnceWith("/system/jobs/job-1");
	});
});
