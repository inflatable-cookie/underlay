import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import type { BeforeNavigate } from "$app/navigation";
import { tick } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { withoutUnsavedChangesPrompt } from "../../src/patterns/unsaved-changes-navigation";
import type { SpaFormResult } from "../../src/patterns/spa-form-types";
import UnsavedChangesGuardHarness from "../fixtures/UnsavedChangesGuardHarness.svelte";
import UnsavedChangesHarness from "../fixtures/UnsavedChangesHarness.svelte";
import UnsavedDraftsPageHarness from "../fixtures/UnsavedDraftsPageHarness.svelte";
import type { UnsavedChangesGuard } from "../../src/patterns/unsaved-changes.svelte";

const router = vi.hoisted(() => ({
	beforeNavigate: vi.fn(),
	goto: vi.fn(),
}));
vi.mock("$app/navigation", async (importOriginal) => ({
	...(await importOriginal<typeof import("$app/navigation")>()),
	...router,
}));

function navigate(
	path = "/items",
	type: BeforeNavigate["type"] = "link",
	options: { willUnload?: boolean; delta?: number } = {},
) {
	const cancel = vi.fn();
	const to = { url: new URL(path, location.href) };
	const navigation = { type, to, cancel, complete: Promise.resolve(), ...options };
	for (const [hook] of router.beforeNavigate.mock.calls) hook(navigation);
	return cancel;
}

function unload() {
	const event = new Event("beforeunload", { cancelable: true });
	window.dispatchEvent(event);
	return event.defaultPrevented;
}

async function editName(value = "Edited") {
	await fireEvent.input(screen.getByRole("textbox", { name: "Name" }), {
		target: { value },
	});
}

const dialog = () => screen.findByRole("alertdialog", { name: "Discard changes?" });

beforeEach(() => {
	router.beforeNavigate.mockClear();
	router.goto.mockReset();
	router.goto.mockImplementation(async (path) => {
		navigate(path, "goto");
	});
});

afterEach(() => vi.restoreAllMocks());

describe.each(["entity", "spa"] as const)("%s form unsaved changes", (shell) => {
	it("keeps untouched, app-filled and reverted fields clean", async () => {
		const view = render(UnsavedChangesHarness, { shell });
		expect(navigate()).not.toHaveBeenCalled();
		expect(unload()).toBe(false);
		await view.rerender({ initial: "Loaded" });
		expect(navigate()).not.toHaveBeenCalled();

		const field = screen.getByRole("textbox", { name: "Name" });
		await fireEvent(field, new InputEvent("beforeinput", { bubbles: true }));
		await editName();
		expect(navigate()).toHaveBeenCalledOnce();
		await dialog();
		await fireEvent.click(screen.getByRole("button", { name: "Stay" }));
		await editName("Loaded");
		expect(navigate()).not.toHaveBeenCalled();
		expect(unload()).toBe(false);
	});

	it("keeps edits on Stay and resumes the original destination on Discard", async () => {
		render(UnsavedChangesHarness, { shell });
		await editName();
		expect(navigate("/sidebar")).toHaveBeenCalledOnce();
		await dialog();
		await fireEvent.click(screen.getByRole("button", { name: "Stay" }));
		expect(router.goto).not.toHaveBeenCalled();
		expect(screen.getByRole<HTMLInputElement>("textbox", { name: "Name" }).value).toBe("Edited");
		expect(navigate("/cancel", "goto")).toHaveBeenCalledOnce();
		await dialog();
		await fireEvent.click(screen.getByRole("button", { name: "Discard changes" }));
		expect(router.goto).toHaveBeenCalledExactlyOnceWith(new URL("/cancel", location.href));
	});

	it("uses beforeunload for reload, close, and external links", async () => {
		render(UnsavedChangesHarness, { shell });
		await editName();
		expect(navigate("https://example.com", "link", { willUnload: true })).not.toHaveBeenCalled();
		expect(unload()).toBe(true);
		expect(screen.queryByRole("alertdialog")).toBeNull();
	});

	it("lets forms opt out and accepts explicit dirty state", async () => {
		const view = render(UnsavedChangesHarness, { shell, dirty: true, warnOnUnsavedChanges: false });
		await editName();
		expect(navigate()).not.toHaveBeenCalled();
		expect(unload()).toBe(false);
		await view.rerender({ warnOnUnsavedChanges: true });
		expect(navigate()).toHaveBeenCalledOnce();
		await dialog();
	});

	it("clears a successful save before redirecting", async () => {
		const onSubmit = vi.fn(async () => ({ success: true, redirectTo: "/saved" }));
		render(UnsavedChangesHarness, { shell, onSubmit, dirty: true });
		await editName();
		await fireEvent.click(screen.getByRole("button", { name: "Save" }));
		await waitFor(() => expect(router.goto).toHaveBeenCalledExactlyOnceWith("/saved"));
		expect(unload()).toBe(false);
		expect(screen.queryByRole("alertdialog")).toBeNull();
	});

	it("keeps edits after a failed save", async () => {
		const onSubmit = vi.fn(async () => ({ success: false, error: "Try again" }));
		render(UnsavedChangesHarness, { shell, onSubmit });
		await editName();
		await fireEvent.click(screen.getByRole("button", { name: "Save" }));
		await screen.findByText("Try again");
		expect(unload()).toBe(true);
	});

	it("keeps later DOM edits and explicit revisions while a save is in flight", async () => {
		let finish!: (result: SpaFormResult) => void;
		const onSubmit = () =>
			new Promise<SpaFormResult>((resolve) => {
				finish = resolve;
			});
		const view = render(UnsavedChangesHarness, { shell, onSubmit, dirty: 1 });
		await editName("Submitted");
		await fireEvent.click(screen.getByRole("button", { name: "Save" }));
		await editName("Edited during submit");
		await view.rerender({ dirty: 2 });
		finish({ success: true, redirectTo: "/saved" });
		await dialog();
		await fireEvent.click(screen.getByRole("button", { name: "Stay" }));
		await editName("Submitted");
		expect(unload()).toBe(true);
		await view.rerender({ dirty: false });
		expect(unload()).toBe(false);
	});
});

