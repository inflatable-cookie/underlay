export function handleRowLinkClick(
	event: MouseEvent,
	href: string,
	navigate?: (href: string) => unknown,
): void {
	if (!navigate || event.defaultPrevented) return;
	if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey)
		return;
	event.preventDefault();
	void navigate(href);
}
