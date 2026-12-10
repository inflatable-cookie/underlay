import { afterEach, describe, expect, it, vi } from "vitest";
import { createHttpClient } from "../../../src/client/http";
import { mockFetchSuccess } from "../../utils/http-mocks";

describe("HTTP client debug query redaction", () => {
	afterEach(() => {
		vi.restoreAllMocks();
	});

	it("logs the request pathname without query data", async () => {
		const consoleSpy = vi.spyOn(console, "log").mockImplementation(() => {});
		const client = createHttpClient({
			baseUrl: "https://api.example.com",
			debug: true,
			fetch: mockFetchSuccess({}),
		});

		await client.get("/reset?token=secret&email=a@b.c");

		const output = consoleSpy.mock.calls.flat().join(" ");
		expect(output).toContain("/reset");
		expect(output).not.toContain("?");
		expect(output).not.toContain("secret");
		expect(output).not.toContain("a@b.c");
	});
});
