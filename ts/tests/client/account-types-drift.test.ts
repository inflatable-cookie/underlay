import { readFileSync } from "node:fs";
import path from "node:path";
import { expect, it } from "vitest";

const read = (file: string) =>
	readFileSync(path.join(import.meta.dirname, "../../..", file), "utf8");

/** What only body mode has, and the app's own fields. */
const NOT_OURS = ["refresh_token", "cookie", "fields"];

/** `Type.field` for each field, with `?` after one that can be left out. */
function rustFields(source: string): string[] {
	return source.split("\n#[derive(").flatMap((item) => {
		const name = item.match(/^pub struct (\w+)/m)?.[1];
		const isRequest = item.startsWith("Deserialize");
		return Array.from(item.matchAll(/((?:^ {4}(?:#|\/).*\n)*)^ {4}pub (\w+): (.*),$/gm))
			.filter(([, , field]) => !NOT_OURS.includes(field))
			.map(([, attributes, field, type]) => {
				const canBeLeftOut = isRequest
					? type.startsWith("Option<") || attributes.includes("serde(default)")
					: attributes.includes("skip_serializing_if");
				return `${name}.${field}${canBeLeftOut ? "?" : ""}`;
			});
	});
}

function typescriptFields(source: string): string[] {
	return source.split("\nexport ").flatMap((item) => {
		const name = item.match(/^interface (\w+)/)?.[1];
		if (name === undefined) return [];
		return Array.from(item.matchAll(/^\t(\w+\??):/gm), ([, field]) => `${name}.${field}`);
	});
}

it("has the fields that the shared account handlers have", () => {
	const theirs = rustFields(read("rust/crates/underlay-auth/src/accounts/http/types.rs"));
	const ours = typescriptFields(read("ts/src/client/account-types.ts"));
	expect(theirs.length).toBeGreaterThan(100);
	// The client fetches it and keeps it to itself.
	expect(ours.sort()).toEqual(theirs.filter((field) => field !== "CsrfToken.csrf_token").sort());
});
