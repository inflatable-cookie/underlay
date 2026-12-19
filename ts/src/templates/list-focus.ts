/**
 * Keeps keyboard focus in a list that removes the focused item or control.
 *
 * Attach with `use:keepListFocus` to an element that stays mounted while the
 * list renders its items, loading state and empty state. When the focused item
 * goes (trash, restore, purge, revoke or a batch action) and focus has fallen
 * to `body`, focus moves to the next item, else the previous one, else the
 * empty state or the list's heading. When the focused control is removed while
 * its item stays, focus moves to that item's first tabbable control (or the
 * item itself). A control that is only disabled while every item stays does
 * not move focus. Focus the user or a closing dialog has moved is left alone.
 *
 * Items are cards in a Poodle `ListGrid`, Poodle `DataTable` body rows, or
 * anything marked `data-underlay-list-item`.
 */

const ITEM_SELECTOR = [
	"[data-underlay-list-item]",
	".poodle-list-grid__content > *",
	".poodle-data-table tbody > tr:not(.poodle-data-table__expanded-row)",
].join(", ");
/** Focus here (not in an item) still belongs to the last focused item. */
const BATCH_SELECTOR = ".poodle-bulk-action-bar, [data-underlay-list-batch]";
/** Transient surfaces, often portalled, that hand focus back when they close. */
const OVERLAY_SELECTOR =
	'[role="dialog"], [role="alertdialog"], [role="menu"], .poodle-popover__surface, .poodle-dialog';
const MODAL_SELECTOR = '[role="alertdialog"], [role="dialog"][aria-modal="true"]';
const LOADING_SELECTOR =
	'[class*="poodle-page-loading"], .poodle-data-table__loading-row, .poodle-data-table__loading-block';
const EMPTY_SELECTOR = ".poodle-empty-state, .poodle-data-table__empty, [data-underlay-list-empty]";
const HEADING_SELECTOR = "h1, h2, h3, h4, h5, h6";
const FOCUSABLE_SELECTOR = "a[href], button, input, select, textarea, [tabindex]";

interface Anchor {
	/** The element that last held focus. */
	target: HTMLElement;
	/** The items on screen at that moment, in order. */
	items: HTMLElement[];
	/** The focused item, or the last focused one while focus is on the batch bar. */
	item: HTMLElement | null;
}

function isTabbable(element: Element): boolean {
	return (
		element instanceof HTMLElement &&
		element.matches(FOCUSABLE_SELECTOR) &&
		element.getAttribute("tabindex") !== "-1" &&
		!element.matches(":disabled") &&
		!element.closest("[hidden], [inert]")
	);
}

function firstTabbable(item: HTMLElement): HTMLElement | null {
	if (isTabbable(item)) return item;
	const controls = Array.from(item.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR));
	return controls.find(isTabbable) ?? null;
}

/** Focus an element that may not be focusable, without leaving a tab stop behind. */
function focusStatic(element: HTMLElement): void {
	if (!element.hasAttribute("tabindex")) {
		element.setAttribute("tabindex", "-1");
		element.addEventListener("blur", () => element.removeAttribute("tabindex"), { once: true });
	}
	element.focus();
}

function focusItem(item: HTMLElement): void {
	const control = firstTabbable(item);
	if (control) {
		control.focus();
		return;
	}
	// A `display: contents` wrapper has no box to focus; use its card instead.
	focusStatic(item.querySelector<HTMLElement>(".poodle-list-card") ?? item);
}

