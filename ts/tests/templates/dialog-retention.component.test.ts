// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import EntityActionsMenu from "../../src/templates/EntityActionsMenu.svelte";
import MediaListCard from "../../src/templates/MediaListCard.svelte";
import SystemMediaTrashListCard from "../../src/templates/SystemMediaTrashListCard.svelte";
import MediaActionsMenuRestoreHarness from "../fixtures/MediaActionsMenuRestoreHarness.svelte";

const media = {
	id: "media-1",
	kind: "image",
	title: "Example image",
	originalFilename: "example.png",
	deletedAt: null,
};

const deletedMedia = {
	id: "media-2",
	kind: "image",
	title: "Deleted image",
	originalFilename: "deleted.png",
	deletedAt: "2026-01-01T00:00:00Z",
};

describe("retained dialogs", () => {
	it("unmounts closed card dialogs so they add no sibling element to the grid", async () => {
		const listCard = render(MediaListCard, { media, onDelete: vi.fn() });
		expect(listCard.container.childElementCount).toBe(1);

		const cardTrigger = screen.getByRole("button", { name: "Media actions" });
		cardTrigger.focus();
		await fireEvent.click(cardTrigger);
		await fireEvent.click(await screen.findByRole("menuitem", { name: "Move to trash" }));
		const dialog = await screen.findByRole("alertdialog");
		await fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
		await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
		await waitFor(() => expect(listCard.container.childElementCount).toBe(1));
		// Poodle 0.6.5 returns focus just after the dialog closes, not during close.
		await waitFor(() => expect(document.activeElement).toBe(cardTrigger));
		listCard.unmount();

		const trashCard = render(SystemMediaTrashListCard, {
			media: deletedMedia as never,
			onPurge: vi.fn(),
		});
		expect(trashCard.container.childElementCount).toBe(1);

		const deleteTrigger = screen.getByRole("button", { name: "Delete" });
		await fireEvent.click(deleteTrigger);
		const trashDialog = await screen.findByRole("alertdialog");
		await fireEvent.click(within(trashDialog).getByRole("button", { name: "Cancel" }));
		await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
		await waitFor(() => expect(trashCard.container.childElementCount).toBe(1));
		trashCard.unmount();

		const actionsMenu = render(EntityActionsMenu, {
			triggerAriaLabel: "Record actions",
			onEdit: vi.fn(),
		});
		expect(actionsMenu.container.childElementCount).toBe(1);
	});

	it("passes the original media object to purge and restore callbacks", async () => {
		const onPurge = vi.fn();
		const trashCard = render(SystemMediaTrashListCard, {
			media: deletedMedia as never,
			onPurge,
		});
		await fireEvent.click(screen.getByRole("button", { name: "Delete" }));
		const dialog = await screen.findByRole("alertdialog");
		await fireEvent.click(within(dialog).getByRole("button", { name: "Delete forever" }));
		await waitFor(() => expect(onPurge).toHaveBeenCalledOnce());

		const purged = onPurge.mock.calls[0]![0];
		expect(purged).toBe(deletedMedia);
		expect(() => structuredClone(purged)).not.toThrow();
		trashCard.unmount();

		const restoreAction = vi.fn(async () => {});
		render(MediaActionsMenuRestoreHarness, { media: deletedMedia, restoreAction });
		const trigger = screen.getByRole("button", { name: "Media actions" });
		await fireEvent.click(trigger);
		await fireEvent.click(await screen.findByRole("menuitem", { name: "Restore media" }));
		const restoreDialog = await screen.findByRole("alertdialog");
		await fireEvent.click(within(restoreDialog).getByRole("button", { name: "Restore" }));
		await waitFor(() => expect(restoreAction).toHaveBeenCalledOnce());

		const restored = restoreAction.mock.calls[0]![0];
		expect(restored).toBe(deletedMedia);
		expect(() => structuredClone(restored)).not.toThrow();
	});
});
