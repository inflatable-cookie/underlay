import { mkdir, readFile, readdir, unlink, writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { parse } from "yaml";
import { type ClientGeneratorConfig, type GenerationOptions } from "./config.js";
export { defaultTransportManagedHeaders } from "./config.js";
import { emitClient, generatedHeader } from "./emit.js";
import { readDocument, type Schema } from "./openapi.js";
import { collectCommands } from "./operations.js";

export type {
	ClientGeneratorConfig,
	GenerationOptions,
	OperationFilter,
	ResponseEnvelope,
} from "./config.js";

/** Generate a complete client in memory from a parsed OpenAPI document. */
export async function generateClient(
	document: unknown,
	options: GenerationOptions = {},
): Promise<ReadonlyMap<string, string>> {
	const original = readDocument(document);
	const schemas: Record<string, Schema> = { ...original.components?.schemas };
	for (const [name, replacement] of Object.entries(options.schemaOverrides ?? {})) {
		if (!Object.hasOwn(schemas, name)) throw new Error(`Unknown schema override: ${name}.`);
		Object.defineProperty(schemas, name, { value: replacement as Schema, enumerable: true });
	}
	const effective = {
		...original,
		components: { ...original.components, schemas },
	} as typeof original;
	return emitClient(effective, collectCommands(effective, options));
}

async function readIfPresent(path: string): Promise<string | undefined> {
	try {
		return await readFile(path, "utf8");
	} catch (error) {
		if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
	}
}

/** Apply a JSON/YAML config. In check mode return drift without creating files or directories. */
export async function runClientGenerator(
	configPath: string,
	{ check = false }: { check?: boolean } = {},
): Promise<{ changed: string[]; stale: string[] }> {
	const config = parse(await readFile(configPath, "utf8")) as ClientGeneratorConfig;
	if (
		typeof config?.input !== "string" ||
		!config.input ||
		typeof config.outputDir !== "string" ||
		!config.outputDir
	) {
		throw new Error("Client generator config requires input and outputDir paths.");
	}
	const base = dirname(resolve(configPath));
	const output = resolve(base, config.outputDir);
	const files = await generateClient(
		parse(await readFile(resolve(base, config.input), "utf8")),
		config,
	);
	const changed: string[] = [];
	const stale: string[] = [];
	const domainDir = resolve(output, "domains");
	const existing = await readdir(domainDir).catch((error: NodeJS.ErrnoException) => {
		if (error.code === "ENOENT") return [];
		throw error;
	});
	for (const name of existing.sort()) {
		const file = `domains/${name}`;
		if (!name.endsWith(".generated.ts") || files.has(file)) continue;
		const path = resolve(output, file);
		if ((await readIfPresent(path))?.startsWith(generatedHeader)) stale.push(file);
	}
	for (const [file, source] of files) {
		if ((await readIfPresent(resolve(output, file))) !== source) changed.push(file);
	}
	if (!check) {
		for (const file of changed) {
			const path = resolve(output, file);
			await mkdir(dirname(path), { recursive: true });
			await writeFile(path, files.get(file)!, "utf8");
		}
		for (const file of stale) await unlink(resolve(output, file));
	}
	return { changed, stale };
}
