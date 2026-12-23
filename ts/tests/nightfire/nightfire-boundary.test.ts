import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { findNightfireImports } from "../../scripts/check-nightfire-boundary";

const fixturesDir = path.join(
	path.dirname(fileURLToPath(import.meta.url)),
	"../fixtures/nightfire-boundary",
);

function fixture(name: string): string {
	return readFileSync(path.join(fixturesDir, name), "utf8");
}

describe("nightfire boundary guard", () => {
	it("rejects a CommonJS require of Nightfire outside ts/src/nightfire/", () => {
		const errors = findNightfireImports(
			"ts/src/templates/commonjs-require.cjs",
			fixture("commonjs-require.cjs"),
		);

		expect(errors).toHaveLength(1);
		expect(errors[0]).toContain("@inflatable-cookie/nightfire/renderer");
	});

	it("rejects a TypeScript import-equals require of Nightfire outside ts/src/nightfire/", () => {
		const errors = findNightfireImports(
			"ts/src/templates/import-equals-require.cts",
			fixture("import-equals-require.cts"),
		);

		expect(errors).toHaveLength(1);
		expect(errors[0]).toContain("@inflatable-cookie/nightfire/utils");
	});

	it("rejects a relative require that resolves into ts/src/nightfire/", () => {
		const errors = findNightfireImports(
			"ts/src/templates/relative-require.cjs",
			fixture("relative-require.cjs"),
		);

		expect(errors).toHaveLength(1);
		expect(errors[0]).toContain("../nightfire/ContentCard.svelte");
	});

	it("allows Nightfire imports inside ts/src/nightfire/", () => {
		expect(
			findNightfireImports("ts/src/nightfire/ContentCard.svelte", fixture("commonjs-require.cjs")),
		).toEqual([]);
	});

	it("allows ordinary imports outside ts/src/nightfire/", () => {
		expect(findNightfireImports("ts/src/templates/esm-clean.ts", fixture("esm-clean.ts"))).toEqual(
			[],
		);
	});
});
