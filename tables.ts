import type { TomlTable, TomlValue } from "smol-toml";

export type ConfigValue = TomlValue;
export type ConfigTable = TomlTable;

export function readDottedValue<T = ConfigValue>(
	config: ConfigTable,
	dottedKey: string,
): T | undefined {
	let current: ConfigValue | undefined = config;

	for (const part of dottedKey.split(".")) {
		if (
			isUnsafeKey(part) ||
			!isTable(current) ||
			!Object.prototype.hasOwnProperty.call(current, part)
		) {
			return undefined;
		}

		current = current[part];
	}

	return current as T | undefined;
}

export function mergeTables(target: ConfigTable, overlay: ConfigTable): void {
	for (const [key, value] of Object.entries(overlay)) {
		if (isUnsafeKey(key)) {
			continue;
		}
		const current = target[key];
		if (isTable(current) && isTable(value)) {
			mergeTables(current, value);
		} else {
			target[key] = value;
		}
	}
}

export function setDottedValue(target: ConfigTable, dottedKey: string, value: ConfigValue): void {
	const parts = dottedKey.split(".");
	if (parts.some((part) => part.trim().length === 0)) {
		throw new Error(`Config override key is empty: ${dottedKey}`);
	}
	if (parts.some(isUnsafeKey)) {
		throw new Error(`Config override key contains a forbidden segment: ${dottedKey}`);
	}

	let current = target;
	for (const part of parts.slice(0, -1)) {
		const next = current[part];
		if (next === undefined) {
			const table: ConfigTable = {};
			current[part] = table;
			current = table;
		} else if (isTable(next)) {
			current = next;
		} else {
			throw new Error(`Config override cannot descend through non-table value: ${dottedKey}`);
		}
	}

	current[parts[parts.length - 1]!] = value;
}

export function isUnsafeKey(key: string): boolean {
	return key === "__proto__" || key === "constructor" || key === "prototype";
}

export function isTable(value: unknown): value is ConfigTable {
	return (
		value !== null && typeof value === "object" && !Array.isArray(value) && !(value instanceof Date)
	);
}
