import type {
	OpenAPI3,
	OperationObject,
	ParameterObject,
	PathItemObject,
	RequestBodyObject,
	ResponseObject,
	ReferenceObject,
} from "openapi-typescript";
import type { OperationDescriptor } from "../../client/transport.js";
import {
	defaultTransportManagedHeaders,
	entry,
	type GenerationOptions,
	type OperationFilter,
} from "./config.js";
import {
	isUntypedResponse,
	jsonContent,
	requestSchema,
	resolveReference,
	responseEnvelope,
	type Schema,
} from "./openapi.js";

const methods = ["get", "put", "post", "delete", "patch", "head", "options", "trace"] as const;

type InputGroup = "path" | "query" | "header";
type Parameter = Pick<ParameterObject, "name" | "style" | "explode"> & {
	in: InputGroup;
	schema: Schema;
	required: boolean;
};

export interface Command {
	id: string;
	name: string;
	domain: string;
	domainName: string;
	descriptor: OperationDescriptor;
	input: Schema;
	parameters: Parameter[];
	bodyMedia?: string;
	responses: Schema[];
	unwrap: boolean;
}

function identifierParts(value: string): string[] {
	return value.match(/[a-zA-Z0-9]+/g) ?? [];
}

export function pascalCase(value: string): string {
	return identifierParts(value)
		.map((part) => part[0].toUpperCase() + part.slice(1))
		.join("");
}

function matches(filter: OperationFilter, path: string, operation: OperationObject): boolean {
	return Boolean(
		filter.tags?.some((tag) => operation.tags?.includes(tag)) ||
		filter.pathPrefixes?.some((prefix) => path.startsWith(prefix)) ||
		(operation.operationId && filter.operationIds?.includes(operation.operationId)),
	);
}

function objectSchema(properties: Iterable<[string, Schema, boolean]>): Schema {
	const entries = [...properties];
	// An empty input accepts an empty object only.
	if (!entries.length) return { type: "object", "x-underlay-empty-input": true };
	return {
		type: "object",
		properties: Object.fromEntries(entries.map(([name, schema]) => [name, schema])),
		required: entries.filter(([, , required]) => required).map(([name]) => name),
	};
}

function parameters(
	document: OpenAPI3,
	references: (ParameterObject | ReferenceObject)[],
	context: string,
	transportManaged: ReadonlySet<string>,
): Parameter[] {
	const byKey = new Map<string, ParameterObject>();
	for (const ref of references) {
		const parameter = resolveReference<ParameterObject>(document, ref, context).value;
		const name = parameter.in === "header" ? parameter.name.toLowerCase() : parameter.name;
		byKey.set(`${parameter.in}:${name}`, parameter);
	}
	return [...byKey.keys()].sort().flatMap((key): Parameter[] => {
		const parameter = byKey.get(key)!;
		const {
			in: location,
			name,
			schema,
			required = false,
			style,
			explode,
			allowReserved,
		} = parameter;
		// OpenAPI ignores these header parameters and controls cookies through security.
		if (location === "header" && /^(accept|content-type|authorization)$/i.test(name)) return [];
		// The transport sets these, so they stay out of the generated input.
		if (location === "header" && transportManaged.has(name.toLowerCase())) return [];
		if (location === "cookie" && !required) return [];
		const supported =
			location === "query"
				? style === undefined || style === "form" || (style === "deepObject" && explode === true)
				: (location === "header" || location === "path") &&
					(style === undefined || style === "simple");
		if (!supported || allowReserved || !schema || parameter.content) {
			throw new Error(`${context}: unsupported ${location} parameter ${name}.`);
		}
		return [
			{
				in: location as InputGroup,
				name,
				schema,
				required: required || location === "path",
				style,
				explode,
			},
		];
	});
}

function successResponses(
	document: OpenAPI3,
	operation: OperationObject,
	config: GenerationOptions,
	id: string,
	context: string,
): Pick<Command, "responses" | "unwrap"> {
	const responses: Schema[] = [];
	const modes = new Set<boolean>();
	let hasEmptySuccess = false;
	const override = entry(config.envelopes, id);
	if (override !== undefined && !["single", "list", "page", "raw"].includes(override)) {
		throw new Error(`${context}: invalid response envelope ${override}.`);
	}
	const entries = Object.entries(operation.responses ?? {}).sort(([a], [b]) =>
		a < b ? -1 : a === b ? 0 : 1,
	);
	for (const [status, ref] of entries) {
		const response = resolveReference<ResponseObject>(document, ref, context).value;
		const success = /^(?:2\d\d|2XX)$/.test(status);
		if (status === "204" || (success && !Object.keys(response.content ?? {}).length)) {
			hasEmptySuccess = true;
			continue;
		}
		const location = `${context}, response ${status}`;
		const media = jsonContent(response.content ?? {});
		if (!media) {
			if (!success) continue;
			throw new Error(`${location}: expected a JSON success response.`);
		}
		const schema = requestSchema(document, media[1], location);
		const { unwrap, payloads } = responseEnvelope(
			document,
			schema,
			success ? override : "raw",
			location,
		);
		if (
			!config.allowUntyped?.includes(id) &&
			payloads.every((payload) => isUntypedResponse(document, payload, location))
		) {
			throw new Error(
				`Contract 032: ${location} uses an anonymous Object response schema. Declare a typed response or add ${JSON.stringify(id)} to allowUntyped.`,
			);
		}
		if (success) {
			responses.push(schema);
			modes.add(unwrap);
		}
	}
	if (modes.size > 1 || (hasEmptySuccess && responses.length)) {
		throw new Error(
			`${context}: success responses must share one envelope mode and either all declare a body or all omit it.`,
		);
	}
	if (!responses.length && !hasEmptySuccess)
		throw new Error(`${context}: declare a 2xx success response.`);
	return { responses, unwrap: modes.has(true) };
}

