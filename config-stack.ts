import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

import { parse } from "smol-toml";
import {
	isTable,
	mergeTables,
	setDottedValue,
	type ConfigTable,
	type ConfigValue,
} from "./tables.js";

export { readDottedValue, type ConfigTable, type ConfigValue } from "./tables.js";

export const DEFAULT_CONFIG_DIR = "config";
export const DEFAULT_ENVIRONMENT = "dev";
export const DEFAULT_ENV_VAR = "ENVIRONMENT";
export const LEGACY_ENV_VAR = "ENVIRONMENT_NAME";

export interface LoadConfigStackOptions {
	projectRoot?: string;
	configDir?: string;
	environment?: string;
	environmentVar?: string;
	localOverlay?: string | false;
	envOverrides?: Record<string, ConfigValue | undefined>;
}

let warnedLegacyEnvironment = false;
let warnedLegacyStack = false;

export function environmentName(options: LoadConfigStackOptions = {}): string {
	let raw = options.environment ?? process.env[options.environmentVar ?? DEFAULT_ENV_VAR];
	if (raw === undefined && options.environmentVar === undefined) {
		raw = process.env[LEGACY_ENV_VAR];
		if (raw !== undefined && !warnedLegacyEnvironment) {
			warnedLegacyEnvironment = true;
			console.warn("ENVIRONMENT_NAME is deprecated; set ENVIRONMENT instead");
		}
	}
	raw ??= DEFAULT_ENVIRONMENT;

	const trimmed = raw.trim();
	if (trimmed.length === 0) {
		return DEFAULT_ENVIRONMENT;
	}
	assertSafeConfigName(trimmed, "environment");
	return trimmed;
}

function assertSafeConfigName(name: string, kind: string): void {
	if (name === ".." || name.includes("/") || name.includes("\\") || name.includes("\0")) {
		throw new Error(`Config ${kind} name contains path separators or traversal: ${name}`);
	}
}

/** @deprecated Use loadConfig from @inflatable-cookie/underlay-config. */
export function loadConfigStack(options: LoadConfigStackOptions = {}): ConfigTable {
	if (!warnedLegacyStack) {
		warnedLegacyStack = true;
		console.warn(
			"loadConfigStack is deprecated; use loadConfig from @inflatable-cookie/underlay-config",
		);
	}
	const configDir =
		options.configDir ?? join(options.projectRoot ?? process.cwd(), DEFAULT_CONFIG_DIR);
	const environment = environmentName(options);
	const localOverlay = options.localOverlay === false ? null : (options.localOverlay ?? "local");
	const merged: ConfigTable = {};

	mergeConfigFile(merged, join(configDir, "default.toml"), true);
	mergeConfigFile(merged, join(configDir, `${environment}.toml`), false);

	if (localOverlay) {
		assertSafeConfigName(localOverlay, "localOverlay");
		mergeConfigFile(merged, join(configDir, `${localOverlay}.toml`), false);
	}

	for (const [key, value] of Object.entries(options.envOverrides ?? {})) {
		if (value !== undefined) {
			setDottedValue(merged, key, value);
		}
	}

	return merged;
}

function mergeConfigFile(target: ConfigTable, path: string, required: boolean): void {
	if (!existsSync(path)) {
		if (required) {
			throw new Error(`Missing config file: ${path}`);
		}
		return;
	}

	const parsed = parse(readFileSync(path, "utf8"));
	if (!isTable(parsed)) {
		throw new Error(`Config file must parse to a TOML table: ${path}`);
	}

	mergeTables(target, parsed);
}
