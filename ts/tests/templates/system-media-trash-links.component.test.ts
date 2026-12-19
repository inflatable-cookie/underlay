// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/svelte";
import { configureAuth } from "../../src/patterns/auth";
import { createToastStore, UNDERLAY_TOASTS_CONTEXT_KEY } from "../../src/patterns/toasts";
import SystemMediaTrashListPage from "../../src/templates/SystemMediaTrashListPage.svelte";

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

const items = [
	{
		id: "media-1",
		kind: "image",
		title: "Image 1",
		originalFilename: "image-1.png",
		deletedAt: "2026-01-01T00:00:00Z",
	},
];

function renderTrash(props: Record<string, unknown> = {}) {
	render(SystemMediaTrashListPage, {
		props: {
			dataLoader: async () => ({ data: items, total: items.length }),
			restoreAction: async () => {},
			purgeAction: async () => {},
			...props,
		},
		context: toastContext(),
	});
}

async function card(title: string): Promise<HTMLElement> {
	await screen.findByText(title);
	return screen.getByText(title).closest<HTMLElement>(".poodle-list-card")!;
}

// The page header has its own back link, so only check the card's subtree.
function expectNoLink(item: HTMLElement) {
	expect(item.closest("a")).toBeNull();
	expect(item.querySelector("a")).toBeNull();
}

describe("media trash cards and links", () => {
	it("does not link trashed media by default", async () => {
		renderTrash();
		const item = await card("Image 1");

		expectNoLink(item);
		expect(item.tabIndex).toBe(-1);
		expect(item.hasAttribute("role")).toBe(false);
		expect(item.classList.contains("poodle-list-card--interactive")).toBe(false);
	});

	it("keeps Restore and Delete reachable without a card link", async () => {
		renderTrash();
		await card("Image 1");

		expect(screen.getByRole("button", { name: "Restore" })).toBeTruthy();
		expect(screen.getByRole("button", { name: "Delete" })).toBeTruthy();
	});

	it("links a card when the app passes getMediaHref", async () => {
		renderTrash({ getMediaHref: (media: { id: string }) => `/media/${media.id}` });
		const item = await card("Image 1");

		expect(item.tagName).toBe("A");
		expect(item.getAttribute("href")).toBe("/media/media-1");
	});

	it("does not link when getMediaHref returns null", async () => {
		renderTrash({ getMediaHref: () => null });

		expectNoLink(await card("Image 1"));
	});

	it("calls onMediaClick on click and Enter instead of linking", async () => {
		const onMediaClick = vi.fn();
		renderTrash({
			onMediaClick,
			getMediaHref: (media: { id: string }) => `/media/${media.id}`,
		});
		const item = await card("Image 1");

		expectNoLink(item);
		expect(item.tabIndex).toBe(0);
		expect(item.getAttribute("role")).toBe("button");

		await fireEvent.click(item);
		expect(onMediaClick).toHaveBeenCalledTimes(1);
		expect(onMediaClick.mock.calls[0]?.[0]).toMatchObject({ id: "media-1" });

		await fireEvent.keyDown(item, { key: "Enter" });
		expect(onMediaClick).toHaveBeenCalledTimes(2);
	});
});
