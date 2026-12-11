type ResolveOptions = {
	transformPageChunk?: (input: { html: string; done: boolean }) => string | Promise<string>;
	filterSerializedResponseHeaders?: (name: string, value: string) => boolean;
	preload?: (input: { type: string; path: string }) => boolean;
};

/** @deprecated Configure CSP with SvelteKit's `kit.csp` and pass resolve options directly. */
export function createCspResolveOptions(
	_nonce: string,
	existingOptions: ResolveOptions = {},
): ResolveOptions {
	return existingOptions;
}