export function keepListFocus(root: HTMLElement): { destroy(): void } {
	const doc = root.ownerDocument;
	let anchor: Anchor | null = null;
	let timer: ReturnType<typeof setTimeout> | null = null;

	function listItems(): HTMLElement[] {
		return Array.from(root.querySelectorAll<HTMLElement>(ITEM_SELECTOR)).filter((element) => {
			const outer = element.parentElement?.closest(ITEM_SELECTOR);
			if (outer && root.contains(outer)) return false;
			// A table's empty and loading rows are not items, and neither is a
			// closed dialog wrapper left in a grid.
			if (element.matches("tr")) {
				return !element.querySelector(`${EMPTY_SELECTOR}, ${LOADING_SELECTOR}`);
			}
			return (
				element.matches("[data-underlay-list-item], .poodle-list-card") ||
				element.querySelector(`.poodle-list-card, ${FOCUSABLE_SELECTOR}`) !== null
			);
		});
	}

	function isBlocking(modal: Element): boolean {
		if (modal.contains(root) || modal.closest('[hidden], [inert], [aria-hidden="true"]')) {
			return false;
		}
		// Apps may leave a closed drawer in the page. jsdom has no layout check.
		return modal.checkVisibility?.({ visibilityProperty: true }) ?? true;
	}

	function inOverlay(element: Element): boolean {
		const overlay = element.closest(OVERLAY_SELECTOR);
		return overlay !== null && !overlay.contains(root);
	}

	function forget(): void {
		anchor = null;
		observer.disconnect();
		if (timer !== null) clearTimeout(timer);
		timer = null;
	}

	/** Wait a turn, so a closing dialog can restore focus before we look. */
	function schedule(): void {
		if (!anchor || timer !== null) return;
		timer = setTimeout(() => {
			timer = null;
			recover();
		}, 0);
	}

	function focusLost(target: HTMLElement): boolean {
		const active = doc.activeElement;
		if (active && active !== doc.body && active !== target) return false;
		// A connected, enabled target means nothing took focus from the user.
		return !target.isConnected || target.matches(":disabled");
	}

	function recover(): void {
		if (!anchor || !focusLost(anchor.target)) return;
		const { items: before, item } = anchor;
		const allItemsConnected = before.every((entry) => entry.isConnected);
		if (allItemsConnected && (anchor.target.isConnected || !item?.isConnected)) return;
		// A modal still holds the page: wait for it to close.
		if (Array.from(doc.querySelectorAll(MODAL_SELECTOR)).some(isBlocking)) return;

		const now = listItems();

		if (now.length > 0) {
			const index = item ? before.indexOf(item) : before.findIndex((entry) => !entry.isConnected);
			const next = item?.isConnected
				? item
				: (before.slice(index + 1).find((entry) => entry.isConnected) ??
					now[index] ??
					now[now.length - 1]!);
			forget();
			focusItem(next);
			return;
		}

		const empty = root.querySelector<HTMLElement>(EMPTY_SELECTOR);
		// Still loading: the next mutation brings us back.
		if (!empty && root.querySelector(LOADING_SELECTOR)) return;
		const fallback = empty ?? findHeading();
		forget();
		if (fallback) focusStatic(fallback);
	}

	function findHeading(): HTMLElement | null {
		for (let scope: HTMLElement | null = root; scope; scope = scope.parentElement) {
			const heading = scope.querySelector<HTMLElement>(HEADING_SELECTOR);
			if (heading) return heading;
		}
		return null;
	}

	const observer = new MutationObserver(schedule);

	function handleFocusIn(event: FocusEvent): void {
		const target = event.target;
		if (!(target instanceof HTMLElement) || inOverlay(target)) return;
		if (!root.contains(target)) {
			forget();
			return;
		}

		const items = listItems();
		let item = items.find((entry) => entry.contains(target)) ?? null;
		if (!item) {
			if (!target.closest(BATCH_SELECTOR)) {
				forget();
				return;
			}
			item = anchor?.item?.isConnected ? anchor.item : null;
		}

		if (!anchor) {
			// Watch the body: dialogs that hold focus while items go live outside
			// the list.
			observer.observe(doc.body, {
				subtree: true,
				childList: true,
				attributes: true,
				attributeFilter: ["disabled"],
			});
		}
		anchor = { target, items, item };
	}

	function handlePointerDown(event: Event): void {
		const target = event.target;
		if (!anchor || !(target instanceof Element)) return;
		if (anchor.target.contains(target) || inOverlay(target)) return;
		// A click elsewhere is the user moving, even onto nothing focusable.
		forget();
	}

	doc.addEventListener("focusin", handleFocusIn);
	doc.addEventListener("focusout", schedule);
	doc.addEventListener("pointerdown", handlePointerDown, true);

	return {
		destroy() {
			forget();
			doc.removeEventListener("focusin", handleFocusIn);
			doc.removeEventListener("focusout", schedule);
			doc.removeEventListener("pointerdown", handlePointerDown, true);
		},
	};
}
