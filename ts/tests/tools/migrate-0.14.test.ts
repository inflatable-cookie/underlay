import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { parse } from "smol-toml";
import { afterEach, describe, expect, it } from "vitest";
import { rewriteRust } from "../../src/tools/migrate-0.14/rust.js";

const bin = fileURLToPath(new URL("../../bin/underlay-migrate-0.14.ts", import.meta.url));
const directories: string[] = [];
const git = "ssh://git@github.com/inflatable-cookie/underlay.git";

function fixture(files: Record<string, string>) {
	const root = mkdtempSync(join(tmpdir(), "underlay-migrate-"));
	directories.push(root);
	for (const [name, contents] of Object.entries(files)) {
		const file = join(root, name);
		mkdirSync(dirname(file), { recursive: true });
		writeFileSync(file, contents);
	}
	return root;
}

const run = (root: string, ...args: string[]) =>
	spawnSync("bun", [bin, ...args, root], { encoding: "utf8" });
const read = (root: string, name: string) => readFileSync(join(root, name), "utf8");

afterEach(() => {
	for (const dir of directories.splice(0)) rmSync(dir, { recursive: true, force: true });
});

describe("underlay-migrate-0.14", () => {
	it("rewrites nested use trees, split exports, absolute paths and macro roots", () => {
		const source = `pub(crate) use {
    underlay_query::{filter::{FilterOperator as Op, self}, field_mapping},
    underlay_observability::{RequestId, init_tracing, trace_layer as layer},
    underlay_validation::{Validate, ValidatedJson},
    crate::other,
};
extern crate underlay_audit as audit;
use underlay_jobs_postgres::{self as pg, tasks::Job};
use underlay_auth_session /* keep this */ ::{SessionRepository, Session};
#[derive(underlay_validation::Validate)]
struct Input;
fn f() {
    ::underlay_query::field_mapping!();
    underlay_soft_delete::impl_restore_single!();
    let _ = underlay_jobs_postgres::tasks::enqueue;
    return ::underlay_audit::AuditEvent::new();
    let _ = local::underlay_query::f;
    let _ = r###"underlay_query::X "y" "###;
    let _ = b"underlay_query::X";
    // underlay_query::X
    /* outer /* underlay_query::X */ underlay_query::X */
}
`;
		const result = rewriteRust(source);
		expect(result.diagnostics).toEqual([]);
		expect(result.text).toContain("underlay_core::query::filter::FilterOperator as Op");
		expect(result.text).toContain("underlay_core::query::filter, underlay_core::field_mapping");
		expect(result.text).toContain(
			"underlay_http::observability::RequestId, underlay_core::telemetry::init_tracing",
		);
		expect(result.text).toContain("underlay_http::observability::trace_layer as layer");
		expect(result.text).toContain(
			"underlay_core::validation::Validate, underlay_http::validation::ValidatedJson",
		);
		expect(result.text).toContain("use underlay_db::audit as audit;");
		expect(result.text).toContain(
			"underlay_jobs::postgres as pg, underlay_jobs::postgres::tasks::Job",
		);
		expect(result.text).toContain("underlay_auth::session /* keep this */ ::{");
		expect(result.text).toContain("#[derive(underlay_core::validation::Validate)]");
		expect(result.text).toContain("::underlay_core::field_mapping!();");
		expect(result.text).toContain("underlay_db::impl_restore_single!();");
		expect(result.text).toContain("underlay_jobs::postgres::tasks::enqueue");
		expect(result.text).toContain("return ::underlay_db::audit::AuditEvent::new();");
		expect(result.text.slice(result.text.indexOf("    let _ = local::"))).toBe(
			source.slice(source.indexOf("    let _ = local::")),
		);
	});

	it("merges inherited dependencies per member and preserves old default behavior", () => {
		const root = fixture({
			"Cargo.toml": `[workspace]
members = ["api", "domain"]
[workspace.dependencies]
underlay-validation = { git = "${git}", tag = "v0.13.1", features = ["validator-compat"] }
underlay-core = { git = "${git}", tag = "v0.13.1", features = ["client"] }
underlay-metrics = { git = "${git}", tag = "v0.13.1", default-features = false }
[workspace.metadata]
comment = """a
[dependencies]
underlay-stays = "untouched"
"""
`,
			"api/Cargo.toml": `[package]
name = "api"
[dependencies]
underlay-core = { workspace = true, features = ["telemetry"] } # existing
underlay-validation.workspace = true
underlay-metrics = { workspace = true }
`,
			"api/src/lib.rs": `use underlay_validation::{Validate, ValidatedJson};
use underlay_metrics::Metrics;
`,
			"domain/Cargo.toml": `[package]
name = "domain"
[dependencies.underlay-validation]
workspace = true
features = ["nightfire"]
`,
			"domain/src/lib.rs": "use underlay_validation::ValidationError;\n",
			"package.json": JSON.stringify({
				dependencies: {
					"@inflatable-cookie/underlay": "github:inflatable-cookie/underlay#v0.13.1",
					"@inflatable-cookie/underlay-config": "github:inflatable-cookie/underlay#config-v0.13.1",
					other: "github:inflatable-cookie/underlay#unrelated",
				},
			}),
		});

		const before = read(root, "Cargo.toml");
		const preview = run(root, "--dry-run");
		expect(preview.status, preview.stderr).toBe(0);
		expect(preview.stdout).toContain("--- a/Cargo.toml\n+++ b/Cargo.toml");
		expect(preview.stdout).toContain('tag = "rust-v0.14.0"');
		expect(preview.stdout).toContain("underlay#ts-v0.14.0");
		expect(preview.stdout).toContain("underlay#config-v0.14.0");
		expect(preview.stdout).toContain("Would change 6 files (2 Rust, 3 Cargo.toml, 1 package.json)");
		expect(read(root, "Cargo.toml")).toBe(before);
		expect(run(root, "--check").status).toBe(1);

		const opts = [
			"--rust-tag",
			"rust-release",
			"--ts-tag",
			"ts-release",
			"--config-tag",
			"cfg-release",
		];
		const applied = run(root, ...opts);
		expect(applied.status, applied.stderr).toBe(0);
		expect(read(root, "Cargo.toml")).toContain('underlay-stays = "untouched"');
		expect(parse(read(root, "Cargo.toml"))).toMatchObject({
			workspace: {
				dependencies: {
					"underlay-core": { git, tag: "rust-release", features: ["client"] },
					"underlay-http": { git, tag: "rust-release" },
				},
			},
		});
		expect(parse(read(root, "api/Cargo.toml")).dependencies).toEqual({
			"underlay-core": {
				workspace: true,
				features: ["telemetry", "validation", "derive", "validation-validator"],
			},
			"underlay-http": { workspace: true, features: ["validation", "metrics"] },
		});
		expect(read(root, "api/Cargo.toml")).toContain("# existing");
		expect(parse(read(root, "domain/Cargo.toml")).dependencies).toEqual({
			"underlay-core": {
				workspace: true,
				features: ["validation", "derive", "validation-validator", "validation-nightfire"],
			},
		});
		expect(read(root, "package.json")).toContain("underlay#ts-release");
		expect(read(root, "package.json")).toContain("underlay#cfg-release");
		expect(read(root, "package.json")).toContain("underlay#unrelated");
		expect(run(root, "--check", ...opts).status).toBe(0);
	});

	it("preserves the target and default features of direct dependencies", () => {
		const root = fixture({
			"Cargo.toml": `[package]
name = "consumer"
[target.'cfg(unix)'.dependencies]
underlay-metrics = { git = "${git}", rev = "old" }
[target.'cfg(windows)'.dependencies]
underlay-metrics = { git = "${git}", branch = "old", default-features = false }
`,
			"src/lib.rs": "use underlay_metrics::Metrics;\n",
		});
		const result = run(root);
		expect(result.status, result.stderr).toBe(0);
		expect(parse(read(root, "Cargo.toml")).target).toEqual({
			"cfg(unix)": {
				dependencies: {
					"underlay-http": {
						git,
						tag: "rust-v0.14.0",
						features: ["metrics", "metrics-process"],
					},
				},
			},
			"cfg(windows)": {
				dependencies: {
					"underlay-http": {
						git,
						tag: "rust-v0.14.0",
						"default-features": false,
						features: ["metrics"],
					},
				},
			},
		});
	});

	it("keeps test-only adapter features out of the normal dependency", () => {
		const root = fixture({
			"Cargo.toml": `[package]
name = "consumer"
[dependencies]
underlay-blob = { git = "${git}", tag = "old", features = ["s3"] }
[dev-dependencies]
underlay-blob = { git = "${git}", tag = "old" }
`,
			"src/lib.rs": `use underlay_blob::S3Adapter;
#[cfg(test)]
mod tests {
    use underlay_blob::{LocalAdapter, LocalConfig};
}
`,
		});
		const result = run(root);
		expect(result.status, result.stderr).toBe(0);
		expect(parse(read(root, "Cargo.toml"))).toMatchObject({
			dependencies: { "underlay-storage": { features: ["blob", "s3"] } },
			"dev-dependencies": { "underlay-storage": { features: ["blob", "local"] } },
		});
	});

	it("reports unmappable split paths with a location before writing any file", () => {
		const cargo = `[package]
name = "consumer"
[dependencies]
underlay-observability = { git = "${git}", tag = "v0.13.1" }
`;
		const root = fixture({
			"Cargo.toml": cargo,
			"src/lib.rs": "use underlay_observability::{init_tracing, Unknown};\n",
		});
		const result = run(root);
		expect(result.status).toBe(2);
		expect(result.stderr).toContain(
			"src/lib.rs:1: Unmapped Rust path underlay_observability::Unknown",
		);
		expect(read(root, "Cargo.toml")).toBe(cargo);
		expect(read(root, "src/lib.rs")).toContain("underlay_observability::");
	});
});
