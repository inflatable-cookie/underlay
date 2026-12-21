// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { createRawSnippet } from "svelte";

import type { ToastStore } from "../../src/patterns/toasts";
import { clearNavigationContext, pushNavigationContext } from "../../src/patterns/navigation";
import AdminDashboardPage from "../../src/templates/AdminDashboardPage.svelte";
import AdminUserMenu from "../../src/templates/AdminUserMenu.svelte";
import UsersListPage from "../../src/templates/UsersListPage.svelte";
import UserForm from "../../src/templates/UserForm.svelte";
import { configureAuth } from "../../src/patterns/auth";
import AdminListEmptyHarness from "../fixtures/AdminListEmptyHarness.svelte";
import AdminNavListHarness from "../fixtures/AdminNavListHarness.svelte";
import EntityTrashPageHarness from "../fixtures/EntityTrashPageHarness.svelte";
import EntityActionsMenuHarness from "../fixtures/EntityActionsMenuHarness.svelte";

const navigateBackMock = vi.hoisted(() => vi.fn(() => "/"));

vi.mock("../../src/client/navigation", async (importOriginal) => ({
	...(await importOriginal<typeof import("../../src/client/navigation")>()),
	navigateBack: navigateBackMock,
}));

beforeEach(() => {
	clearNavigationContext();
	navigateBackMock.mockClear();
});

function createToastStoreSpy(): ToastStore & { push: ReturnType<typeof vi.fn> } {
	return {
		toasts: { subscribe: () => () => {} },
		push: vi.fn(() => "toast-1"),
		dismiss: vi.fn(),
		clear: vi.fn(),
	};
}

describe("templates/AdminNavList", () => {
	it("expands and collapses a section via its toggle with aria-controls linkage", async () => {
		render(AdminNavListHarness);

		expect(screen.queryByRole("link", { name: "Pages" })).toBeNull();
		const toggle = screen.getByRole("button", { name: "Content" });
		expect(toggle.getAttribute("aria-expanded")).toBe("false");
		expect(toggle.getAttribute("aria-controls")).toBeNull();

		await fireEvent.click(toggle);
		const pagesLink = await screen.findByRole("link", { name: "Pages" });
		expect(pagesLink).toBeTruthy();
		expect(toggle.getAttribute("aria-expanded")).toBe("true");
		const controlsId = toggle.getAttribute("aria-controls");
		expect(controlsId).toBeTruthy();
		const childList = document.getElementById(controlsId!);
		expect(childList?.tagName).toBe("UL");
		expect(childList?.contains(pagesLink)).toBe(true);

		await fireEvent.click(toggle);
		expect(screen.queryByRole("link", { name: "Pages" })).toBeNull();
		expect(toggle.getAttribute("aria-expanded")).toBe("false");
		expect(toggle.getAttribute("aria-controls")).toBeNull();
	});

	it("auto-expands the current section and marks active links with aria-current='page'", async () => {
		render(AdminNavListHarness, {
			currentSection: "content",
			currentPath: "/content/pages",
		});

		const pagesLink = await screen.findByRole("link", { name: "Pages" });
		expect(pagesLink.className).toContain("admin-nav__link--active");
		expect(pagesLink.getAttribute("aria-current")).toBe("page");
		const overviewLink = screen.getByRole("link", { name: "Overview" });
		expect(overviewLink.getAttribute("aria-current")).toBeNull();
		// Other sections stay collapsed.
		expect(screen.queryByRole("link", { name: "Jobs" })).toBeNull();
	});

	it("marks active top-level links with aria-current='page'", () => {
		render(AdminNavListHarness, {
			currentPath: "/",
		});

		const overviewLink = screen.getByRole("link", { name: "Overview" });
		expect(overviewLink.getAttribute("aria-current")).toBe("page");
	});

	it("suppresses the active state for excluded child hrefs", async () => {
		render(AdminNavListHarness, {
			currentSection: "content",
			currentPath: "/content/archived/hidden",
		});

		const archivedLink = await screen.findByRole("link", { name: "Archived" });
		expect(archivedLink.className).not.toContain("admin-nav__link--active");
	});

	it.each(["desktop", "mobile"] as const)(
		"renders optional end labels in %s navigation",
		async (variant) => {
			const view = render(AdminNavListHarness, {
				variant,
				currentSection: "content",
				withLabels: true,
			});
			expect(screen.getByRole("link", { name: "Overview 0" })).toBeTruthy();
			expect(await screen.findByRole("link", { name: "Pages 12" })).toBeTruthy();
			expect(
				screen.getByRole("link", { name: "Trash" }).querySelector(".admin-nav__end-label"),
			).toBeNull();
			view.unmount();
			render(AdminNavListHarness, { variant, currentSection: "content" });
			expect(
				screen.getByRole("link", { name: "Overview" }).querySelector(".admin-nav__end-label"),
			).toBeNull();
			expect(
				(await screen.findByRole("link", { name: "Pages" })).querySelector(".admin-nav__end-label"),
			).toBeNull();
		},
	);

	it("calls onNavigate when a nav link is clicked", async () => {
		const onNavigate = vi.fn();
		render(AdminNavListHarness, { currentSection: "content", onNavigate });

		const pagesLink = await screen.findByRole("link", { name: "Pages" });
		pagesLink.addEventListener("click", (event) => event.preventDefault(), { once: true });
		await fireEvent.click(pagesLink);
		expect(onNavigate).toHaveBeenCalledTimes(1);
	});
});

