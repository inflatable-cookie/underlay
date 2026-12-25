import type { MediaTypeObject, OpenAPI3, ReferenceObject, SchemaObject } from "openapi-typescript";
import type { ResponseEnvelope } from "./config.js";

export type Schema = SchemaObject | ReferenceObject;

export function readDocument(value: unknown): OpenAPI3 {
	const document = value as OpenAPI3 | undefined;
	if (typeof document?.openapi !== "string" || !/^3\.[01]\.\d+$/.test(document.openapi)) {
		throw new Error("Expected an OpenAPI 3.0 or 3.1 document.");
	}
	return document;
}

export function resolveReference<T extends object>(
	document: OpenAPI3,
	value: T | ReferenceObject,
	context: string,
): { value: T; names: string[] } {
	const seen = new Set<string>();
	const names: string[] = [];
	while (value && typeof value === "object" && "$ref" in value) {
		const ref = value.$ref;
		if (typeof ref !== "string" || !ref.startsWith("#/") || seen.has(ref)) {
			throw new Error(`${context}: expected a resolvable local OpenAPI reference, got ${ref}.`);
		}
		seen.add(ref);
		const parts = decodeURIComponent(ref.slice(2))
			.split("/")
			.map((part) => part.replace(/~1/g, "/").replace(/~0/g, "~"));
		let target: unknown = document;
		for (const part of parts) {
			target =
				target && typeof target === "object" && Object.hasOwn(target, part)
					? (target as Record<string, unknown>)[part]
					: undefined;
		}
		if (target === null || (typeof target !== "object" && typeof target !== "boolean")) {
			throw new Error(`${context}: unresolved reference ${ref}.`);
		}
		names.push(parts.at(-1)!);
		value = target as T | ReferenceObject;
	}
	return { value: value as T, names };
}

export function jsonContent<T>(content: Record<string, T>): [string, T] | undefined {
	if (Object.hasOwn(content, "application/json"))
		return ["application/json", content["application/json"]];
	const matches = Object.keys(content)
		.filter((mime) => /^application\/[\w.+-]+\+json$/.test(mime))
		.sort();
	if (matches.length > 1)
		throw new Error("Multiple vendor JSON media types require an application/json declaration.");
	const mime = matches[0];
	return mime === undefined ? undefined : [mime, content[mime]];
}

export function requestSchema(
	document: OpenAPI3,
	media: MediaTypeObject | ReferenceObject,
	context: string,
): Schema {
	return (
		resolveReference<MediaTypeObject>(document, media, context).value.schema ?? ({} as SchemaObject)
	);
}

function objectProperty(
	document: OpenAPI3,
	schema: Schema,
	name: string,
	context: string,
	seen = new Set<Schema>(),
): { schemas: Schema[]; required: boolean } {
	if (seen.has(schema)) return { schemas: [], required: false };
	seen.add(schema);
	const { value } = resolveReference<SchemaObject>(document, schema, context);
	if (!value || typeof value !== "object") return { schemas: [], required: false };
	const own =
		"properties" in value && value.properties && Object.hasOwn(value.properties, name)
			? value.properties[name]
			: undefined;
	const inherited =
		value.allOf?.map((part) => objectProperty(document, part, name, context, seen)) ?? [];
	return {
		schemas: [...(own === undefined ? [] : [own]), ...inherited.flatMap((part) => part.schemas)],
		required: Boolean(value.required?.includes(name) || inherited.some((part) => part.required)),
	};
}

function inferEnvelope(document: OpenAPI3, schema: Schema, context: string): ResponseEnvelope {
	const { names } = resolveReference<SchemaObject>(document, schema, context);
	if (
		names.some((name) => /^(?:PageList|PagedListResponse)(?:$|[_<]|[A-Z])/.test(name)) ||
		["has_more", "total", "page", "limit"].some(
			(name) => objectProperty(document, schema, name, context).schemas.length > 0,
		)
	)
		return "page";
	if (names.some((name) => /^(?:Api)?ListResponse(?:$|[_<]|[A-Z])/.test(name))) return "list";
	if (names.some((name) => /^(?:Api)?SingleResponse(?:$|[_<]|[A-Z])/.test(name))) return "single";
	return "raw";
}

export function responseEnvelope(
	document: OpenAPI3,
	schema: Schema,
	override: ResponseEnvelope | undefined,
	context: string,
): { unwrap: boolean; payloads: Schema[] } {
	const envelope = override ?? inferEnvelope(document, schema, context);
	if (envelope === "raw") return { unwrap: false, payloads: [schema] };

	const data = objectProperty(document, schema, "data", context);
	const unwrap = envelope === "single" || envelope === "list";
	if (unwrap && (!data.schemas.length || !data.required)) {
		throw new Error(
			`${context}: a single/list response envelope must declare a required data field.`,
		);
	}
	return { unwrap, payloads: data.schemas.length ? data.schemas : [schema] };
}

export function isUntypedResponse(
	document: OpenAPI3,
	schema: Schema,
	context: string,
	seen = new Set<Schema>(),
): boolean {
	const { value } = resolveReference<SchemaObject>(document, schema, context);
	if (typeof value === "boolean") return value;
	if (!value) return true;
	if (seen.has(value)) return false;
	const ancestors = new Set([...seen, value]);
	const untyped = (child: Schema) => isUntypedResponse(document, child, context, ancestors);
	const alternatives = [...(value.oneOf ?? []), ...(value.anyOf ?? [])];
	if (alternatives.length) return alternatives.some(untyped);
	if (value.allOf?.length) return value.allOf.every(untyped);
	if ("items" in value && value.items) {
		return Array.isArray(value.items) ? value.items.some(untyped) : untyped(value.items);
	}
	if (value.const !== undefined || value.enum?.length) return false;
	const types = [value.type].flat().filter((type) => type !== "null");
	if (types.length && types.every((type) => type && type !== "object" && type !== "array"))
		return false;
	if ("prefixItems" in value && value.prefixItems?.length) return value.prefixItems.some(untyped);
	return (
		!("properties" in value && Object.keys(value.properties ?? {}).length) &&
		!(
			"additionalProperties" in value &&
			(value.additionalProperties === false ||
				(typeof value.additionalProperties === "object" &&
					!untyped(value.additionalProperties as Schema)))
		) &&
		!(
			"patternProperties" in value &&
			Object.values(value.patternProperties ?? {}).some((part) => !untyped(part))
		) &&
		value.type !== "null"
	);
}
