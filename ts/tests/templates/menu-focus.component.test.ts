// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { configureAuth } from "../../src/patterns/auth";
import AdminUserMenu from "../../src/templates/AdminUserMenu.svelte";
import EntityActionsMenu from "../../src/templates/EntityActionsMenu.svelte";
import EntityDetailPage from "../../src/templates/EntityDetailPage.svelte";
import MediaActionsMenu from "../../src/templates/MediaActionsMenu.svelte";
import MediaListCard from "../../src/templates/MediaListCard.svelte";
import SystemMediaTrashListCard from "../../src/templates/SystemMediaTrashListCard.svelte";
import MediaActionsMenuCustomTriggerHarness from "../fixtures/MediaActionsMenuCustomTriggerHarness.svelte";
import UserTabsHarness from "../fixtures/UserTabsHarness.svelte";
import MediaActionsMenuStatefulTriggerHarness from "../fixtures/MediaActionsMenuStatefulTriggerHarness.svelte";

const media = {
	id: "media-1",
	title: "Example image",
	originalFilename: "example.png",
	deletedAt: null,
};

const deletedMedia = {
	id: "media-2",
	title: "Deleted image",
	originalFilename: "deleted.png",
	deletedAt: "2026-01-01T00:00:00Z",
};

beforeEach(() => {
	configureAuth({
		getToken: () => "token",
		onRefresh: async () => "token",
		getAuthLoading: () => false,
		getCurrentUser: () => ({ id: "user-1" }) as never,
	});
});

async function waitForFocusRestore() {
	await new Promise((resolve) => setTimeout(resolve, 25));
}

function expectSingleMenuTriggerTabStop(trigger: HTMLElement) {
	const wrapper = trigger.closest(".poodle-menu__trigger");
	expect(wrapper?.getAttribute("role")).toBeNull();
	expect(wrapper?.getAttribute("tabindex")).toBeNull();
	expect(trigger.getAttribute("tabindex")).not.toBe("-1");
	expect(trigger.getAttribute("aria-expanded")).toBe("false");
	expect(trigger.getAttribute("aria-haspopup")).toBe("menu");
}

async function openMenu(trigger: HTMLElement) {
	trigger.focus();
	await fireEvent.click(trigger);
	expect(trigger.getAttribute("aria-expanded")).toBe("true");
	const items = await screen.findAllByRole("menuitem");
	const tabStops = items.filter((item) => item.getAttribute("tabindex") !== "-1");
	expect(tabStops).toHaveLength(1);
	return items;
}

