import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { scanRoot } from "../../scripts/check-underlay-colors";

const tempDirs: string[] = [];

async function fixture(file: string, content: string): Promise<string> {
	const dir = await mkdtemp(path.join(tmpdir(), "underlay-colors-"));
	tempDirs.push(dir);
	const target = path.join(dir, file);
	await mkdir(path.dirname(target), { recursive: true });
	await writeFile(target, content);
	return dir;
}

afterEach(async () => {
	await Promise.all(tempDirs.splice(0).map((dir) => rm(dir, { recursive: true, force: true })));
});

describe("check-underlay-colors", () => {
	it("accepts a valid Poodle default and an allowed fixed shadow", async () => {
		const dir = await fixture(
			"ts/src/templates/Example.svelte",
			`<style>
  .example { color: var(--underlay-color-text, var(--poodle-color-text-primary)); }
  .preview { box-shadow: 0 4px 12px rgba(0, 0, 0, 0.3); }
</style>`,
		);
		// The shadow is only allowed in MediaPreviewTab; use the real allowed path.
		const allowed = await fixture(
			"ts/src/templates/MediaPreviewTab.svelte",
			`<style>
  .example { color: var(--underlay-color-text, var(--poodle-color-text-primary)); }
  .preview { box-shadow: 0 4px 12px rgba(0, 0, 0, 0.3); }
</style>`,
		);
		expect(scanRoot(dir).some((item) => item.message.includes("fixed colour"))).toBe(true);
		expect(scanRoot(allowed)).toEqual([]);
	});

	it("fails on a read without its Poodle default", async () => {
		const dir = await fixture(
			"ts/src/templates/Example.svelte",
			`<style>.example { color: var(--underlay-color-text); }</style>`,
		);
		const violations = scanRoot(dir);
		expect(violations).toHaveLength(1);
		expect(violations[0].message).toContain("without its Poodle default");
	});

	it("fails on a name outside the table", async () => {
		const dir = await fixture(
			"ts/src/templates/Example.svelte",
			`<style>.example { color: var(--underlay-color-primary, var(--poodle-color-accent-text)); }</style>`,
		);
		const violations = scanRoot(dir);
		expect(violations).toHaveLength(1);
		expect(violations[0].message).toContain("outside the colour table");
	});

	it("fails on a definition in Underlay's own CSS", async () => {
		const dir = await fixture(
			"ts/src/styles/example.css",
			`:root { --underlay-color-text: var(--poodle-color-text-primary); }`,
		);
		const violations = scanRoot(dir);
		expect(violations).toHaveLength(1);
		expect(violations[0].message).toContain("defines --underlay-color-text");
	});

	it("fails on a fixed colour in component styles", async () => {
		const dir = await fixture(
			"ts/src/templates/Example.svelte",
			`<style>
.example { color: #64748b; }
.example-two { background: rgba(0, 0, 0, 0.2); }
</style>`,
		);
		const violations = scanRoot(dir);
		expect(violations).toHaveLength(2);
		expect(violations.every((item) => item.message.includes("fixed colour"))).toBe(true);
	});

	it("fails on a wrong Poodle default", async () => {
		const dir = await fixture(
			"ts/src/templates/Example.svelte",
			`<style>.example { color: var(--underlay-color-text, var(--poodle-color-text-secondary)); }</style>`,
		);
		const violations = scanRoot(dir);
		expect(violations).toHaveLength(1);
		expect(violations[0].message).toContain("wrong Poodle default");
	});
});
