// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";

import MediaActionsMenu from "../../src/templates/MediaActionsMenu.svelte";
import MediaActionsMenuCustomTriggerHarness from "../fixtures/MediaActionsMenuCustomTriggerHarness.svelte";
import MediaActionsMenuTrashHarness from "../fixtures/MediaActionsMenuTrashHarness.svelte";

const media = {
	id: "media-1",
	title: "Example image",
	originalFilename: "example.png",
	deletedAt: null,
};

describe("templates/MediaActionsMenu", () => {
	it("renders a visible default trigger that opens the actions menu", async () => {
		const { container } = render(MediaActionsMenu, { media, onReplaceRequest: () => {} });

		const trigger = container.querySelector<HTMLElement>(
			'.poodle-menu__trigger[aria-label="Media actions"]',
		);
		if (!trigger) throw new Error("Media actions menu trigger is missing");
		expect(trigger.querySelector("svg")).toBeTruthy();

		await fireEvent.click(trigger);

		expect(await screen.findByRole("menuitem", { name: "Replace file" })).toBeTruthy();
	});

	it("renders a custom trigger once and opens the actions menu", async () => {
		render(MediaActionsMenuCustomTriggerHarness);

		expect(screen.getAllByText("Custom media actions")).toHaveLength(1);
		const trigger = screen.getByText("Custom media actions");

		await fireEvent.click(trigger);

		expect(await screen.findByRole("menuitem", { name: "Replace file" })).toBeTruthy();
		expect(screen.getAllByText("Custom media actions")).toHaveLength(1);
	});

	it("moves media to trash without logging a derived_inert warning", async () => {
		const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
		try {
			render(MediaActionsMenuTrashHarness);

			const trigger = document.querySelector<HTMLElement>(
				'.poodle-menu__trigger[aria-label="Media actions"]',
			);
			if (!trigger) throw new Error("Media actions menu trigger is missing");
			await fireEvent.click(trigger);
			await fireEvent.click(await screen.findByRole("menuitem", { name: "Move to trash" }));

			const dialog = await screen.findByRole("alertdialog");
			await fireEvent.click(within(dialog).getByRole("button", { name: "Move to trash" }));

			await waitFor(() => {
				expect(screen.queryByText("Example image")).toBeNull();
			});
			const warnings = warn.mock.calls.map((args) => args.join(" "));
			expect(warnings.some((message) => message.includes("derived_inert"))).toBe(false);
		} finally {
			warn.mockRestore();
		}
	});
});