describe.each(["entity", "spa"] as const)("%s form while busy", (shell) => {
	it("blocks links, Back and unload without offering a discard", async () => {
		const onBlocked = vi.fn();
		const onDiscard = vi.fn();
		const view = render(UnsavedChangesHarness, { shell, busy: true, onBlocked, onDiscard });

		expect(navigate("/link")).toHaveBeenCalledOnce();
		expect(navigate("/back", "popstate", { delta: -1 })).toHaveBeenCalledOnce();
		window.dispatchEvent(new PopStateEvent("popstate"));
		expect(onBlocked).toHaveBeenCalledTimes(2);
		expect(unload()).toBe(true);
		expect(onBlocked).toHaveBeenCalledTimes(2);
		await tick();
		expect(screen.queryByRole("alertdialog")).toBeNull();
		expect(onDiscard).not.toHaveBeenCalled();

		await view.rerender({ busy: false });
		expect(navigate("/link")).not.toHaveBeenCalled();
		expect(unload()).toBe(false);
	});

	it("still lets forced sign-out through", async () => {
		render(UnsavedChangesHarness, { shell, busy: true });
		expect(navigate("/login", "goto")).not.toHaveBeenCalled();
		await withoutUnsavedChangesPrompt(() => {
			expect(navigate("/custom-sign-in", "goto")).not.toHaveBeenCalled();
			expect(unload()).toBe(false);
		});
	});

	it("refuses a discard when the work starts with the dialog open", async () => {
		const onBlocked = vi.fn();
		const onDiscard = vi.fn();
		const view = render(UnsavedChangesHarness, { shell, onBlocked, onDiscard });
		await editName();
		navigate("/next");
		await dialog();
		view.component.startWork();
		await tick();
		await fireEvent.click(screen.getByRole("button", { name: "Discard changes" }));
		expect(onBlocked).toHaveBeenCalledOnce();
		expect(onDiscard).not.toHaveBeenCalled();
		expect(router.goto).not.toHaveBeenCalled();
		await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
	});
});

describe.each(["entity", "spa"] as const)("%s form with an upload to stop", (shell) => {
	it("stops it once on Discard, before leaving, and not on Stay", async () => {
		const onDiscard = vi.fn();
		render(UnsavedChangesHarness, { shell, dirty: true, onDiscard });
		navigate("/next");
		await dialog();
		await fireEvent.click(screen.getByRole("button", { name: "Stay" }));
		expect(onDiscard).not.toHaveBeenCalled();

		navigate("/next");
		await dialog();
		const discard = screen.getByRole("button", { name: "Discard changes" });
		await fireEvent.click(discard);
		await fireEvent.click(discard);
		await waitFor(() => expect(router.goto).toHaveBeenCalledOnce());
		expect(onDiscard).toHaveBeenCalledOnce();
		expect(onDiscard.mock.invocationCallOrder[0]).toBeLessThan(
			router.goto.mock.invocationCallOrder[0]!,
		);
	});
});