describe("admin list defaults and empty states", () => {
	beforeEach(() => {
		configureAuth({
			getToken: () => "token",
			onRefresh: async () => "token",
			getAuthLoading: () => false,
			getCurrentUser: () => ({ id: "1" }),
		});
	});

	it.each(["page", "media"] as const)(
		"opens %s filters by default and honors explicit collapse",
		async (mode) => {
			const view = render(AdminListEmptyHarness, { mode });
			expect(await screen.findByRole("button", { name: "Hide filters" })).toBeTruthy();
			view.unmount();
			render(AdminListEmptyHarness, { mode, filterToolbarCollapsed: true });
			expect(await screen.findByRole("button", { name: /^Show filters/ })).toBeTruthy();
		},
	);

	it.each(["standalone", "embedded", "page"] as const)(
		"preserves %s empty fallbacks",
		async (mode) => {
			render(AdminListEmptyHarness, { mode });
			expect(
				await screen.findByText(mode === "standalone" ? "No widgets found" : "No items found"),
			).toBeTruthy();
			expect(screen.getByText("Try adjusting your filters or create a new item.")).toBeTruthy();
			expect(screen.queryByRole("button", { name: "Custom action" })).toBeNull();
			if (mode === "standalone")
				expect(
					within(screen.getByRole("region", { name: "No widgets found" })).getByRole("button", {
						name: "Add",
					}),
				).toBeTruthy();
		},
	);

	it.each(["standalone", "embedded", "page"] as const)(
		"uses the filtered fallback for %s empty results",
		async (mode) => {
			render(AdminListEmptyHarness, { mode, filtered: true });
			expect(await screen.findByText("Try adjusting your filters or add a new item.")).toBeTruthy();
		},
	);

	it.each(["standalone", "embedded", "page"] as const)(
		"renders %s overrides for filtered empty results",
		async (mode) => {
			render(AdminListEmptyHarness, {
				mode,
				filtered: true,
				emptyTitle: "No widgets",
				emptyMessage: "Change the search",
				withActions: true,
			});
			expect(await screen.findByText("No widgets")).toBeTruthy();
			expect(screen.getByText("Change the search")).toBeTruthy();
			expect(screen.getByRole("button", { name: "Custom action" })).toBeTruthy();
			expect(
				within(screen.getByRole("region", { name: "No widgets" })).queryByRole("button", {
					name: "Add",
				}),
			).toBeNull();
		},
	);

	it("falls back independently when only one empty prop is supplied", async () => {
		render(AdminListEmptyHarness, { emptyTitle: "Custom title" });
		expect(await screen.findByText("Custom title")).toBeTruthy();
		expect(screen.getByText("Try adjusting your filters or create a new item.")).toBeTruthy();
	});

	it("forwards empty-state props through UsersListPage", async () => {
		const emptyActions = createRawSnippet(() => ({
			render: () => '<button type="button">Custom empty action</button>',
		}));
		render(UsersListPage, {
			query: { page: 1, limit: 30 },
			onQueryChange: vi.fn(),
			dataLoader: async () => ({ data: [], total: 0 }),
			emptyTitle: "No team members",
			emptyMessage: "Invite someone to get started.",
			emptyActions,
		});

		expect(await screen.findByText("No team members")).toBeTruthy();
		expect(screen.getByText("Invite someone to get started.")).toBeTruthy();
		expect(screen.getByRole("button", { name: "Custom empty action" })).toBeTruthy();
	});

	it.each([
		{ canAdd: true, expectedCount: 2 },
		{ canAdd: false, expectedCount: 0 },
	])(
		"shows UsersListPage add actions according to canAdd=$canAdd",
		async ({ canAdd, expectedCount }) => {
			render(UsersListPage, {
				query: { page: 1, limit: 30 },
				onQueryChange: vi.fn(),
				dataLoader: async () => ({ data: [], total: 0 }),
				canAdd,
			});

			await screen.findByText("No items found");
			expect(screen.queryAllByRole("button", { name: "Add user" })).toHaveLength(expectedCount);
		},
	);
});

