import { tick, untrack } from "svelte";

/**
 * Shared state for dialogs that must stay mounted through their close.
 *
 * Poodle restores focus from a close effect after the dialog's `open` prop
 * turns false. Parents therefore keep the dialog component mounted until that
 * effect has run, then unmount it so a closed Poodle AlertDialog wrapper does
 * not remain as a layout child (for example inside a card grid). Rendering a
 * dialog behind `{#if open}` instead unmounts it before the close effect runs,
 * leaving focus on `document.body`.
 */
export interface RetainedDialogController<TPayload> {
	readonly open: boolean;
	/** True from request until close and Poodle's focus restore have completed. */
	readonly mounted: boolean;
	readonly payload: TPayload | null;
	/** Open the dialog with the payload it renders until it closes. */
	request(payload: TPayload, returnFocus?: HTMLElement | null): void;
	/** Close and discard the payload without running the closed callback. */
	reset(): void;
	/** Drive the controller from Poodle's `onOpenChange`. */
	handleOpenChange(open: boolean): void;
}

export function createRetainedDialog<TPayload>(
	onClosed?: (payload: TPayload) => void,
): RetainedDialogController<TPayload> {
	let open = $state(false);
	let mounted = $state(false);
	// Keep the caller's object identity instead of Svelte's deep state proxy.
	let payload = $state.raw<TPayload | null>(null);
	// Used when the dialog's opener is not Poodle's own menu trigger (for
	// example a ListCard context menu item whose menu has no focus successor).
	let returnFocus: HTMLElement | null = null;
	let closeGeneration = 0;

	function scheduleUnmount(): void {
		const generation = ++closeGeneration;
		void tick().then(() => {
			if (generation !== closeGeneration || open) return;
			// Poodle queues its focus restore on the next timer from the close
			// effect; unmount after that timer has run.
			setTimeout(() => {
				if (generation !== closeGeneration || open) return;
				mounted = false;
			}, 0);
		});
	}

	function request(nextPayload: TPayload, focusTarget: HTMLElement | null = null): void {
		closeGeneration += 1;
		payload = nextPayload;
		returnFocus = focusTarget;
		open = true;
		mounted = true;
	}

	function reset(): void {
		const shouldUnmount = untrack(() => {
			payload = null;
			returnFocus = null;
			if (!open && !mounted) return false;
			const wasMounted = mounted;
			open = false;
			return wasMounted;
		});
		if (shouldUnmount) {
			scheduleUnmount();
		}
	}

	function handleOpenChange(nextOpen: boolean): void {
		if (nextOpen) {
			closeGeneration += 1;
			open = true;
			mounted = true;
			return;
		}
		if (!open) return;
		open = false;
		const closedPayload = payload;
		const focusTarget = returnFocus;
		payload = null;
		returnFocus = null;
		if (closedPayload !== null) {
			onClosed?.(closedPayload);
		}
		if (focusTarget?.isConnected) {
			focusTarget.focus();
		}
		if (mounted) {
			scheduleUnmount();
		}
	}

	return {
		get open() {
			return open;
		},
		get mounted() {
			return mounted;
		},
		get payload() {
			return payload;
		},
		request,
		reset,
		handleOpenChange,
	};
}
