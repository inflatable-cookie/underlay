import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { configureAuth } from "../../src/patterns/auth";
import EntityDetailPage from "../../src/templates/EntityDetailPage.svelte";
import EntityList from "../../src/templates/EntityList.svelte";
import MediaListCard from "../../src/templates/MediaListCard.svelte";
import SystemMediaTrashListCard from "../../src/templates/SystemMediaTrashListCard.svelte";
import UserTabsHarness from "../fixtures/UserTabsHarness.svelte";

// Unmounting an AlertDialog while its `onConfirm` is running makes Svelte warn
// `derived_inert`, so every shared confirm flow must close without warnings.
let warn: ReturnType<typeof vi.spyOn>;

beforeEach(() => {
	configureAuth({
		getToken: () => "token",
		onRefresh: async () => "token",
		getAuthLoading: () => false,
		getCurrentUser: () => ({ id: "user-1" }) as never,
	});
	warn = vi.spyOn(console, "warn");
});

afterEach(() => warn.mockRestore());

async function expectCleanClose() {
	await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
	await new Promise((resolve) => setTimeout(resolve, 0));
	expect(warn.mock.calls.flat().join("\n")).not.toContain("derived_inert");
}

const media = { id: "media-1", kind: "image", title: "Sunset" };

describe("confirm dialogs close without tearing down mid-confirm", () => {
	it("trashes media from the list card", async () => {
		const onDelete = vi.fn();
		render(MediaListCard, { media, onDelete });

		await fireEvent.click(screen.getByRole("button", { name: "Media actions" }));
		await fireEvent.click(await screen.findByRole("menuitem", { name: "Move to trash" }));
		await fireEvent.click(await screen.findByRole("button", { name: "Move to trash" }));

		await expectCleanClose();
		expect(onDelete).toHaveBeenCalledExactlyOnceWith("media-1");
	});

	it("does not trash media when the dialog is cancelled", async () => {
		const onDelete = vi.fn();
		render(MediaListCard, { media, onDelete });

		await fireEvent.click(screen.getByRole("button", { name: "Media actions" }));
		await fireEvent.click(await screen.findByRole("menuitem", { name: "Move to trash" }));
		await fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));

		await expectCleanClose();
		expect(onDelete).not.toHaveBeenCalled();
	});

	it("purges media from the trash card", async () => {
		const onPurge = vi.fn();
		render(SystemMediaTrashListCard, { media: media as never, href: "/media/media-1", onPurge });

		await fireEvent.click(screen.getByRole("button", { name: "Delete" }));
		await fireEvent.click(await screen.findByRole("button", { name: "Delete forever" }));

		await expectCleanClose();
		expect(onPurge).toHaveBeenCalledOnce();
	});

	it("confirms a detail page action", async () => {
		const handler = vi.fn(async () => {});
		render(EntityDetailPage<{ id: string }>, {
			title: "Project",
			item: { id: "1" },
			actions: [{ label: "Archive", confirm: true, handler }],
		});

		await fireEvent.click(screen.getByRole("button", { name: "Project actions", expanded: false }));
		await fireEvent.click(await screen.findByRole("menuitem", { name: "Archive" }));
		await fireEvent.click(await screen.findByRole("button", { name: "Archive" }));

		await expectCleanClose();
		expect(handler).toHaveBeenCalledOnce();
	});

	it("confirms a session revoke", async () => {
		render(UserTabsHarness);
		await fireEvent.click(screen.getByTestId("activate-sessions"));
		await fireEvent.click(await screen.findByRole("button", { name: /^Actions for/ }));
		await fireEvent.click(await screen.findByRole("menuitem", { name: "Revoke" }));
		await fireEvent.click(await screen.findByRole("button", { name: "Revoke" }));

		await expectCleanClose();
		expect(screen.getByTestId("last-revoked").textContent).toBe("session-1");
	});

	it("confirms a batch action", async () => {
		const handler = vi.fn(async () => {});
		render(EntityList<{ id: string; name: string }>, {
			title: "Projects",
			columns: [{ id: "name", label: "Name" }],
			presentation: "table",
			dataLoader: async () => ({ data: [{ id: "1", name: "Mars" }], total: 1 }),
			batchActions: [{ id: "delete", label: "Delete", confirm: true, handler }],
		});

		await fireEvent.click(await screen.findByRole("button", { name: "Select items" }));
		await fireEvent.click(screen.getByRole("checkbox", { name: "Select row Mars" }));
		await fireEvent.click(screen.getByRole("button", { name: "Delete" }));
		const dialog = await screen.findByRole("alertdialog");
		await fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));

		await expectCleanClose();
		expect(handler).toHaveBeenCalledOnce();
	});
});