describe("templates/AdminDashboardPage", () => {
	it("renders the caller's backHref when no navigation context exists", async () => {
		render(AdminDashboardPage, { backHref: "/overview", backLabel: "Back to overview" });

		const backLink = await screen.findByRole("link", { name: /back to overview/i });
		expect(backLink.getAttribute("href")).toBe("/overview");
	});

	it("adopts contextual back info once navigation context is available", async () => {
		pushNavigationContext({ label: "Users", href: "/users?page=2", type: "list" });

		render(AdminDashboardPage, { backHref: "/fallback", backLabel: "Back" });

		const backLink = await screen.findByRole("link", { name: /back to users/i });
		expect(backLink.getAttribute("href")).toBe("/users?page=2");
	});

	it("renders nothing back-related when no backHref is supplied", () => {
		render(AdminDashboardPage, { title: "Dashboard" });
		expect(screen.queryByRole("link")).toBeNull();
	});

	it("keys and renders each configured section", () => {
		const content = (text: string) => createRawSnippet(() => ({ render: () => `<p>${text}</p>` }));

		render(AdminDashboardPage, {
			title: "Dashboard",
			sections: [
				{ id: "stats", title: "Stats", content: content("stats section") },
				{ id: "activity", title: "Activity", content: content("activity section") },
			],
		});

		expect(screen.getByText("Stats")).toBeTruthy();
		expect(screen.getByText("Activity")).toBeTruthy();
		expect(screen.getByText("stats section")).toBeTruthy();
		expect(screen.getByText("activity section")).toBeTruthy();
		expect(document.querySelector('[data-section="stats"]')).toBeTruthy();
		expect(document.querySelector('[data-section="activity"]')).toBeTruthy();
	});
});

