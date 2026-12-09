import path from "node:path";
import { checkWorkspaceShape } from "./check.js";
import { checkInstalledContracts } from "./contracts.js";
import { formatWorkspaceShapeReport } from "./report.js";

export function runWorkspaceShapeCli(argv: string[] = process.argv): void {
	(async () => {
		const args = argv.slice(2);
		let rootArg: string | undefined;
		let manifest: string | undefined;
		let checkContracts = false;

		while (args.length > 0) {
			const arg = args.shift();
			if (arg === undefined) break;
			if (arg === "--help" || arg === "-h") {
				console.log(`
Workspace shape - Consumer Bun workspace topology conformance

Usage:
  underlay-workspace-shape [path]
  bun underlay/ts/bin/underlay-workspace-shape.ts [path]

Options:
  --check-contracts        Check installed Rust and TypeScript contracts
  --manifest-path <file>   Choose the Cargo manifest for --check-contracts
  --help, -h               Show this help message

The path defaults to the current working directory.
`);
				process.exit(0);
			}

			if (arg === "--check-contracts") {
				checkContracts = true;
				continue;
			}
			if (arg === "--manifest-path") {
				manifest = args.shift();
				if (!manifest || manifest.startsWith("-"))
					throw new Error("--manifest-path requires a file.");
				continue;
			}

			if (arg.startsWith("-")) {
				throw new Error(`Unknown option: ${arg}. Run with --help for usage.`);
			}

			rootArg = arg;
		}

		const root = path.resolve(rootArg ?? process.cwd());
		if (checkContracts) {
			console.log(checkInstalledContracts(root, manifest).join("\n"));
			return;
		}
		if (manifest !== undefined) throw new Error("--manifest-path requires --check-contracts.");
		const violations = await checkWorkspaceShape(root);
		console.log(formatWorkspaceShapeReport(root, violations));

		if (violations.length > 0) {
			process.exit(1);
		}
	})().catch((error: unknown) => {
		console.error(error instanceof Error ? error.message : String(error));
		process.exit(1);
	});
}
