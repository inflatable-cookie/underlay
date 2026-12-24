import { defineConfig } from "vitest/config";

export default defineConfig({
	test: {
		environment: "node",
		include: ["ts/tests/browser/**/*.browser.ts"],
		globalSetup: ["./ts/tests/browser/serve.ts"],
		// The files run side by side, and so do the tests in each.
		sequence: { concurrent: true },
		maxConcurrency: 10,
		testTimeout: 30_000,
	},
});