describe("templates/EntityTrashPage", () => {
	it("renders loading and error states instead of the list", async () => {
		const { unmount } = render(EntityTrashPageHarness, { loading: true });
		expect(screen.getByText("Loading...")).toBeTruthy();
		unmount();

		render(EntityTrashPageHarness, { error: "Trash failed to load" });
		expect(await screen.findByText("Trash failed to load")).toBeTruthy();
		expect(screen.queryByText("Trash is empty")).toBeNull();
	});

	it("renders the empty state when there are no items", async () => {
		render(EntityTrashPageHarness, { items: [] });

		expect(await screen.findByText("Trash is empty")).toBeTruthy();
		expect(screen.getByText("Deleted chapters will appear here.")).toBeTruthy();
	});

	it("renders each item through renderItem and shows the status message", async () => {
		render(EntityTrashPageHarness, {
			items: [
				{ id: "1", title: "G2019 Machines in motion" },
				{ id: "2", title: "G2020 Waves" },
			],
			statusMessage: "Chapter restored",
		});

		expect(await screen.findByTestId("trash-item-1")).toBeTruthy();
		expect(screen.getByTestId("trash-item-2")).toBeTruthy();
		expect(screen.getByText("Chapter restored")).toBeTruthy();
		expect(screen.queryByText("Trash is empty")).toBeNull();
	});
});

describe("templates/EntityActionsMenu", () => {
	it("opens the confirm dialog from the menu and executes on confirm", async () => {
		const execute = vi.fn(async () => {});
		const onDeleteSuccess = vi.fn();
		render(EntityActionsMenuHarness, { execute, onDeleteSuccess });

		await fireEvent.click(screen.getByTestId("action-delete"));

		const dialog = await screen.findByRole("alertdialog");
		expect(dialog.textContent).toContain("Purge chapter?");
		expect(dialog.textContent).toContain("G2019 Machines in motion");

		await fireEvent.click(within(dialog).getByRole("button", { name: "Purge" }));

		await waitFor(() => {
			expect(execute).toHaveBeenCalledTimes(1);
			expect(onDeleteSuccess).toHaveBeenCalledTimes(1);
		});
		expect(screen.queryByRole("alertdialog")).toBeNull();
	});

	it("cancels the dialog without executing", async () => {
		const execute = vi.fn(async () => {});
		render(EntityActionsMenuHarness, { execute });

		await fireEvent.click(screen.getByTestId("action-delete"));
		expect(await screen.findByRole("alertdialog")).toBeTruthy();

		await fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

		await waitFor(() => {
			expect(screen.queryByRole("alertdialog")).toBeNull();
		});
		expect(execute).not.toHaveBeenCalled();
	});

	it("pushes an error toast and keeps the dialog open when execute fails", async () => {
		const toastStore = createToastStoreSpy();
		const execute = vi.fn(async () => {
			throw new Error("Purge failed: still referenced");
		});
		render(EntityActionsMenuHarness, { execute, toastStore });

		await fireEvent.click(screen.getByTestId("action-delete"));
		const dialog = await screen.findByRole("alertdialog");
		await fireEvent.click(within(dialog).getByRole("button", { name: "Purge" }));

		await waitFor(() => {
			expect(toastStore.push).toHaveBeenCalledWith({
				variant: "error",
				message: "Purge failed: still referenced",
			});
		});
		expect(screen.getByRole("alertdialog")).toBeTruthy();
	});

	it("runs the edit action directly from the menu", async () => {
		const onEdit = vi.fn();
		render(EntityActionsMenuHarness, { onEdit });

		await fireEvent.click(screen.getByTestId("action-edit"));
		expect(onEdit).toHaveBeenCalledTimes(1);
	});
});

describe("templates/AdminUserMenu", () => {
	it("marks decorative menu icons with aria-hidden and guards confirmLogout against re-entrancy", async () => {
		let resolveLogout: () => void = () => {};
		const onLogout = vi.fn(
			() =>
				new Promise<void>((resolve) => {
					resolveLogout = resolve;
				}),
		);

		render(AdminUserMenu, {
			displayName: "Ada Lovelace",
			roles: ["admin"],
			appName: "Underlay",
			onLogout,
		});

		const trigger = screen.getByRole("button", { name: /Ada Lovelace/i });
		await fireEvent.click(trigger);

		const menu = await screen.findByRole("navigation", { name: "User menu" });
		const icons = menu.querySelectorAll(".admin-nav__user-menu-icon");
		expect(icons.length).toBe(2);
		for (const icon of icons) {
			expect(icon.getAttribute("aria-hidden")).toBe("true");
		}

		await fireEvent.click(within(menu).getByRole("button", { name: "Log out" }));
		const dialog = await screen.findByRole("alertdialog");
		const confirmButton = within(dialog).getByRole("button", { name: "Log out" });

		await fireEvent.click(confirmButton);
		await fireEvent.click(confirmButton);
		expect(onLogout).toHaveBeenCalledTimes(1);

		resolveLogout();
		await waitFor(() => {
			expect(screen.queryByRole("alertdialog")).toBeNull();
		});
	});
});

