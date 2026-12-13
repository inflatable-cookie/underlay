import path from "node:path";
import { parseEnvToml } from "./schema.js";
import {
	ENV_AUTHORITY_RULE_IDS,
	ENV_TOML_RELATIVE,
	pushViolation,
	readTextFile,
	sortViolations,
	type EnvAuthorityViolation,
} from "./types.js";

const NON_DEPLOYED_ENVS = new Set(["local", "effigy", "test"]);

export interface LiveCheckOptions {
	consumer?: string;
	env?: NodeJS.ProcessEnv;
}

function isDeployedEnv(env: NodeJS.ProcessEnv): boolean {
	const raw = (env.ENVIRONMENT ?? env.ENVIRONMENT_NAME ?? "").trim().toLowerCase();
	if (!raw) return true;
	return !NON_DEPLOYED_ENVS.has(raw);
}

/**
 * Checks that all required keys in `config/env.toml` (filtered by `consumer`
 * when supplied) are present in the live process environment.
 * Reports key names only; never reads or echoes values.
 */
export async function checkLiveEnvAuthority(
	rootPath: string,
	options: LiveCheckOptions = {},
): Promise<EnvAuthorityViolation[]> {
	const root = path.resolve(rootPath);
	const env = options.env ?? process.env;
	const violations: EnvAuthorityViolation[] = [];

	const content = await readTextFile(path.join(root, ENV_TOML_RELATIVE));
	if (content === undefined) {
		pushViolation(
			violations,
			ENV_AUTHORITY_RULE_IDS.ENV_AUTHORITY_MISSING,
			ENV_TOML_RELATIVE,
			`${ENV_TOML_RELATIVE} is required for --live checks`,
		);
		return sortViolations(violations);
	}

	const parsed = parseEnvToml(content, violations);
	if (!parsed) {
		return sortViolations(violations);
	}

	const deployed = isDeployedEnv(env);
	const consumer = options.consumer?.trim() || undefined;

	for (const [keyName, decl] of parsed.keys) {
		if (decl.required !== "always" && !(decl.required === "deployed" && deployed)) {
			continue;
		}
		if (consumer && !decl.consumers.includes(consumer)) {
			continue;
		}

		const present =
			Boolean(env[keyName]?.trim()) || decl.aliases.some((alias) => Boolean(env[alias]?.trim()));
		if (!present) {
			const scope = consumer ? ` for consumer "${consumer}"` : "";
			pushViolation(
				violations,
				ENV_AUTHORITY_RULE_IDS.LIVE_REQUIRED_KEY_MISSING,
				ENV_TOML_RELATIVE,
				`required (${decl.required}) key ${keyName} is not set in process environment${scope}`,
			);
		}
	}

	return sortViolations(violations);
}
