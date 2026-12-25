import { expect, it, vi } from "vitest";
import { createHttpClient } from "../../src/client/http";

it.each([
	["https://example.test", "/v1/consent?x=1", "/v1/consent?x=1"],
	["https://example.test/api", "/v1/consent?x=1", "/api/v1/consent?x=1"],
	["https://example.test/api/", "v1/consent?x=1", "/api/v1/consent?x=1"],
	["https://example.test/api", "https://example.test/api/v1/consent", "/api/v1/consent"],
])("resolves %s with path %s to %s", async (baseUrl, path, expected) => {
	const fetch = vi.fn(async () => new Response(null, { status: 204 }));
	const client = createHttpClient({ baseUrl, fetch });
	await client.get(path);
	expect(fetch).toHaveBeenCalledExactlyOnceWith(
		"https://example.test" + expected,
		expect.objectContaining({ method: "GET" }),
	);
});

it("rejects a request that traverses outside its mount", async () => {
	const fetch = vi.fn();
	const client = createHttpClient({ baseUrl: "https://example.test/v1/api/", fetch });
	await expect(client.get("/stuff/%2e%2e/../../other")).rejects.toThrow(/mount/);
	expect(fetch).not.toHaveBeenCalled();
});