describe("templates/UserForm", () => {
	it("rejects malformed email addresses instead of only checking for an @", async () => {
		render(UserForm, { mode: "create" });

		const emailInput = screen.getByLabelText(/^Email/) as HTMLInputElement;
		const createButton = screen.getByRole("button", { name: "Create user" }) as HTMLButtonElement;
		expect(createButton.disabled).toBe(true);

		for (const invalid of ["@", "a@", "@b", "a b@example.com", "a@example", "a@@example.com"]) {
			await fireEvent.input(emailInput, { target: { value: invalid } });
			expect(createButton.disabled, `expected ${invalid} to be rejected`).toBe(true);
		}

		await fireEvent.input(emailInput, { target: { value: "person@example.com" } });
		expect(createButton.disabled).toBe(false);
	});

	it("navigates back through a sanitized cancel target", async () => {
		render(UserForm, { mode: "edit", cancelHref: "/users" });
		await fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
		expect(navigateBackMock).toHaveBeenCalledWith("/users");
	});

	it("never forwards an unsafe cancelHref to navigation", async () => {
		render(UserForm, { mode: "edit", cancelHref: "javascript:alert(1)" });
		await fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
		expect(navigateBackMock).toHaveBeenCalledWith(undefined);
	});

	it("falls back to context navigation when no cancelHref is given", async () => {
		render(UserForm, { mode: "edit" });
		await fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
		expect(navigateBackMock).toHaveBeenCalledWith(undefined);
	});
	it("scopes field ids per instance using $props.id() instead of hardcoded globals", () => {
		const first = render(UserForm, { mode: "create" });
		const second = render(UserForm, { mode: "create" });

		const firstEmail = within(first.container).getByLabelText(/^Email/) as HTMLInputElement;
		const firstDisplayName = within(first.container).getByLabelText(
			/^Display name/,
		) as HTMLInputElement;
		const secondEmail = within(second.container).getByLabelText(/^Email/) as HTMLInputElement;

		expect(firstEmail.id).not.toBe("user-email");
		expect(firstDisplayName.id).not.toBe("user-display-name");
		expect(firstEmail.id).not.toBe(secondEmail.id);
	});

	it("syncs field values when async edit data arrives without clobbering user edits", async () => {
		const { rerender } = render(UserForm, {
			mode: "edit",
			values: {},
		});

		const emailInput = screen.getByLabelText(/^Email/) as HTMLInputElement;
		const displayNameInput = screen.getByLabelText(/^Display name/) as HTMLInputElement;
		expect(emailInput.value).toBe("");
		expect(displayNameInput.value).toBe("");

		await rerender({
			mode: "edit",
			values: {
				email: "alice@example.com",
				displayName: "Alice",
				role: "admin",
				status: "active",
			},
		});

		expect(emailInput.value).toBe("alice@example.com");
		expect(displayNameInput.value).toBe("Alice");

		await fireEvent.input(displayNameInput, { target: { value: "Alice Edited" } });
		expect(displayNameInput.value).toBe("Alice Edited");

		// Unrelated re-render with a fresh values object carrying the same server values.
		await rerender({
			mode: "edit",
			values: {
				email: "alice@example.com",
				displayName: "Alice",
				role: "admin",
				status: "active",
			},
		});
		expect(displayNameInput.value).toBe("Alice Edited");
	});
});
