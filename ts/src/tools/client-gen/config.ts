import type { OperationDescriptor } from "../../client/transport.js";

export interface OperationFilter {
	tags?: readonly string[];
	pathPrefixes?: readonly string[];
	operationIds?: readonly string[];
}

export type ResponseEnvelope = "single" | "list" | "page" | "raw";

export interface ClientGeneratorConfig {
	input: string;
	outputDir: string;
	include?: OperationFilter;
	exclude?: OperationFilter;
	/** Per-operation override of the response envelope convention. */
	envelopes?: Record<string, ResponseEnvelope>;
	credentials?: Record<string, RequestCredentials>;
	csrf?: Record<string, NonNullable<OperationDescriptor["csrf"]>>;
	cache?: Record<string, NonNullable<OperationDescriptor["cache"]>>;
	invalidates?: Record<string, readonly string[]>;
	renames?: Record<string, { name?: string; domain?: string }>;
	/** Operation IDs temporarily allowed to use anonymous response schemas. */
	allowUntyped?: readonly string[];
	/** Replacement OpenAPI schemas keyed by their exact components.schemas name. */
	schemaOverrides?: Record<string, Readonly<Record<string, unknown>> | boolean>;
}

export type GenerationOptions = Omit<ClientGeneratorConfig, "input" | "outputDir">;

export function entry<T>(
	record: Readonly<Record<string, T>> | undefined,
	key: string,
): T | undefined {
	return record && Object.hasOwn(record, key) ? record[key] : undefined;
}