describe.each(["entity", "spa"] as const)("%s form dialog wording", (shell) => {
	it("keeps the default wording", async () => {
		render(UnsavedChangesHarness, { shell, dirty: true });
		navigate();
		await dialog();
		screen.getByText("Your unsaved changes will be lost.");
		screen.getByRole("button", { name: "Discard changes" });
		screen.getByRole("button", { name: "Stay" });
	});

	it("takes custom wording", async () => {
		render(UnsavedChangesHarness, {
			shell,
			dirty: true,
			unsavedChangesDialog: {
				title: "Leave the upload?",
				description: "The photo will not be kept.",
				confirmLabel: "Leave",
				cancelLabel: "Keep editing",
			},
		});
		navigate();
		await screen.findByRole("alertdialog", { name: "Leave the upload?" });
		screen.getByText("The photo will not be kept.");
		screen.getByRole("button", { name: "Leave" });
		screen.getByRole("button", { name: "Keep editing" });
	});
});

describe("shared drafts", () => {
	const edit = (name: string) =>
		fireEvent.input(screen.getByRole("textbox", { name }), { target: { value: "Edited" } });

	function renderPage(props: Record<string, unknown> = {}) {
		const guards: Record<string, UnsavedChangesGuard> = {};
		const view = render(UnsavedDraftsPageHarness, {
			...props,
			onGuard: (name: string, guard: UnsavedChangesGuard) => {
				guards[name] = guard;
			},
		});
		return { ...view, guards };
	}

	it.each([
		["sibling", "First", "Second"],
		["nested", "Nested", "Other nested"],
		["outer and nested", "First", "Nested"],
	])("asks once for two dirty %s drafts", async (_shape, one, two) => {
		renderPage();
		expect(router.beforeNavigate).toHaveBeenCalledOnce();
		expect(navigate()).not.toHaveBeenCalled();
		await edit(one);
		await edit(two);
		expect(unload()).toBe(true);
		expect(navigate()).toHaveBeenCalledOnce();
		await dialog();
		expect(screen.getAllByRole("alertdialog")).toHaveLength(1);
	});

	it("blocks the whole page while a nested draft is busy", async () => {
		const onBlocked = vi.fn();
		const view = renderPage({ nestedBusy: true, onBlocked });
		await edit("First");
		expect(navigate()).toHaveBeenCalledOnce();
		expect(onBlocked).toHaveBeenCalledOnce();
		expect(unload()).toBe(true);
		await tick();
		expect(screen.queryByRole("alertdialog")).toBeNull();
		expect(view.guards.group!.isClean()).toBe(false);
	});

	it("stops every draft's work on Discard", async () => {
		const onDiscard = vi.fn();
		renderPage({ onDiscard });
		await edit("First");
		navigate("/next");
		await dialog();
		await fireEvent.click(screen.getByRole("button", { name: "Discard changes" }));
		await waitFor(() => expect(router.goto).toHaveBeenCalledOnce());
		expect(onDiscard.mock.calls.map(([name]) => name).sort()).toEqual(["first", "second"]);
	});

	it("forgets a dirty draft when it unmounts", async () => {
		const view = renderPage();
		await edit("First");
		expect(view.guards.page!.isClean()).toBe(false);
		await view.rerender({ first: false });
		expect(view.guards.page!.isClean()).toBe(true);
		expect(navigate()).not.toHaveBeenCalled();
		expect(unload()).toBe(false);
	});

	it("answers for a group and for the drafts besides the one saving", async () => {
		const view = renderPage();
		const { page, first, group } = view.guards;
		await edit("First");
		expect(group!.isClean()).toBe(true);
		expect(page!.isClean(first)).toBe(true);
		expect(page!.isClean()).toBe(false);

		await edit("Shell");
		expect(page!.isClean(first)).toBe(false);
		expect(page!.isClean(view.component.shellGuard())).toBe(false);

		await edit("Nested");
		expect(group!.isClean()).toBe(false);
	});

	it("tracks a draft without a form by its dirty revision", async () => {
		const view = renderPage({ extraDirty: true });
		const { group, formless } = view.guards;
		expect(group!.isClean()).toBe(false);
		expect(navigate()).toHaveBeenCalledOnce();
		await dialog();
		formless!.markSaved(formless!.captureSubmission());
		expect(group!.isClean()).toBe(true);
	});

	it("leaves a saved form's own redirect to the other drafts", async () => {
		renderPage();
		await edit("Shell");
		await fireEvent.submit(screen.getByRole("textbox", { name: "Shell" }).closest("form")!);
		await tick();
		expect(navigate("/saved", "goto")).not.toHaveBeenCalled();
		await edit("Second");
		expect(navigate("/saved", "goto")).toHaveBeenCalledOnce();
	});
});

