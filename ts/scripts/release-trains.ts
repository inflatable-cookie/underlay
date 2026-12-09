import { readFileSync } from "node:fs";
import { parse } from "smol-toml";
import { field } from "../src/tools/contract-versions.js";

export const trains = {
	rust: { manifest: "Cargo.toml", changelog: "rust/CHANGELOG.md" },
	ts: { manifest: "package.json", changelog: "ts/CHANGELOG.md" },
	config: { manifest: "ts/config/package.json", changelog: "ts/config/CHANGELOG.md" },
} as const;

export type Train = keyof typeof trains;
export const trainNames = ["rust", "ts", "config"] as const;
const versionPattern = "(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)";
const versionRegex = new RegExp(`^${versionPattern}$`);
const tagRegex = new RegExp(`^(rust|ts|config)-v(${versionPattern})$`);

export function isTrain(value: string): value is Train {
	return Object.hasOwn(trains, value);
}

export function readReleaseVersion(train: Train): string {
	const { manifest } = trains[train];
	const source = readFileSync(manifest, "utf8");
	const version =
		train === "rust"
			? field(parse(source), "workspace", "package", "version")
			: field(JSON.parse(source), "version");
	if (typeof version !== "string" || !versionRegex.test(version)) {
		throw new Error(`${manifest} must declare a stable X.Y.Z release version.`);
	}
	return version;
}

export function parseReleaseTag(tag: string): { train: Train; version: string } {
	const match = tag.match(tagRegex);
	if (!match || !isTrain(match[1])) {
		throw new Error(
			`Invalid Underlay release tag ${JSON.stringify(tag)}. Use rust-vX.Y.Z, ts-vX.Y.Z or config-vX.Y.Z.`,
		);
	}
	return { train: match[1], version: match[2] };
}

export function plannedVersion(current: string, breaking: boolean): string {
	const [major, minor, patch] = current.split(".").map(Number);
	if (major === 0 && minor < 14) return "0.14.0";
	if (!breaking) return `${major}.${minor}.${patch + 1}`;
	return major === 0 ? `0.${minor + 1}.0` : `${major + 1}.0.0`;
}
