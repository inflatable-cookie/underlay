#!/usr/bin/env bun

import { parseArgs } from "node:util";
import { runClientGenerator } from "../src/tools/client-gen/index.js";

const usage = "Usage: underlay-generate-client --config <file> [--check]";

try {
	const { values } = parseArgs({
		options: {
			config: { type: "string" },
			check: { type: "boolean" },
			help: { type: "boolean", short: "h" },
		},
	});
	if (values.help) {
		console.log(usage);
	} else {
		if (!values.config) throw new Error(usage);
		const { changed, stale } = await runClientGenerator(values.config, { check: values.check });
		if (values.check && (changed.length || stale.length)) {
			for (const file of changed) console.error(`Missing or changed: ${file}`);
			for (const file of stale) console.error(`Stale: ${file}`);
			process.exitCode = 1;
		}
	}
} catch (error) {
	console.error(error instanceof Error ? error.message : String(error));
	process.exitCode = 1;
}
