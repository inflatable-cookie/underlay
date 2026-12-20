import { afterNavigate, beforeNavigate, goto } from "$app/navigation";
import { getContext, setContext } from "svelte";
import { isUnsavedChangesPromptBypassed } from "./unsaved-changes-navigation";

export interface UnsavedChangesOptions {
	/**
	 * The form to compare. Without one the guard tracks only `dirty`, and every
	 * guard created in components below it shares its check and dialog.
	 */
	form?: () => HTMLFormElement | undefined;
	enabled?: () => boolean;
	/** Use a changing revision when another edit can occur while already dirty. */
	dirty?: () => boolean | number;
	/** Work that can't be taken back is running, so leaving is blocked. */
	busy?: () => boolean;
	/** A navigation was blocked by `busy`. Show the app's own message here. */
	onBlocked?: () => void;
	/** The user chose to discard. Stop work here, such as an upload. */
	onDiscard?: () => void;
}

/** Wording for `UnsavedChangesDialog`. */
export interface UnsavedChangesDialogCopy {
	title?: string;
	description?: string;
	confirmLabel?: string;
	cancelLabel?: string;
}

interface Draft {
	guard: object;
	options: UnsavedChangesOptions;
	drafts: Set<Draft>;
	dirty(): boolean;
	busy(): boolean;
	/** An ordinary browser POST from this draft's form is under way. */
	posting(): boolean;
}

const sharedDraft = Symbol("underlay unsaved changes");

function withDrafts(draft: Draft): Draft[] {
	return [draft, ...Array.from(draft.drafts).flatMap(withDrafts)];
}

function reportBlocked(busy: Draft[]) {
	for (const draft of busy) draft.options.onBlocked?.();
}

const fileIds = new WeakMap<File, number>();
let nextFileId = 0;

function fileId(file: File): number {
	let id = fileIds.get(file);
	if (id === undefined) {
		id = nextFileId++;
		fileIds.set(file, id);
	}
	return id;
}

function snapshot(form: HTMLFormElement | undefined): string {
	if (!form) return "";

	const fields = Array.from(form.elements).flatMap<Array<string | boolean | string[] | number[]>>(
		(control) => {
			if (control.matches("[data-underlay-ignore-dirty]")) return [];
			if (control instanceof HTMLInputElement) {
				const { name, type, value, checked, files } = control;
				if (["button", "reset", "submit", "image"].includes(type)) return [];
				if (type === "file") return [[name, type, Array.from(files ?? [], fileId)]];
				if (type === "checkbox" || type === "radio") return [[name, type, value, checked]];
				return [[name, type, value]];
			}
			if (control instanceof HTMLSelectElement) {
				return [
					[control.name, "select", Array.from(control.selectedOptions, (option) => option.value)],
				];
			}
			if (control instanceof HTMLTextAreaElement)
				return [[control.name, "textarea", control.value]];
			return [];
		},
	);

	const editors = Array.from(
		form.querySelectorAll(
			'[contenteditable=""], [contenteditable="true"], [contenteditable="plaintext-only"]',
		),
		(editor) => editor.innerHTML,
	);
	return JSON.stringify([fields, editors]);
}

interface SaveSnapshot {
	fields: string;
	dirty: boolean | number;
}

/**
 * Install in a SvelteKit component during initialization. Render
 * UnsavedChangesDialog with the returned guard alongside the form.
 *
 * For several drafts on one page, first create a guard without `form` in a
 * parent component. Guards created below it join it, and only its dialog opens.
 */
