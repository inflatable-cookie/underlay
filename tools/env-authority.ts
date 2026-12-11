#!/usr/bin/env bun

/**
 * Consumer env/secret-authority checker.
 *
 * Validates `config/env.toml` (Contract 031) against scanned source reads,
 * secrets manifests (`infra/secrets.toml` or `effigy.toml`), Render
 * blueprints, and `config/*.toml` overlays. Retains legacy `.txt` support
 * with a deprecation warning during migration, plus `--live` presence checks
 * and a `migrate` subcommand.
 *
 * @example
 * ```bash
 * bun underlay/ts/config/bin/underlay-env-authority.ts /path/to/consumer
 * bun underlay/ts/config/bin/underlay-env-authority.ts --live --consumer api .
 * bun underlay/ts/config/bin/underlay-env-authority.ts migrate .
 * ```
 */

import { mkdir, writeFile } from "node:fs/promises";
import path from "node:path";
import { isCliEntrypoint } from "./cli-entrypoint.js";
import { checkBlueprints } from "./env-authority/blueprints.js";
import { checkLegacyTxtAuthority } from "./env-authority/legacy.js";
import { checkLiveEnvAuthority, type LiveCheckOptions } from "./env-authority/live.js";
import { migrateEnvAuthority } from "./env-authority/migrate.js";
import { checkConfigOverlays } from "./env-authority/overlays.js";
import { parseEnvToml } from "./env-authority/schema.js";
import { checkSecretsManifestAgreement } from "./env-authority/secrets-manifest.js";
import { checkSourceReadsAndUnused, findEnvReaderPaths } from "./env-authority/source-scan.js";
import {
	ENV_AUTHORITY_RULE_IDS,
	ENV_MANIFEST_RELATIVE,
	ENV_TOML_RELATIVE,
	pathExists,
	pushViolation,
	readTextFile,
	REQUIRED_SECRETS_RELATIVE,
	sortViolations,
	type EnvAuthorityRuleId,
	type EnvAuthoritySeverity,
	type EnvAuthorityViolation,
} from "./env-authority/types.js";

export interface MigrateWriteOptions {
	force?: boolean;
}

export async function writeMigratedEnvAuthority(
	rootPath: string,
	options: MigrateWriteOptions = {},
): Promise<string> {
	const root = path.resolve(rootPath);
	const target = path.join(root, ENV_TOML_RELATIVE);
	if (!options.force && (await pathExists(target))) {
		throw new Error(`${ENV_TOML_RELATIVE} already exists; refusing to overwrite without --force`);
	}
	const drafted = await migrateEnvAuthority(root);
	await mkdir(path.dirname(target), { recursive: true });
	await writeFile(target, drafted, "utf8");
	return target;
}

export {
	checkLiveEnvAuthority,
	ENV_AUTHORITY_RULE_IDS,
	migrateEnvAuthority,
	type EnvAuthorityRuleId,
	type EnvAuthoritySeverity,
	type EnvAuthorityViolation,
	type LiveCheckOptions,
};

export async function checkEnvAuthority(rootPath: string): Promise<EnvAuthorityViolation[]> {
	const root = path.resolve(rootPath);
	const violations: EnvAuthorityViolation[] = [];

	const envTomlAbsolute = path.join(root, ENV_TOML_RELATIVE);
	const manifestAbsolute = path.join(root, ENV_MANIFEST_RELATIVE);
	const requiredAbsolute = path.join(root, REQUIRED_SECRETS_RELATIVE);

	const envTomlExists = await pathExists(envTomlAbsolute);
	const manifestExists = await pathExists(manifestAbsolute);
	const requiredExists = await pathExists(requiredAbsolute);
	const legacyExists = manifestExists || requiredExists;

	// Migration (D14): both formats present is an error.
	if (envTomlExists && legacyExists) {
		const legacyFiles = [
			manifestExists ? ENV_MANIFEST_RELATIVE : undefined,
			requiredExists ? REQUIRED_SECRETS_RELATIVE : undefined,
		].filter((item): item is string => item !== undefined);
		pushViolation(
			violations,
			ENV_AUTHORITY_RULE_IDS.AUTHORITY_CONFLICT,
			ENV_TOML_RELATIVE,
			`both ${ENV_TOML_RELATIVE} and legacy files (${legacyFiles.join(", ")}) exist; remove the legacy .txt files`,
		);
		return sortViolations(violations);
	}

	// New declarative config/env.toml mode (Rules 1-6).
	if (envTomlExists) {
		const content = await readTextFile(envTomlAbsolute);
		if (content === undefined) {
			pushViolation(
				violations,
				ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
				ENV_TOML_RELATIVE,
				`${ENV_TOML_RELATIVE} is unreadable`,
			);
			return sortViolations(violations);
		}

		const parsed = parseEnvToml(content, violations);
		if (!parsed) {
			return sortViolations(violations);
		}

		await checkSourceReadsAndUnused(root, parsed, violations);
		await checkSecretsManifestAgreement(root, parsed, violations);
		await checkBlueprints(root, parsed, violations);
		await checkConfigOverlays(root, violations);

		return sortViolations(violations);
	}

	// Legacy .txt mode (with deprecation warning).
	if (legacyExists) {
		await checkLegacyTxtAuthority(root, violations);
		return sortViolations(violations);
	}

	// Neither config/env.toml nor legacy .txt exists: require authority if sources read env.
	const readerPaths = await findEnvReaderPaths(root);
	const firstReader = readerPaths[0];
	if (firstReader) {
		pushViolation(
			violations,
			ENV_AUTHORITY_RULE_IDS.ENV_AUTHORITY_MISSING,
			ENV_TOML_RELATIVE,
			`runtime env reader at ${firstReader} has no ${ENV_TOML_RELATIVE} authority`,
		);
	}

	return sortViolations(violations);
}

