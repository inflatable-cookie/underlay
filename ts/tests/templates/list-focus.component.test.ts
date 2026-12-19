// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { configureAuth } from "../../src/patterns/auth";
import { createToastStore, UNDERLAY_TOASTS_CONTEXT_KEY } from "../../src/patterns/toasts";
import MediaListPage from "../../src/templates/MediaListPage.svelte";
import SystemMediaTrashListCard from "../../src/templates/SystemMediaTrashListCard.svelte";
import SystemMediaTrashListPage from "../../src/templates/SystemMediaTrashListPage.svelte";
import UserSessionsList from "../../src/templates/UserSessionsList.svelte";
import UsersListPage from "../../src/templates/UsersListPage.svelte";
import ListFocusHarness from "../fixtures/ListFocusHarness.svelte";

beforeEach(() => {
	configureAuth({
		getToken: () => "token",
		onRefresh: async () => "token",
		getAuthLoading: () => false,
		getCurrentUser: () => ({ id: "user-1" }) as never,
	});
});

function toastContext() {
	return new Map([[UNDERLAY_TOASTS_CONTEXT_KEY, createToastStore()]]);
}

/** Long enough for a dialog to close, restore focus, and the list to recover. */
async function settle() {
	await new Promise((resolve) => setTimeout(resolve, 40));
}

function mediaItem(n: number, deletedAt: string | null = null) {
	return {
		id: `media-${n}`,
		kind: "image",
		title: `Image ${n}`,
		originalFilename: `image-${n}.png`,
		deletedAt,
	};
}

function card(title: string): HTMLElement {
	return screen.getByText(title).closest<HTMLElement>(".poodle-list-card")!;
}

function expectFocusInCard(title: string) {
	const focused = document.activeElement;
	expect(focused).not.toBe(document.body);
	expect(card(title).contains(focused)).toBe(true);
}

function renderMediaList(count: number) {
	let items = Array.from({ length: count }, (_, index) => mediaItem(index + 1));
	render(MediaListPage, {
		props: {
			dataLoader: async () => ({ data: items, total: items.length }),
			onDeleteMedia: async (id: string) => {
				items = items.filter((item) => item.id !== id);
			},
			onBatchDelete: async (ids: string[]) => {
				items = items.filter((item) => !ids.includes(item.id));
			},
		},
		context: toastContext(),
	});
}

async function trashFromCard(title: string) {
	await screen.findByText(title);
	const trigger = within(card(title)).getByRole("button", { name: "Media actions" });
	trigger.focus();
	await fireEvent.click(trigger);
	await fireEvent.click(await screen.findByRole("menuitem", { name: "Move to trash" }));
	const dialog = await screen.findByRole("alertdialog");
	const confirm = within(dialog).getByRole("button", { name: "Move to trash" });
	confirm.focus();
	await fireEvent.click(confirm);
	await waitFor(() => expect(screen.queryByText(title)).toBeNull());
	await settle();
}