export function createUnsavedChangesGuard(options: UnsavedChangesOptions = {}) {
	const parent = getContext<Draft | undefined>(sharedDraft);
	const enabled = () => options.enabled?.() !== false;
	const explicitDirty = () => options.dirty?.() || false;
	let baseline = "";
	let acknowledgedDirty: boolean | number = false;
	let interacted = false;
	let pending = $state<(() => void | Promise<void>) | null>(null);
	let discarding = false;
	let replaying = false;
	let replayHistory: { delta: number; target: string; finish: () => void } | undefined;
	let restored: Promise<void> | undefined;
	let restoreHistory: (() => void) | undefined;
	let nativeSubmit: SubmitEvent | undefined;

	function reset() {
		baseline = snapshot(options.form?.());
		acknowledgedDirty = explicitDirty();
		interacted = false;
	}

	function isDirty() {
		if (!enabled()) return false;
		const form = options.form?.();
		if (options.form && !form) return false;
		const dirty = explicitDirty();
		return Boolean(
			(dirty && dirty !== acknowledgedDirty) || (form && interacted && snapshot(form) !== baseline),
		);
	}

	function release() {
		restoreHistory?.();
		replayHistory?.finish();
		pending = null;
	}

	$effect(() => {
		if (!explicitDirty()) acknowledgedDirty = false;
	});

	$effect(() => {
		if (!options.form) return;
		const form = options.form();
		if (!form || !enabled()) {
			pending = null;
			return;
		}

		baseline = snapshot(form);
		interacted = false;
		acknowledgedDirty = false;

		// Sample after hydration and before the first user edit. Capture pointer
		// and keyboard interactions so composite controls (including portaled
		// pickers) can update hidden inputs without dispatching input/change.
		function beforeEdit(event: Event) {
			if (interacted) return;
			// Checkbox/radio activation can toggle the control before click capture.
			const toggledInput =
				event.type === "click" &&
				event.target instanceof HTMLInputElement &&
				["checkbox", "radio"].includes(event.target.type);
			if (!toggledInput) baseline = snapshot(form);
			interacted = true;
		}

		function afterEdit() {
			interacted = true;
		}

		function onSubmit(event: SubmitEvent) {
			// An ordinary browser POST from this form needs to run without an
			// unload prompt. Enhanced submissions are handled by markSaved.
			nativeSubmit = event;
			setTimeout(() => {
				if (nativeSubmit === event) nativeSubmit = undefined;
			}, 0);
		}

		const beforeEditEvents = ["pointerdown", "keydown", "beforeinput", "click"];
		for (const type of beforeEditEvents) form.addEventListener(type, beforeEdit, true);
		form.addEventListener("input", afterEdit, true);
		form.addEventListener("change", afterEdit, true);
		form.addEventListener("submit", onSubmit, true);

		return () => {
			for (const type of beforeEditEvents) form.removeEventListener(type, beforeEdit, true);
			form.removeEventListener("input", afterEdit, true);
			form.removeEventListener("change", afterEdit, true);
			form.removeEventListener("submit", onSubmit, true);
			release();
		};
	});

	$effect(() => {
		if (parent) {
			parent.drafts.add(draft);
			return () => {
				parent.drafts.delete(draft);
			};
		}

		function beforeUnload(event: BeforeUnloadEvent) {
			if (replaying || isUnsavedChangesPromptBypassed()) return;
			const unsaved = withDrafts(draft).some(
				(each) => !each.posting() && (each.busy() || each.dirty()),
			);
			if (!unsaved) return;
			event.preventDefault();
			event.returnValue = "";
		}

		window.addEventListener("beforeunload", beforeUnload);
		return () => {
			window.removeEventListener("beforeunload", beforeUnload);
			release();
		};
	});

	afterNavigate(({ from }) => {
		if (from) {
			pending = null;
			reset();
		}
	});

	function onNavigation(navigation: Parameters<Parameters<typeof beforeNavigate>[0]>[0]) {
		const target = navigation.to?.url;
		const traversal = replayHistory;
		if (
			traversal &&
			navigation.type === "popstate" &&
			navigation.delta === traversal.delta &&
			target?.href === traversal.target
		) {
			void navigation.complete.then(traversal.finish, traversal.finish);
			return;
		}
		// /login is the default Underlay authentication destination.
		const login =
			navigation.type === "goto" &&
			target?.origin === location.origin &&
			target.pathname.replace(/\/$/, "") === "/login";
		if (!target || navigation.willUnload || login || isUnsavedChangesPromptBypassed()) return;

		// A form's own submission is its save, so only the other drafts count.
		const submitted = navigation.type === "form" ? navigation.event.target : undefined;
		const drafts = withDrafts(draft).filter(
			(each) => !submitted || each.options.form?.() !== submitted,
		);
		const busy = drafts.filter((each) => each.busy());
		if ((!busy.length && !drafts.some((each) => each.dirty())) || replaying) return;
		navigation.cancel();
		if (navigation.type === "popstate") {
			// Kit cancels a traversal by going back to the source entry. Wait for
			// that traversal before reusing the original signed delta.
			restored = new Promise<void>((resolve) => {
				restoreHistory?.();
				restoreHistory = () => {
					window.removeEventListener("popstate", finish);
					restoreHistory = undefined;
					resolve();
				};
				function finish() {
					restoreHistory?.();
				}
				window.addEventListener("popstate", finish);
			});
		}
		if (busy.length) {
			reportBlocked(busy);
			return;
		}
		if (pending) return;

		if (navigation.type === "popstate") {
			const { delta } = navigation;
			pending = () =>
				new Promise<void>((resolve) => {
					replayHistory = {
						delta,
						target: target.href,
						finish() {
							replayHistory = undefined;
							resolve();
						},
					};
					history.go(delta);
				});
		} else {
			pending = () => goto(target);
		}
	}

	if (!parent) beforeNavigate(onNavigation);

	const guard = {
		get open() {
			return pending !== null;
		},
		stay() {
			pending = null;
		},
		/**
		 * Whether this guard and the drafts below it have nothing to lose: no
		 * unsaved changes and nothing busy. `except` leaves out the draft that
		 * is asking, such as the one being saved.
		 */
		isClean(except?: object): boolean {
			return !withDrafts(draft).some(
				(each) => each.guard !== except && (each.busy() || each.dirty()),
			);
		},
		async discard() {
			const resume = pending;
			if (!resume || discarding) return;

			discarding = true;
			try {
				await restored;
				if (pending !== resume) return;

				// Work may have started while the dialog was open.
				const busy = withDrafts(draft).filter((each) => each.busy());
				if (busy.length) {
					reportBlocked(busy);
					return;
				}

				for (const each of withDrafts(draft)) {
					if (each.options.enabled?.() !== false) each.options.onDiscard?.();
				}
				replaying = true;
				await resume();
			} catch {
				// Preserve edits if navigation fails so another attempt is guarded.
			} finally {
				discarding = false;
				replaying = false;
				if (pending === resume) pending = null;
			}
		},
		reset,
		captureSubmission(): SaveSnapshot {
			return { fields: snapshot(options.form?.()), dirty: explicitDirty() };
		},
		markSaved(submitted: SaveSnapshot) {
			baseline = submitted.fields;
			acknowledgedDirty = submitted.dirty;
			// Compare against the submitted state, including edits that arrived
			// while the request was in flight.
			interacted = snapshot(options.form?.()) !== submitted.fields;
		},
	};

	const draft: Draft = {
		guard,
		options,
		drafts: new Set(),
		dirty: isDirty,
		busy: () => enabled() && Boolean(options.busy?.()),
		posting: () => Boolean(nativeSubmit && !nativeSubmit.defaultPrevented),
	};
	// Only a guard without a form gathers the guards below it, so forms that
	// predate sharing keep their own check and dialog.
	if (!options.form) setContext(sharedDraft, draft);

	return guard;
}

export type UnsavedChangesGuard = ReturnType<typeof createUnsavedChangesGuard>;