export function collectCommands(document: OpenAPI3, config: GenerationOptions): Command[] {
	const commands: Command[] = [];
	const ids = new Set<string>();
	const domainNames = new Map<string, string>();
	const names = new Set<string>();
	const managed = config.transportManagedHeaders ?? defaultTransportManagedHeaders;
	if (!Array.isArray(managed) || managed.some((name) => typeof name !== "string")) {
		throw new Error("transportManagedHeaders must be an array of header names.");
	}
	const transportManaged = new Set(managed.map((name) => name.toLowerCase()));
	for (const path of Object.keys(document.paths ?? {}).sort()) {
		const item = resolveReference<PathItemObject>(document, document.paths![path], path).value;
		for (const method of methods) {
			const ref = item[method];
			if (!ref) continue;
			const operation = resolveReference<OperationObject>(document, ref, `${method} ${path}`).value;
			if (
				(config.include && !matches(config.include, path, operation)) ||
				(config.exclude && matches(config.exclude, path, operation))
			)
				continue;
			const id = operation.operationId;
			const context = `${method.toUpperCase()} ${path}${id ? ` (${id})` : ""}`;
			if (!id) throw new Error(`${context}: declare an operationId.`);
			if (ids.has(id)) throw new Error(`${context}: duplicate operationId.`);
			ids.add(id);
			if (method === "head" || method === "options" || method === "trace") {
				throw new Error(`${context}: method is unsupported by client/transport.`);
			}
			if (!path.startsWith("/") || /^\/\//.test(path) || /[\\?#]/.test(path)) {
				throw new Error(`${context}: expected a same-origin OpenAPI path.`);
			}

			const rename = entry(config.renames, id);
			const name = rename?.name ?? id;
			const domain = rename?.domain ?? operation.tags?.[0] ?? "default";
			const domainName = pascalCase(domain);
			const filename = identifierParts(domain).join("-").toLowerCase();
			if (!name || !domainName)
				throw new Error(`${context}: choose a nonempty command and domain name.`);
			const knownDomain = domainNames.get(filename);
			if (knownDomain !== undefined && knownDomain !== domain) {
				throw new Error(`${context}: domain ${domain} collides with ${knownDomain}.`);
			}
			domainNames.set(filename, domain);
			const commandKey = JSON.stringify([filename, name]);
			if (names.has(commandKey))
				throw new Error(`${context}: duplicate command ${name} in ${domain}.`);
			names.add(commandKey);

			const params = parameters(
				document,
				[...(item.parameters ?? []), ...(operation.parameters ?? [])],
				context,
				transportManaged,
			);
			const placeholders = new Set([...path.matchAll(/\{([^{}]+)\}/g)].map((match) => match[1]));
			const pathNames = params.filter((param) => param.in === "path").map((param) => param.name);
			if (
				placeholders.size !== pathNames.length ||
				pathNames.some((part) => !placeholders.has(part))
			) {
				throw new Error(`${context}: path parameters must match the placeholders in the path.`);
			}
			const input: [string, Schema, boolean][] = [];
			for (const group of ["path", "query", "header"] as const) {
				const members = params.filter((param) => param.in === group);
				if (!members.length) continue;
				input.push([
					group === "header" ? "headers" : group,
					objectSchema(members.map((param) => [param.name, param.schema, param.required])),
					members.some((param) => param.required),
				]);
			}
			let bodyMedia: string | undefined;
			if (operation.requestBody) {
				const body = resolveReference<RequestBodyObject>(
					document,
					operation.requestBody,
					context,
				).value;
				const media = jsonContent(body.content ?? {});
				if (!media || method === "get")
					throw new Error(`${context}: expected a JSON request body on a mutation.`);
				bodyMedia = media[0];
				input.push(["body", requestSchema(document, media[1], context), body.required === true]);
			}

			const security = operation.security ?? document.security ?? [];
			const authenticated = security.some((requirement) => Object.keys(requirement).length > 0);
			const anonymous =
				!authenticated || security.some((requirement) => Object.keys(requirement).length === 0);
			const auth = !authenticated ? "none" : anonymous ? "optional" : "required";
			const descriptor: OperationDescriptor = {
				method: method.toUpperCase() as OperationDescriptor["method"],
				path,
				auth,
				credentials: auth === "none" ? "omit" : entry(config.credentials, id),
				csrf: entry(config.csrf, id),
				cache: entry(config.cache, id),
				invalidatesTags: entry(config.invalidates, id),
			};
			commands.push({
				id,
				name,
				domain: filename,
				domainName,
				descriptor,
				parameters: params,
				input: objectSchema(input),
				bodyMedia,
				...successResponses(document, operation, config, id, context),
			});
		}
	}
	return commands;
}