export function formatEnvAuthorityReport(
	rootPath: string,
	violations: EnvAuthorityViolation[],
): string {
	const lines: string[] = [`Env authority report for: ${rootPath}`, ""];

	const errors = violations.filter((v) => v.severity === "error");
	const warnings = violations.filter((v) => v.severity === "warning");

	if (violations.length === 0) {
		lines.push("All env authority checks passed.");
		return lines.join("\n");
	}

	for (const violation of violations) {
		const label = violation.severity === "warning" ? "WARN" : "FAIL";
		lines.push(`  ${label}  ${violation.ruleId}: ${violation.path} — ${violation.detail}`);
	}

	lines.push("");
	if (errors.length === 0) {
		lines.push(`All env authority checks passed with ${warnings.length} warning(s).`);
	} else if (warnings.length > 0) {
		lines.push(
			`${errors.length} env authority violation(s) and ${warnings.length} warning(s) found.`,
		);
	} else {
		lines.push(`${errors.length} env authority violation(s) found.`);
	}
	return lines.join("\n");
}

function printHelp(): void {
	console.log(`
Env authority - Consumer env/secret inventory conformance

Usage:
  underlay-env-authority [path]
  underlay-env-authority --live [--consumer <name>] [path]
  underlay-env-authority migrate [--write [--force]] [path]

Options:
  --live                 Check required keys are present in process env (names only)
  --consumer <name>      Filter --live checks to keys for one consumer
  --write                With "migrate", write config/env.toml instead of stdout
  --force                With "migrate --write", overwrite an existing config/env.toml
  --help, -h             Show this help message

The path defaults to the current working directory.

Static checks never read .env files or secret values.
Live checks test presence in process.env and print key names only.
`);
}

export function runEnvAuthorityCli(argv: string[] = process.argv): void {
	(async () => {
		const args = argv.slice(2);
		let subcommand: "check" | "migrate" = "check";
		let live = false;
		let consumer: string | undefined;
		let write = false;
		let force = false;
		let rootArg: string | undefined;

		for (let i = 0; i < args.length; i++) {
			const arg = args[i];
			if (arg === undefined) continue;

			if (arg === "--help" || arg === "-h") {
				printHelp();
				process.exit(0);
			}

			if (arg === "migrate" && i === 0) {
				subcommand = "migrate";
				continue;
			}

			if (arg === "--live") {
				live = true;
				continue;
			}

			if (arg === "--write") {
				write = true;
				continue;
			}

			if (arg === "--force") {
				force = true;
				continue;
			}

			if (arg === "--consumer") {
				const next = args[i + 1];
				if (!next || next.startsWith("-")) {
					throw new Error("--consumer requires a consumer name. Run with --help for usage.");
				}
				consumer = next;
				i++;
				continue;
			}

			if (arg.startsWith("--consumer=")) {
				consumer = arg.slice("--consumer=".length);
				continue;
			}

			if (arg.startsWith("-")) {
				throw new Error(`Unknown option: ${arg}. Run with --help for usage.`);
			}

			rootArg = arg;
		}

		const root = path.resolve(rootArg ?? process.cwd());

		if (subcommand === "migrate") {
			if (write) {
				await writeMigratedEnvAuthority(root, { force });
				console.log(`Wrote ${ENV_TOML_RELATIVE}`);
			} else {
				const drafted = await migrateEnvAuthority(root);
				process.stdout.write(drafted);
			}
			return;
		}

		const violations = live
			? await checkLiveEnvAuthority(root, { consumer })
			: await checkEnvAuthority(root);
		console.log(formatEnvAuthorityReport(root, violations));

		if (violations.some((v) => v.severity === "error")) {
			process.exit(1);
		}
	})().catch((error: unknown) => {
		console.error(error instanceof Error ? error.message : String(error));
		process.exit(1);
	});
}

if (isCliEntrypoint(import.meta.url)) {
	runEnvAuthorityCli();
}
