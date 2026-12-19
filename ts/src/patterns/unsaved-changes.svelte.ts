import { afterNavigate, beforeNavigate, goto } from "$app/navigation";
import { isUnsavedChangesPromptBypassed } from "./unsaved-changes-navigation";

export interface UnsavedChangesOptions {
	form: () => HTMLFormElement | undefined;
	enabled?: () => boolean;
	/** Use a changing revision when another edit can occur while already dirty. */
	dirty?: () => boolean | number;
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
 */
export function createUnsavedChangesGuard(options: UnsavedChangesOptions) {
	const enabled = () => options.enabled?.() !== false;
	const explicitDirty = () => options.dirty?.() || false;
	let baseline = "";
	let acknowledgedDirty: boolean | number = false;
	let interacted = false;
	let pending = $state<(() => void | Promise<void>) | null>(null);
	let replaying = false;
	let replayHistory: { delta: number; target: string; finish: () => void } | undefined;
	let restored: Promise<void> | undefined;
	let restoreHistory: (() => void) | undefined;

	function reset() {
		baseline = snapshot(options.form());
		acknowledgedDirty = explicitDirty();
		interacted = false;
	}

	function isDirty() {
		const form = options.form();
		const dirty = explicitDirty();
		return Boolean(
			form &&
			enabled() &&
			!isUnsavedChangesPromptBypassed() &&
			((dirty && dirty !== acknowledgedDirty) || (interacted && snapshot(form) !== baseline)),
		);
	}

	$effect(() => {
		if (!explicitDirty()) acknowledgedDirty = false;
	});

	$effect(() => {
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

		let nativeSubmit: SubmitEvent | undefined;
		function onSubmit(event: SubmitEvent) {
			// An ordinary browser POST from this form needs to run without an
			// unload prompt. Enhanced submissions are handled by markSaved.
			nativeSubmit = event;
			setTimeout(() => {
				if (nativeSubmit === event) nativeSubmit = undefined;
			}, 0);
		}

		function beforeUnload(event: BeforeUnloadEvent) {
			if ((nativeSubmit && !nativeSubmit.defaultPrevented) || !isDirty() || replaying) return;
			event.preventDefault();
			event.returnValue = "";
		}

		const beforeEditEvents = ["pointerdown", "keydown", "beforeinput", "click"];
		for (const type of beforeEditEvents) form.addEventListener(type, beforeEdit, true);
		form.addEventListener("input", afterEdit, true);
		form.addEventListener("change", afterEdit, true);
		form.addEventListener("submit", onSubmit, true);
		window.addEventListener("beforeunload", beforeUnload);

		return () => {
			for (const type of beforeEditEvents) form.removeEventListener(type, beforeEdit, true);
			form.removeEventListener("input", afterEdit, true);
			form.removeEventListener("change", afterEdit, true);
			form.removeEventListener("submit", onSubmit, true);
			window.removeEventListener("beforeunload", beforeUnload);
			restoreHistory?.();
			replayHistory?.finish();
			pending = null;
		};
	});

	afterNavigate(({ from }) => {
		if (from) {
			pending = null;
			reset();
		}
	});

	beforeNavigate((navigation) => {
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
		if (navigation.type === "form" && navigation.event.target === options.form()) return;
		// /login is the default Underlay authentication destination.
		const login =
			navigation.type === "goto" &&
			target?.origin === location.origin &&
			target.pathname.replace(/\/$/, "") === "/login";
		if (!target || navigation.willUnload || login || !isDirty()) return;

		if (replaying) return;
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
	});

	return {
		get open() {
			return pending !== null;
		},
		stay() {
			pending = null;
		},
		async discard() {
			const resume = pending;
			if (!resume) return;
			await restored;
			if (pending !== resume) return;

			// Keep the baseline if replay fails. When the same component survives
			// navigation, the destination establishes a fresh baseline.
			replaying = true;
			try {
				await resume();
			} catch {
				// Preserve edits if navigation fails so another attempt is guarded.
			} finally {
				replaying = false;
				if (pending === resume) pending = null;
			}
		},
		reset,
		captureSubmission(): SaveSnapshot {
			return { fields: snapshot(options.form()), dirty: explicitDirty() };
		},
		markSaved(submitted: SaveSnapshot) {
			baseline = submitted.fields;
			acknowledgedDirty = submitted.dirty;
			// Compare against the submitted state, including edits that arrived
			// while the request was in flight.
			interacted = snapshot(options.form()) !== submitted.fields;
		},
	};
}
