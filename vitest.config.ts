import { defineConfig } from "vitest/config";
import { resolve } from "path";

export default defineConfig({
	test: {
		globals: true,
		environment: "node",
		include: ["ts/tests/**/*.test.ts"],
		exclude: ["node_modules", "dist", "ts/tests/**/*.component.test.ts", "ts/tests/fixtures/**"],
		coverage: {
			provider: "v8",
			reporter: ["text", "json", "html"],
			include: ["ts/src/**/*.ts", "ts/config/**/*.ts", "ts/bin/**/*.ts"],
			exclude: [
				"ts/src/**/*.d.ts",
				"ts/src/**/index.ts", // Barrel exports
			],
			thresholds: {
				statements: 65,
				branches: 59,
				functions: 70,
				lines: 68,
				"ts/src/{!(tools)/**/*.ts,*.ts}": {
					statements: 65,
					branches: 68,
					functions: 67,
					lines: 65,
				},
			},
		},
	},
	resolve: {
		alias: {
			"@inflatable-cookie/underlay/nightfire/media": resolve(
				import.meta.dirname,
				"./ts/src/nightfire/media/context.ts",
			),
			"@inflatable-cookie/underlay/client": resolve(import.meta.dirname, "./ts/src/client"),
			"@inflatable-cookie/underlay/patterns": resolve(import.meta.dirname, "./ts/src/patterns"),
			"$app/navigation": resolve(
				import.meta.dirname,
				"./ts/tests/setup/sveltekit-navigation.mock.ts",
			),
			"$app/state": resolve(import.meta.dirname, "./ts/tests/setup/sveltekit-state.mock.ts"),
			"$app/env": resolve(import.meta.dirname, "./ts/tests/setup/sveltekit-environment.mock.ts"),
		},
	},
});
