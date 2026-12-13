import { readdir } from "node:fs/promises";
import path from "node:path";
import {
	ENV_AUTHORITY_RULE_IDS,
	pushViolation,
	readTextFile,
	type EnvAuthorityViolation,
	type ParsedEnvToml,
} from "./types.js";

export interface BlueprintEnvVar {
	key?: string;
	lineNumber: number;
	hasPlainValue: boolean;
	hasSafeSource: boolean;
	fromGroup?: string;
}

export interface BlueprintService {
	name: string;
	lineNumber: number;
	envVars: BlueprintEnvVar[];
}

function stripYamlComment(line: string): string {
	let inSingle = false;
	let inDouble = false;
	for (let i = 0; i < line.length; i++) {
		const ch = line[i];
		if (!inDouble && ch === "'") {
			inSingle = !inSingle;
			continue;
		}
		if (!inSingle && ch === '"') {
			inDouble = !inDouble;
			continue;
		}
		if (!inSingle && !inDouble && ch === "#" && (i === 0 || /\s/.test(line[i - 1] ?? ""))) {
			return line.slice(0, i);
		}
	}
	return line;
}

function unquoteYamlScalar(raw: string): string {
	const trimmed = raw.trim();
	if (
		(trimmed.startsWith('"') && trimmed.endsWith('"')) ||
		(trimmed.startsWith("'") && trimmed.endsWith("'"))
	) {
		return trimmed.slice(1, -1);
	}
	return trimmed;
}

/**
 * Focused Render blueprint YAML parser for `services[*].name` and `services[*].envVars[*]`.
 * Never stores or returns secret values — only key names and whether a plain `value:` was used.
 */
export function parseRenderBlueprint(content: string): BlueprintService[] {
	const services: BlueprintService[] = [];
	const lines = content.split(/\r?\n/);

	let inServices = false;
	let serviceItemIndent = -1;
	let currentService: BlueprintService | undefined;
	let inEnvVars = false;
	let envVarsIndent = -1;
	let currentEnvVar: BlueprintEnvVar | undefined;

	const finishEnvVar = () => {
		if (currentService && currentEnvVar) {
			currentService.envVars.push(currentEnvVar);
		}
		currentEnvVar = undefined;
	};

	const finishService = () => {
		finishEnvVar();
		if (currentService) {
			services.push(currentService);
		}
		currentService = undefined;
		inEnvVars = false;
		envVarsIndent = -1;
	};

	for (let i = 0; i < lines.length; i++) {
		const rawLine = stripYamlComment(lines[i] ?? "");
		if (rawLine.trim().length === 0) continue;

		const indent = rawLine.length - rawLine.trimStart().length;
		const trimmed = rawLine.trim();

		// Top-level key
		if (indent === 0) {
			if (trimmed === "services:") {
				inServices = true;
				serviceItemIndent = -1;
			} else {
				finishService();
				inServices = false;
			}
			continue;
		}

		if (!inServices) continue;

		// New service item under `services:`
		if (trimmed.startsWith("- ") && (serviceItemIndent === -1 || indent === serviceItemIndent)) {
			finishService();
			serviceItemIndent = indent;
			currentService = { name: "", lineNumber: i + 1, envVars: [] };
			const rest = trimmed.slice(2).trim();
			if (rest.startsWith("name:")) {
				currentService.name = unquoteYamlScalar(rest.slice("name:".length));
			}
			continue;
		}

		if (!currentService) continue;

		// Leaving envVars section when indentation returns to or above envVarsIndent
		if (inEnvVars && indent <= envVarsIndent) {
			finishEnvVar();
			inEnvVars = false;
			envVarsIndent = -1;
		}

		if (!inEnvVars) {
			if (trimmed.startsWith("name:") && indent > serviceItemIndent && !currentService.name) {
				currentService.name = unquoteYamlScalar(trimmed.slice("name:".length));
			} else if (trimmed === "envVars:") {
				inEnvVars = true;
				envVarsIndent = indent;
			}
			continue;
		}

		// Inside envVars:
		if (trimmed.startsWith("- ")) {
			finishEnvVar();
			currentEnvVar = {
				lineNumber: i + 1,
				hasPlainValue: false,
				hasSafeSource: false,
			};
			const rest = trimmed.slice(2).trim();
			applyEnvVarField(currentEnvVar, rest);
			continue;
		}

		if (currentEnvVar && indent > envVarsIndent) {
			applyEnvVarField(currentEnvVar, trimmed);
		}
	}

	finishService();
	return services;
}

