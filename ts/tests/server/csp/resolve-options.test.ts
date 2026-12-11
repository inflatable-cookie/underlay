import { describe, expect, it, vi } from "vitest";
import { createCspResolveOptions } from "../../../src/server/csp";

describe("createCspResolveOptions", () => {
	it("leaves a nonce placeholder in a rendered body script unchanged", async () => {
		const options = createCspResolveOptions("request-nonce");
		const html = '<body><script nonce="%sveltekit.nonce%"></script></body>';

		expect(await (options.transformPageChunk?.({ html, done: true }) ?? html)).toBe(html);
	});

	it("passes custom resolve options through unchanged", async () => {
		const transformPageChunk = vi.fn(async ({ html }: { html: string }) => `${html}<!-- end -->`);
		const existingOptions = {
			transformPageChunk,
			filterSerializedResponseHeaders: (name: string) => name === "content-type",
			preload: ({ type }: { type: string }) => type === "js",
		};
		const options = createCspResolveOptions("request-nonce", existingOptions);
		const chunk = { html: '<body data-marker="%sveltekit.nonce%"></body>', done: true };

		expect(options).toBe(existingOptions);
		await expect(options.transformPageChunk?.(chunk)).resolves.toBe(`${chunk.html}<!-- end -->`);
		expect(transformPageChunk).toHaveBeenCalledExactlyOnceWith(chunk);
	});
});
