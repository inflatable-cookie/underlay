import { readdirSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { describe, expect, it } from "vitest";

const require = createRequire(import.meta.url);
const themeDirectory = dirname(require.resolve("@inflatable-cookie/poodle-core/tokens/themes.css"));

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

function surface(css: string, name: string): string {
	return (
		css.match(
			// Poodle writes these as `oklab(from #hex ...)`, or `oklch` before 0.6.
			new RegExp(`--poodle-color-background-${name}: okl(?:ab|ch)\\(from (#[0-9a-f]{6})`, "i"),
		)?.[1] ??
		css.match(new RegExp(`--poodle-color-background-${name}:\\s*(#[0-9a-f]{6})`, "i"))?.[1] ??
		""
	);
}

function hexToken(css: string, token: string): string {
	return css.match(new RegExp(`${token}:\\s*(#[0-9a-f]{6})`, "i"))?.[1] ?? "";
}

const themes = readdirSync(themeDirectory)
	.filter((file) => file === "poodle-tokens.css" || /^poodle-theme-.+\.css$/.test(file))
	.map((file) => {
		const css = readFileSync(resolve(themeDirectory, file), "utf8");
		return {
			name:
				file === "poodle-tokens.css"
					? "default"
					: file.slice("poodle-theme-".length, -".css".length),
			surfaces: ["canvas", "surface", "panel", "elevated"].map((name) => surface(css, name)),
			colors: {
				text: hexToken(css, "--poodle-color-text-primary"),
				muted: hexToken(css, "--poodle-color-text-secondary"),
				danger: hexToken(css, "--poodle-color-status-danger"),
			},
		};
	});

describe("Poodle theme colours", () => {
	it("finds Poodle's themes and default", () => {
		expect(themes.length).toBeGreaterThan(5);
		expect(themes.some((theme) => theme.name === "default")).toBe(true);
	});

	it.each(themes)(
		"keeps text, muted text and danger text readable on $name",
		({ surfaces, colors }) => {
			expect(colors.text).toMatch(/^#[0-9a-f]{6}$/i);
			expect(colors.muted).toMatch(/^#[0-9a-f]{6}$/i);
			expect(colors.danger).toMatch(/^#[0-9a-f]{6}$/i);
			for (const value of surfaces) {
				expect(value).toMatch(/^#[0-9a-f]{6}$/i);
				for (const [role, color] of Object.entries(colors)) {
					expect(contrast(color, value), `${role} on ${value}`).toBeGreaterThanOrEqual(4.5);
				}
			}
		},
	);
});