function applyEnvVarField(entry: BlueprintEnvVar, fieldLine: string): void {
	const colonIndex = fieldLine.indexOf(":");
	if (colonIndex === -1) return;
	const field = fieldLine.slice(0, colonIndex).trim();
	const value = fieldLine.slice(colonIndex + 1).trim();

	if (field === "key") {
		entry.key = unquoteYamlScalar(value);
	} else if (field === "value") {
		entry.hasPlainValue = true;
	} else if (field === "sync" && value.toLowerCase() === "false") {
		entry.hasSafeSource = true;
	} else if (field === "fromDatabase" || field === "fromService") {
		entry.hasSafeSource = true;
	} else if (field === "fromGroup") {
		const groupName = unquoteYamlScalar(value);
		if (groupName.length > 0) {
			entry.fromGroup = groupName;
			entry.hasSafeSource = true;
		}
	}
}

function globMatches(fileName: string, pattern: string): boolean {
	const escaped = pattern.replace(/[.+^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*");
	return new RegExp(`^${escaped}$`).test(fileName);
}

export async function resolveBlueprintPaths(
	root: string,
	configured?: string[],
): Promise<string[]> {
	const patterns =
		configured && configured.length > 0 ? configured : ["infra/render/*.render.yaml"];
	const matched = new Set<string>();

	for (const rawPattern of patterns) {
		const pattern = rawPattern.replace(/^\.\//, "");
		if (!pattern.includes("*")) {
			const content = await readTextFile(path.join(root, pattern));
			if (content !== undefined) matched.add(pattern);
			continue;
		}

		const dirPart = path.dirname(pattern);
		const basePattern = path.basename(pattern);
		const absDir = dirPart === "." ? root : path.join(root, dirPart);
		let entries;
		try {
			entries = await readdir(absDir, { withFileTypes: true });
		} catch {
			continue;
		}
		for (const entry of entries) {
			if (!entry.isFile()) continue;
			if (globMatches(entry.name, basePattern)) {
				const rel = dirPart === "." ? entry.name : `${dirPart}/${entry.name}`;
				matched.add(rel.replace(/\\/g, "/"));
			}
		}
	}

	return [...matched].sort((a, b) => a.localeCompare(b));
}

export async function checkBlueprints(
	root: string,
	parsed: ParsedEnvToml,
	violations: EnvAuthorityViolation[],
): Promise<void> {
	const blueprintPaths = await resolveBlueprintPaths(root, parsed.scan.blueprints);

	for (const relativePath of blueprintPaths) {
		const content = await readTextFile(path.join(root, relativePath));
		if (!content) continue;

		const services = parseRenderBlueprint(content);
		for (const service of services) {
			const presentCanonicalKeys = new Set<string>();

			for (const envVar of service.envVars) {
				if (!envVar.key) continue;
				const canonical = parsed.aliasToCanonical.get(envVar.key) ?? envVar.key;
				const decl = parsed.keys.get(canonical);

				if (!decl) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.BLUEPRINT_KEY_UNDECLARED,
						relativePath,
						`service ${service.name || "(unnamed)"} line ${envVar.lineNumber}: ${envVar.key} is not declared in config/env.toml`,
					);
					continue;
				}

				presentCanonicalKeys.add(canonical);

				if (decl.class === "secret" && (envVar.hasPlainValue || !envVar.hasSafeSource)) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.BLUEPRINT_SECRET_PLAINTEXT,
						relativePath,
						`service ${service.name || "(unnamed)"} line ${envVar.lineNumber}: secret ${envVar.key} must use sync: false, fromDatabase, fromService, or fromGroup (never a plain value:)`,
					);
				}
			}

			const mappedConsumers = parsed.blueprintServices[service.name];
			if (!mappedConsumers || mappedConsumers.length === 0) continue;

			const consumerSet = new Set(mappedConsumers);
			for (const [keyName, decl] of parsed.keys) {
				if (decl.required !== "always" && decl.required !== "deployed") continue;
				if (!decl.consumers.some((consumer) => consumerSet.has(consumer))) continue;
				if (!presentCanonicalKeys.has(keyName)) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.BLUEPRINT_REQUIRED_KEY_MISSING,
						relativePath,
						`service ${service.name} (consumer ${mappedConsumers.join(", ")}) is missing required (${decl.required}) key ${keyName}`,
					);
				}
			}
		}
	}
}