describe("form navigation details", () => {
	it.each([-1, 1])(
		"replays history.go(%i) only after restoring the source entry",
		async (delta) => {
			const go = vi.spyOn(history, "go").mockImplementation(() => {
				navigate("/destination", "popstate", { delta });
			});
			render(UnsavedChangesHarness);
			await editName();

			expect(navigate("/destination", "popstate", { delta })).toHaveBeenCalledOnce();
			await dialog();
			await fireEvent.click(screen.getByRole("button", { name: "Stay" }));
			window.dispatchEvent(new PopStateEvent("popstate"));
			expect(go).not.toHaveBeenCalled();

			expect(navigate("/destination", "popstate", { delta })).toHaveBeenCalledOnce();
			await dialog();
			await fireEvent.click(screen.getByRole("button", { name: "Discard changes" }));
			expect(go).not.toHaveBeenCalled();
			window.dispatchEvent(new PopStateEvent("popstate"));
			await tick();
			expect(go).toHaveBeenCalledExactlyOnceWith(delta);
			expect(router.goto).not.toHaveBeenCalled();
		},
	);

	it.each([-1, 1])(
		"ignores repeated confirmation before history.go(%i) can replay",
		async (delta) => {
			const go = vi.spyOn(history, "go").mockImplementation(() => {
				navigate("/destination", "popstate", { delta });
			});
			render(UnsavedChangesGuardHarness);
			await editName();
			expect(navigate("/destination", "popstate", { delta })).toHaveBeenCalledOnce();

			const discard = await screen.findByRole("button", { name: "Discard changes" });
			await fireEvent.click(discard);
			await fireEvent.click(discard);
			expect(go).not.toHaveBeenCalled();
			window.dispatchEvent(new PopStateEvent("popstate"));
			await tick();
			expect(go).toHaveBeenCalledExactlyOnceWith(delta);
		},
	);

	it("ignores repeated confirmation while a link navigation is pending", async () => {
		let complete!: () => void;
		router.goto.mockImplementation(
			() =>
				new Promise<void>((resolve) => {
					complete = resolve;
				}),
		);
		render(UnsavedChangesGuardHarness);
		await editName();
		expect(navigate("/destination")).toHaveBeenCalledOnce();

		const discard = await screen.findByRole("button", { name: "Discard changes" });
		await fireEvent.click(discard);
		await fireEvent.click(discard);
		expect(router.goto).toHaveBeenCalledExactlyOnceWith(new URL("/destination", location.href));
		complete();
		await waitFor(() =>
			expect(screen.queryByRole("button", { name: "Discard changes" })).toBeNull(),
		);
	});

	it("allows forced sign-out and session expiry", async () => {
		render(UnsavedChangesHarness);
		await editName();
		expect(navigate("/login?redirectTo=%2Fedit", "goto")).not.toHaveBeenCalled();

		await withoutUnsavedChangesPrompt(async () => {
			await Promise.resolve();
			expect(navigate("/custom-sign-in", "goto")).not.toHaveBeenCalled();
			expect(unload()).toBe(false);
		});
		expect(unload()).toBe(true);
	});

	it.each([
		[
			"relation selector",
			async () => {
				await fireEvent.click(screen.getByText("Select owner"));
				await fireEvent.click(await screen.findByText("First owner"));
			},
		],
		[
			"switch",
			async () => {
				await fireEvent.click(screen.getByRole("switch", { name: "Active" }));
			},
		],
		[
			"rich text hidden field",
			async () => {
				await fireEvent.click(screen.getByRole("button", { name: "Format text" }));
			},
		],
		[
			"contenteditable",
			async () => {
				const editor = screen.getByRole("textbox", { name: "Rich text" });
				await fireEvent(editor, new InputEvent("beforeinput", { bubbles: true }));
				editor.innerHTML = "<p>New content</p>";
				await fireEvent.input(editor);
			},
		],
		[
			"file input",
			async () => {
				await fireEvent.change(screen.getByLabelText("Attachment"), {
					target: { files: [new File(["file"], "attachment.txt")] },
				});
			},
		],
	] as const)("detects edits to a %s", async (_control, edit) => {
		render(UnsavedChangesHarness);
		await edit();
		expect(navigate()).toHaveBeenCalledOnce();
		await dialog();
	});
});
