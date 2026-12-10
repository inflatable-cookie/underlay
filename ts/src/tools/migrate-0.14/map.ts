import { readFileSync } from "node:fs";
import { parse } from "smol-toml";

export type Table = Record<string, unknown>;
export const isTable = (value: unknown): value is Table =>
	typeof value === "object" && value !== null && !Array.isArray(value);
export const isStrings = (value: unknown): value is string[] =>
	Array.isArray(value) && value.every((item: unknown) => typeof item === "string");

interface Move {
	from_crate: string;
	to_crate: string;
	module: string;
	items?: string[];
	macros?: string[];
	feature?: string;
	default_features?: string[];
	features?: Record<string, string>;
}

interface PathFeatures {
	crate: string;
	paths: string[];
	feature: string;
}

export const rustName = (crate: string) => crate.replaceAll("-", "_");
export const cargoName = (crate: string) => crate.replaceAll("_", "-");

function isMove(value: unknown): value is Move {
	return (
		isTable(value) &&
		typeof value.from_crate === "string" &&
		typeof value.to_crate === "string" &&
		typeof value.module === "string" &&
		(value.items === undefined || isStrings(value.items)) &&
		(value.macros === undefined || isStrings(value.macros)) &&
		(value.feature === undefined || typeof value.feature === "string") &&
		(value.default_features === undefined || isStrings(value.default_features)) &&
		(value.features === undefined ||
			(isTable(value.features) &&
				Object.values(value.features).every((v) => typeof v === "string")))
	);
}

function isPathFeatures(value: unknown): value is PathFeatures {
	return (
		isTable(value) &&
		typeof value.crate === "string" &&
		isStrings(value.paths) &&
		typeof value.feature === "string"
	);
}

const map = parse(
	readFileSync(new URL("../../../../rust/consolidation-map.toml", import.meta.url), "utf8"),
);
function rules<T>(value: unknown, isRule: (value: unknown) => value is T): T[] {
	if (!Array.isArray(value) || !value.every(isRule)) {
		throw new Error("Invalid Underlay consolidation map");
	}
	return value;
}

export const moves = new Map<string, Move[]>();
for (const move of rules(map.moves, isMove)) {
	const existing = moves.get(move.from_crate) ?? [];
	existing.push(move);
	moves.set(move.from_crate, existing);
}

export const pathFeatures = new Map<string, { prefix: string[]; feature: string }[]>();
for (const rule of rules(map.path_features, isPathFeatures)) {
	const existing = pathFeatures.get(rule.crate) ?? [];
	for (const path of rule.paths) {
		existing.push({ prefix: path.split("::"), feature: rule.feature });
	}
	pathFeatures.set(rule.crate, existing);
}

// Peek at the root exports for item moves before falling through to a whole-crate move.
export function resolveMove(crate: string, item: string | undefined) {
	const candidates = moves.get(crate) ?? [];
	if (item === "*") {
		return candidates.some((rule) => rule.items) ? undefined : candidates[0];
	}
	return (
		candidates.find(
			(rule) => item && (rule.items?.includes(item) || rule.macros?.includes(item)),
		) ?? candidates.find((rule) => !rule.items)
	);
}