describe("shared lists keep focus when the focused item is removed", () => {
	it("moves to the next card, then the previous one, then the empty state", async () => {
		renderMediaList(3);

		await trashFromCard("Image 2");
		expectFocusInCard("Image 3");

		await trashFromCard("Image 3");
		expectFocusInCard("Image 1");

		await trashFromCard("Image 1");
		const emptyState = document.activeElement as HTMLElement;
		expect(emptyState.classList.contains("poodle-empty-state")).toBe(true);
		// The temporary tab stop goes away once focus leaves.
		emptyState.blur();
		expect(emptyState.hasAttribute("tabindex")).toBe(false);
	});

	it("moves on after a batch action removes the selection", async () => {
		renderMediaList(3);
		await screen.findByText("Image 1");
		await fireEvent.click(screen.getByRole("button", { name: "Select items" }));
		const selected = card("Image 1");
		selected.focus();
		await fireEvent.click(selected);

		const bulkDelete = await waitFor(() => {
			const bar = document.querySelector<HTMLElement>(".poodle-bulk-action-bar")!;
			const button = within(bar).getByRole("button", { name: "Delete" });
			expect(button.hasAttribute("disabled")).toBe(false);
			return button;
		});
		bulkDelete.focus();
		await fireEvent.click(bulkDelete);
		const dialog = await screen.findByRole("alertdialog");
		const confirm = within(dialog).getByRole("button", { name: "Move to trash" });
		confirm.focus();
		await fireEvent.click(confirm);
		await waitFor(() => expect(screen.queryByText("Image 1")).toBeNull());
		await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
		await settle();

		expectFocusInCard("Image 2");
	});

	it("moves on after restore and purge from the media trash", async () => {
		let items = [1, 2, 3].map((n) => mediaItem(n, "2026-01-01T00:00:00Z"));
		const remove = async (media: { id: string }) => {
			items = items.filter((item) => item.id !== media.id);
		};
		render(SystemMediaTrashListPage, {
			props: {
				dataLoader: async () => ({ data: items, total: items.length }),
				restoreAction: remove,
				purgeAction: remove,
			},
			context: toastContext(),
		});

		await screen.findByText("Image 1");
		const restore = within(card("Image 1")).getByRole("button", { name: "Restore" });
		restore.focus();
		await fireEvent.click(restore);
		await waitFor(() => expect(screen.queryByText("Image 1")).toBeNull());
		await settle();
		expectFocusInCard("Image 2");

		const purge = within(card("Image 2")).getByRole("button", { name: "Delete" });
		purge.focus();
		await fireEvent.click(purge);
		const dialog = await screen.findByRole("alertdialog");
		const confirm = within(dialog).getByRole("button", { name: "Delete forever" });
		confirm.focus();
		await fireEvent.click(confirm);
		await waitFor(() => expect(screen.queryByText("Image 2")).toBeNull());
		await settle();
		expectFocusInCard("Image 3");
	});

	it("keeps the trash card buttons from following the card link", async () => {
		const onRestore = vi.fn();
		render(SystemMediaTrashListCard, {
			media: mediaItem(1, "2026-01-01T00:00:00Z"),
			href: "/media/media-1",
			onRestore,
		});

		for (const name of ["Restore", "Delete"]) {
			// `fireEvent` returns false once the default action is cancelled.
			expect(await fireEvent.click(screen.getByRole("button", { name }))).toBe(false);
		}
		expect(onRestore).toHaveBeenCalledOnce();
		expect(await screen.findByRole("alertdialog")).toBeTruthy();
	});

	it("keeps the trash card buttons from opening the card", async () => {
		const onClick = vi.fn();
		render(SystemMediaTrashListCard, {
			media: mediaItem(1, "2026-01-01T00:00:00Z"),
			onClick,
		});

		await fireEvent.click(screen.getByRole("button", { name: "Restore" }));
		expect(onClick).not.toHaveBeenCalled();
	});

	it("moves to the next table row", async () => {
		let users = [1, 2, 3].map((n) => ({
			id: `user-${n}`,
			email: `user-${n}@example.com`,
			status: "active",
			createdAt: "2026-01-01T00:00:00Z",
		}));
		render(UsersListPage, {
			props: {
				dataLoader: async () => ({ data: users as never, total: users.length }),
				onDeleteUser: async (id: string) => {
					users = users.filter((user) => user.id !== id);
				},
			},
			context: toastContext(),
		});

		const row = (await screen.findByText("user-2@example.com")).closest("tr")!;
		const trigger = within(row).getByRole("button", { name: /^Actions for/ });
		trigger.focus();
		users = users.filter((user) => user.id !== "user-2");
		await fireEvent.click(screen.getByRole("button", { name: "Refresh list" }));
		await waitFor(() => expect(screen.queryByText("user-2@example.com")).toBeNull());
		await settle();

		const next = screen.getByText("user-3@example.com").closest("tr")!;
		expect(next.contains(document.activeElement)).toBe(true);
	});

	it("moves to the next session when a revoked one leaves the list", async () => {
		let sessions = ["session-1", "session-2"].map((id) => ({
			id,
			status: "active",
			ipAddress: id,
			userAgent: null,
			createdAt: "2026-01-01T00:00:00Z",
			lastUsedAt: "2026-01-01T00:00:00Z",
		}));
		render(UserSessionsList, {
			props: {
				userId: "user-1",
				dataLoader: async () => ({ data: sessions, total: sessions.length }),
				revokeAction: async (session: { id: string }) => {
					sessions = sessions.filter((entry) => entry.id !== session.id);
				},
			},
			context: toastContext(),
		});

		const trigger = (await screen.findAllByRole("button", { name: /^Actions for/ }))[0]!;
		trigger.focus();
		await fireEvent.click(trigger);
		await fireEvent.click(await screen.findByRole("menuitem", { name: "Revoke" }));
		const dialog = await screen.findByRole("alertdialog");
		const confirm = within(dialog).getByRole("button", { name: "Revoke" });
		confirm.focus();
		await fireEvent.click(confirm);
		await waitFor(() => expect(screen.queryByText("session-1")).toBeNull());
		await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
		await settle();

		const next = screen.getByText("session-2").closest("tr")!;
		expect(next.contains(document.activeElement)).toBe(true);
	});

	it("focuses the replacement control when a revoked session stays in the list", async () => {
		let sessions = ["session-1", "session-2"].map((id) => ({
			id,
			status: "active",
			ipAddress: id,
			userAgent: null,
			createdAt: "2026-01-01T00:00:00Z",
			lastUsedAt: "2026-01-01T00:00:00Z",
		}));
		render(UserSessionsList, {
			props: {
				userId: "user-1",
				dataLoader: async () => ({ data: sessions, total: sessions.length }),
				revokeAction: async (session: { id: string }) => {
					sessions = sessions.map((entry) =>
						entry.id === session.id ? { ...entry, status: "revoked" } : entry,
					);
				},
			},
			context: toastContext(),
		});

		const trigger = (await screen.findAllByRole("button", { name: /^Actions for/ }))[0]!;
		trigger.focus();
		await fireEvent.click(trigger);
		await fireEvent.click(await screen.findByRole("menuitem", { name: "Revoke" }));
		const dialog = await screen.findByRole("alertdialog");
		const confirm = within(dialog).getByRole("button", { name: "Revoke" });
		confirm.focus();
		await fireEvent.click(confirm);
		await waitFor(() => expect(screen.queryByText("revoked")).not.toBeNull());
		await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
		await settle();

		const row = screen.getByText("session-1").closest("tr")!;
		const copyButton = within(row).getByRole("button", { name: /^Copy Session ID/ });
		expect(document.activeElement).toBe(copyButton);
	});

	it("keeps focus in the row when any list replaces the focused control", async () => {
		render(ListFocusHarness);
		const removeOne = screen.getByRole("button", { name: "Remove one" });
		removeOne.focus();
		await fireEvent.click(screen.getByTestId("replace-one"));
		await settle();

		expect(document.activeElement).toBe(screen.getByRole("button", { name: "View one" }));
	});

	it("does not move focus when a control is only disabled and every item stays", async () => {
		render(ListFocusHarness);
		const removeOne = screen.getByRole("button", { name: "Remove one" });
		removeOne.focus();
		await fireEvent.click(screen.getByTestId("disable-one"));
		await settle();
		expect(removeOne.hasAttribute("disabled")).toBe(true);
		expect(document.activeElement).toBe(document.body);
	});

	it("covers lists that bring their own items, empty state and heading", async () => {
		render(ListFocusHarness);
		const remove = async (name: string) => {
			const button = screen.getByRole("button", { name: `Remove ${name}` });
			button.focus();
			await fireEvent.click(button);
			await settle();
		};

		await remove("two");
		expect(document.activeElement).toBe(screen.getByRole("button", { name: "Remove three" }));
		await remove("three");
		expect(document.activeElement).toBe(screen.getByRole("button", { name: "Remove one" }));
		await remove("one");
		expect(document.activeElement).toBe(screen.getByRole("heading", { name: "Things" }));
	});

	it("leaves focus alone once the user has moved it", async () => {
		render(ListFocusHarness);
		const outside = screen.getByRole("button", { name: "Outside" });

		screen.getByRole("button", { name: "Remove two" }).focus();
		outside.focus();
		await fireEvent.click(screen.getByTestId("remove-two-later"));
		await settle();
		expect(document.activeElement).toBe(outside);

		// Clicking something that cannot take focus is still a move.
		const three = screen.getByRole("button", { name: "Remove three" });
		three.focus();
		await fireEvent.pointerDown(screen.getByTestId("blank"));
		three.blur();
		await fireEvent.click(screen.getByTestId("remove-three-later"));
		await settle();
		expect(document.activeElement).toBe(document.body);
	});

	it("does nothing when focus drops but no item is removed", async () => {
		const onRemove = vi.fn();
		render(ListFocusHarness, { onRemove });
		const one = screen.getByRole("button", { name: "Remove one" });
		one.focus();
		one.blur();
		await settle();
		expect(document.activeElement).toBe(document.body);
		expect(onRemove).not.toHaveBeenCalled();
	});
});
