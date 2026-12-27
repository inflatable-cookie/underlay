import type { OperationDescriptor } from "../../client/transport.js";

export interface OperationFilter {
	tags?: readonly string[];
	pathPrefixes?: readonly string[];
	operationIds?: readonly string[];
}

export type ResponseEnvelope = "single" | "list" | "page" | "raw";

/**
 * Headers `createApiTransport` sets itself (`X-Api-Version` from `apiVersion`,
 * `X-Request-Id`, `If-Match`, `If-None-Match` and `Idempotency-Key` from
 * `CallOptions`, `x-csrf-token` from the CSRF provider, `Authorization` from
 * session or `accessToken`). Generated inputs omit them by default.
 */
export const defaultTransportManagedHeaders: readonly string[] = [
	"X-Api-Version",
	"X-Request-Id",
	"If-Match",
	"If-None-Match",
	"Idempotency-Key",
	"x-csrf-token",
	"Authorization",
];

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
	/**
	 * Header parameter names (case-insensitive) left out of generated `input.headers`
	 * because the transport manages them. Replaces the default list
	 * ({@link defaultTransportManagedHeaders}); use `[]` to keep every declared header.
	 * `Authorization`, `Accept` and `Content-Type` are never generated regardless.
	 */
	transportManagedHeaders?: readonly string[];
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
