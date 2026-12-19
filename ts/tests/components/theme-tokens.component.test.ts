import { readdirSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { describe, expect, it } from "vitest";

const require = createRequire(import.meta.url);
const root = resolve(import.meta.dirname, "../..");
const tokens = readFileSync(resolve(root, "src/styles/tokens.css"), "utf8");
const themeDirectory = dirname(require.resolve("@inflatable-cookie/poodle-core/tokens/themes.css"));

const darkBlock = tokens.match(/(\[data-theme="dark"\],[^{]*\.dark) \{([^}]*)\}/);
const darkSelectors = darkBlock?.[1] ?? "";
const lightValue = tokens.match(/--underlay-color-danger-strong: (#[0-9a-f]{6})/i)?.[1] ?? "";
const darkValue =
	darkBlock?.[2].match(/--underlay-color-danger-strong: (#[0-9a-f]{6})/i)?.[1] ?? "";

function luminance(hex: string): number {
	const [r, g, b] = [1, 3, 5].map((index) => {
		const channel = parseInt(hex.slice(index, index + 2), 16) / 255;
		return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
	});
	return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(a: string, b: string): number {
	const [low, high] = [luminance(a), luminance(b)].sort((x, y) => x - y);
	return (high + 0.05) / (low + 0.05);
}

const themes = readdirSync(themeDirectory)
	.filter((file) => /^poodle-theme-.+\.css$/.test(file))
	.map((file) => {
		const css = readFileSync(resolve(themeDirectory, file), "utf8");
		const surfaces = ["canvas", "surface", "panel", "elevated"].map(
			(name) =>
				css.match(
					// Poodle writes these as `oklab(from #hex ...)`, or `oklch` before 0.6.
					new RegExp(`--poodle-color-background-${name}: okl(?:ab|ch)\\(from (#[0-9a-f]{6})`, "i"),
				)?.[1] ?? "",
		);
		return { name: file.slice("poodle-theme-".length, -".css".length), surfaces };
	});

describe("tokens.css dark mode", () => {
	it("finds Poodle's themes", () => {
		expect(themes.length).toBeGreaterThan(5);
	});

	it.each(themes)("keeps danger text readable on $name", ({ name, surfaces }) => {
		const dark = luminance(surfaces[0]) < 0.18;
		expect(darkSelectors.includes(`[data-theme="${name}"]`)).toBe(dark);
		for (const surface of surfaces) {
			expect(contrast(dark ? darkValue : lightValue, surface)).toBeGreaterThanOrEqual(4.5);
		}
	});
});