describe("menu trigger focus and disclosure state", () => {
	it("keeps one tab stop, exposes expanded state, and returns focus after Escape and an action", async () => {
		const onEdit = vi.fn();
		render(EntityActionsMenu, {
			triggerAriaLabel: "Record actions",
			onEdit,
		});

		const trigger = screen.getByRole("button", { name: "Record actions" });
		expectSingleMenuTriggerTabStop(trigger);

		let items = await openMenu(trigger);
		await fireEvent.keyDown(items[0]!, { key: "Escape" });
		await waitForFocusRestore();
		expect(screen.queryByRole("menuitem")).toBeNull();
		expect(trigger.getAttribute("aria-expanded")).toBe("false");
		expect(document.activeElement).toBe(trigger);

		items = await openMenu(trigger);
		const edit = items.find((item) => item.getAttribute("aria-label") === "Edit");
		if (!edit) throw new Error("Edit menu item is missing");
		await fireEvent.click(edit);
		await waitForFocusRestore();
		expect(onEdit).toHaveBeenCalledOnce();
		expect(trigger.getAttribute("aria-expanded")).toBe("false");
		expect(document.activeElement).toBe(trigger);
	});

	it("returns focus after cancelling the EntityActionsMenu delete dialog", async () => {
		const execute = vi.fn(async () => {});
		render(EntityActionsMenu, {
			triggerAriaLabel: "Record actions",
			deleteConfig: {
				entityLabel: "Example item",
				title: "Delete item?",
				description: "This cannot be undone.",
				confirmLabel: "Delete",
				execute,
			},
		});

		const trigger = screen.getByRole("button", { name: "Record actions" });
		await openMenu(trigger);
		await fireEvent.click(await screen.findByRole("menuitem", { name: "Delete" }));
		const dialog = await screen.findByRole("alertdialog");
		await fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));

		await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
		await waitForFocusRestore();
		expect(execute).not.toHaveBeenCalled();
		expect(document.activeElement).toBe(trigger);
		expect(trigger.getAttribute("aria-expanded")).toBe("false");
	});

	it("keeps MediaActionsMenu focus through Escape, replace, and cancelling restore", async () => {
		const onReplaceRequest = vi.fn();
		const restoreAction = vi.fn(async () => {});
		render(MediaActionsMenu, {
			media: deletedMedia,
			restoreAction,
			onReplaceRequest,
		});

		const trigger = screen.getByRole("button", { name: "Media actions" });
		expectSingleMenuTriggerTabStop(trigger);

		let items = await openMenu(trigger);
		await fireEvent.keyDown(items[0]!, { key: "Escape" });
		await waitForFocusRestore();
		expect(document.activeElement).toBe(trigger);
		expect(trigger.getAttribute("aria-expanded")).toBe("false");

		await openMenu(trigger);
		await fireEvent.click(await screen.findByRole("menuitem", { name: "Restore media" }));
		const dialog = await screen.findByRole("alertdialog");
		await fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
		await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
		await waitForFocusRestore();
		expect(restoreAction).not.toHaveBeenCalled();
		expect(document.activeElement).toBe(trigger);
		expect(trigger.getAttribute("aria-expanded")).toBe("false");
	});

	it("returns focus after a MediaActionsMenu action", async () => {
		const onReplaceRequest = vi.fn();
		render(MediaActionsMenu, { media, onReplaceRequest });

		const trigger = screen.getByRole("button", { name: "Media actions" });
		await openMenu(trigger);
		const replace = await screen.findByRole("menuitem", { name: "Replace file" });
		await fireEvent.click(replace);
		await waitForFocusRestore();
		expect(onReplaceRequest).toHaveBeenCalledOnce();
		expect(document.activeElement).toBe(trigger);
		expect(trigger.getAttribute("aria-expanded")).toBe("false");
	});

	it("keeps zero-argument custom triggers working and passes expanded and hasPopup to stateful ones", async () => {
		const zeroArg = render(MediaActionsMenuCustomTriggerHarness);
		const zeroArgTrigger = screen.getByRole("button", { name: "Custom media actions" });
		await fireEvent.click(zeroArgTrigger);
		expect(await screen.findByRole("menuitem", { name: "Replace file" })).toBeTruthy();
		await fireEvent.keyDown(screen.getByRole("menuitem", { name: "Replace file" }), {
			key: "Escape",
		});
		zeroArg.unmount();

		render(MediaActionsMenuStatefulTriggerHarness);
		const trigger = screen.getByTestId("stateful-trigger");
		expect(trigger.getAttribute("aria-expanded")).toBe("false");
		expect(trigger.getAttribute("aria-haspopup")).toBe("menu");
		await fireEvent.click(trigger);
		expect(await screen.findByRole("menuitem", { name: "Replace file" })).toBeTruthy();
		expect(trigger.getAttribute("aria-expanded")).toBe("true");
		await fireEvent.keyDown(screen.getByRole("menuitem", { name: "Replace file" }), {
			key: "Escape",
		});
		await waitForFocusRestore();
		expect(trigger.getAttribute("aria-expanded")).toBe("false");
		expect(document.activeElement).toBe(trigger);
	});

	it("keeps EntityDetailPage menu state and focus through Escape, action, and dialog cancel", async () => {
		const handler = vi.fn();
		const confirmHandler = vi.fn(async () => {});
		render(EntityDetailPage<{ id: string }>, {
			title: "Project",
			item: { id: "1" },
			actions: [
				{ label: "Open", handler },
				{ label: "Archive", confirm: true, handler: confirmHandler },
			],
		});

		const trigger = screen.getByRole("button", { name: "Project actions" });
		expectSingleMenuTriggerTabStop(trigger);

		const items = await openMenu(trigger);
		await fireEvent.keyDown(items[0]!, { key: "Escape" });
		await waitForFocusRestore();
		expect(document.activeElement).toBe(trigger);
		expect(trigger.getAttribute("aria-expanded")).toBe("false");

		await openMenu(trigger);
		await fireEvent.click(await screen.findByRole("menuitem", { name: "Open" }));
		await waitForFocusRestore();
		expect(handler).toHaveBeenCalledOnce();
		expect(document.activeElement).toBe(trigger);

		await openMenu(trigger);
		await fireEvent.click(await screen.findByRole("menuitem", { name: "Archive" }));
		const dialog = await screen.findByRole("alertdialog");
		await fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
		await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
		await waitForFocusRestore();
		expect(confirmHandler).not.toHaveBeenCalled();
		expect(document.activeElement).toBe(trigger);
		expect(trigger.getAttribute("aria-expanded")).toBe("false");
	});

	it("returns focus after cancelling a dialog opened from a list card menu and the user menu", async () => {
		const onDelete = vi.fn();
		render(MediaListCard, { media, onDelete });
		const cardTrigger = screen.getByRole("button", { name: "Media actions" });
		cardTrigger.focus();
		await fireEvent.click(cardTrigger);
		await fireEvent.click(await screen.findByRole("menuitem", { name: "Move to trash" }));
		let dialog = await screen.findByRole("alertdialog");
		await fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
		await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
		await waitForFocusRestore();
		expect(onDelete).not.toHaveBeenCalled();
		expect(document.activeElement).toBe(cardTrigger);

		render(AdminUserMenu, {
			displayName: "Ada Lovelace",
			roles: ["admin"],
			onLogout: vi.fn(),
		});
		const userTrigger = screen.getAllByRole("button", { name: /Ada Lovelace/i }).at(-1)!;
		userTrigger.focus();
		await fireEvent.click(userTrigger);
		await fireEvent.click(await screen.findByRole("button", { name: "Log out" }));
		dialog = await screen.findByRole("alertdialog");
		await fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
		await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
		await waitForFocusRestore();
		expect(document.activeElement).toBe(userTrigger);
	});

	it("returns focus after cancelling dialogs opened from row actions and footer buttons", async () => {
		render(UserTabsHarness);
		await fireEvent.click(screen.getByTestId("activate-sessions"));
		const rowTrigger = await screen.findByRole("button", { name: /^Actions for/ });
		rowTrigger.focus();
		await fireEvent.click(rowTrigger);
		await fireEvent.click(await screen.findByRole("menuitem", { name: "Revoke" }));
		let dialog = await screen.findByRole("alertdialog");
		await fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
		await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
		await waitForFocusRestore();
		expect(document.activeElement).toBe(rowTrigger);

		render(SystemMediaTrashListCard, {
			media: {
				id: "media-3",
				kind: "image",
				title: "Trashed image",
				deletedAt: "2026-01-01T00:00:00Z",
			} as never,
			onPurge: vi.fn(),
		});
		const deleteTrigger = screen.getByRole("button", { name: "Delete" });
		deleteTrigger.focus();
		await fireEvent.click(deleteTrigger);
		dialog = await screen.findByRole("alertdialog");
		await fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
		await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
		await waitForFocusRestore();
		expect(document.activeElement).toBe(deleteTrigger);
	});

	it("gives the user menu one real button that tracks the popover", async () => {
		const onNavigate = vi.fn();
		const onLogout = vi.fn();
		render(AdminUserMenu, {
			displayName: "Ada Lovelace",
			roles: ["admin"],
			variant: "mobile",
			onNavigate,
			onLogout,
		});

		const trigger = screen.getByRole("button", { name: /Ada Lovelace/i });
		expect(trigger.tagName).toBe("BUTTON");
		const wrapper = trigger.closest(".poodle-popover__trigger")!;
		expect(wrapper.getAttribute("role")).toBeNull();
		expect(wrapper.getAttribute("tabindex")).toBeNull();
		expect(trigger.getAttribute("aria-haspopup")).toBe("dialog");
		expect(trigger.getAttribute("aria-expanded")).toBe("false");

		trigger.focus();
		await fireEvent.click(trigger);
		expect(trigger.getAttribute("aria-expanded")).toBe("true");
		await fireEvent.keyDown(screen.getByRole("link", { name: "Account" }), { key: "Escape" });
		await waitForFocusRestore();
		expect(trigger.getAttribute("aria-expanded")).toBe("false");
		expect(document.activeElement).toBe(trigger);

		// Closing a mobile overlay here would unmount the confirm dialog.
		await fireEvent.click(trigger);
		await fireEvent.click(await screen.findByRole("button", { name: "Log out" }));
		let dialog = await screen.findByRole("alertdialog");
		await fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
		await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
		await waitForFocusRestore();
		expect(onNavigate).not.toHaveBeenCalled();
		expect(document.activeElement).toBe(trigger);

		await fireEvent.click(trigger);
		await fireEvent.click(await screen.findByRole("button", { name: "Log out" }));
		dialog = await screen.findByRole("alertdialog");
		await fireEvent.click(within(dialog).getByRole("button", { name: "Log out" }));
		await waitFor(() => expect(onNavigate).toHaveBeenCalledOnce());
		expect(onLogout).toHaveBeenCalledOnce();
	});
});
