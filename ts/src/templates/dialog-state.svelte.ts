/**
 * Shared state for dialogs that must stay mounted through their close.
 *
 * Poodle restores focus from a close effect after the dialog's `open` prop
 * turns false. Parents therefore keep the dialog component mounted and only
 * clear its payload when Poodle reports the dialog closed. Rendering a dialog
 * behind `{#if open}` unmounts it before that effect runs, leaving focus on
 * `document.body`.
 */
export interface RetainedDialogController<TPayload> {
	readonly open: boolean;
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
	let payload = $state<TPayload | null>(null);
	// Used when the dialog's opener is not Poodle's own menu trigger (for
	// example a ListCard context menu item whose menu has no focus successor).
	let returnFocus: HTMLElement | null = null;

	function request(nextPayload: TPayload, focusTarget: HTMLElement | null = null): void {
		payload = nextPayload;
		returnFocus = focusTarget;
		open = true;
	}

	function reset(): void {
		open = false;
		payload = null;
		returnFocus = null;
	}

	function handleOpenChange(nextOpen: boolean): void {
		if (nextOpen) {
			open = true;
			return;
		}
		if (!open && payload === null) return;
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
	}

	return {
		get open() {
			return open;
		},
		get payload() {
			return payload;
		},
		request,
		reset,
		handleOpenChange,
	};
}
