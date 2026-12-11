import { describe, expect, it, vi } from "vitest";
import { createCspResolveOptions } from "../../../src/server/csp";

describe("createCspResolveOptions", () => {
	it("adds no transform when called without resolve options", () => {
		const options = createCspResolveOptions("request-nonce");
		expect(options.transformPageChunk).toBeUndefined();
	});

	it("passes custom resolve options through without stamping a body script", async () => {
		const transformPageChunk = vi.fn(async ({ html }: { html: string }) => `${html}<!-- end -->`);
		const existingOptions = {
			transformPageChunk,
			filterSerializedResponseHeaders: (name: string) => name === "content-type",
			preload: ({ type }: { type: string }) => type === "js",
		};
		const options = createCspResolveOptions("request-nonce", existingOptions);
		const chunk = { html: '<body><script nonce="%sveltekit.nonce%"></script></body>', done: true };

		expect(options).toBe(existingOptions);
		await expect(options.transformPageChunk?.(chunk)).resolves.toBe(`${chunk.html}<!-- end -->`);
		expect(transformPageChunk).toHaveBeenCalledExactlyOnceWith(chunk);
	});
});
