import type { SessionCoordinator } from "./session.js";

/** Per-operation or per-call cache policy. An object or `true` opts in. */
export interface CachePolicy {
	/** Set `false` to disable caching for this operation or call. */
	enabled?: boolean;
	/** Override the default key, which is the operation path. */
	key?: string;
	/** Tags removed together by `invalidateTags` and successful mutation invalidation. */
	tags?: readonly string[];
	/** Fresh lifetime in milliseconds. Defaults to `defaultTtlMs` or zero. */
	ttlMs?: number;
	/** Extra window after `ttlMs` where stale data is served while revalidating. */
	staleWhileRevalidateMs?: number;
	/** Send a stored ETag as `If-None-Match`. Defaults to true. */
	revalidate?: boolean;
	/** Optional cache partition for callers that share an instance across API origins. */
	partition?: string;
}

export interface CacheResponse<T = unknown> {
	status: number;
	headers: Record<string, string>;
	body: T;
}

export interface CacheLoadContext {
	/** Stored validator to send as `If-None-Match`, when present. */
	ifNoneMatch?: string;
}

export interface ResponseCacheOptions {
	/** Injectable clock in epoch milliseconds. Defaults to `Date.now`. */
	now?: () => number;
	/** Session coordinator that scopes keys and clears on logout or replacement. */
	session?: SessionCoordinator<any> | null;
	/** Owner/scope generation callback; a change clears and re-keys the cache. */
	scope?: () => string | number | null | undefined;
	/** Default fresh lifetime when a policy omits `ttlMs`. */
	defaultTtlMs?: number;
	/** Default stale-while-revalidate window when a policy omits it. */
	defaultStaleWhileRevalidateMs?: number;
	/** Maximum stored entries. Defaults to 500. */
	maxEntries?: number;
}

export interface ResponseCache {
	/**
	 * Read through the cache. Concurrent loads for the same scoped key share one
	 * in-flight request, stored ETags revalidate with conditional GET, and
	 * `Cache-Control: no-store` responses are never stored or served.
	 */
	run<T>(
		key: string,
		loader: (context: CacheLoadContext) => Promise<CacheResponse<T>>,
		policy?: CachePolicy,
	): Promise<T>;
	invalidateKey(key: string): void;
	invalidatePrefix(prefix: string): void;
	invalidateTags(tags: string | readonly string[]): void;
	clear(): void;
	/** Bind or switch the session coordinator used for key scoping and auto-clear. */
	bindSession(session: SessionCoordinator<any> | null | undefined): void;
	/** Stop listening to a bound coordinator and clear stored entries. */
	dispose(): void;
}

interface StoredEntry {
	key: string;
	fullKey: string;
	partition: string;
	status: number;
	headers: Record<string, string>;
	body: unknown;
	etag?: string;
	tags: Set<string>;
	storedAt: number;
	expiresAt: number;
	staleUntil: number;
	mustRevalidate: boolean;
}

interface Flight {
	key: string;
	fullKey: string;
	partition: string;
	tags: Set<string>;
	promise: Promise<unknown>;
}

interface ResolvedPolicy {
	enabled: boolean;
	tags: string[];
	ttlMs: number;
	staleWhileRevalidateMs: number;
	revalidate: boolean;
	partition: string;
}

function duration(value: number | undefined, fallback: number): number {
	if (value === undefined) return fallback;
	if (!Number.isFinite(value)) return 0;
	return Math.max(0, value);
}

function headerValue(headers: Record<string, string>, name: string): string | undefined {
	const target = name.toLowerCase();
	for (const [key, value] of Object.entries(headers)) {
		if (key.toLowerCase() === target) return value;
	}
	return undefined;
}

function cacheDirectives(headers: Record<string, string>): Set<string> {
	const raw = headerValue(headers, "cache-control");
	if (!raw) return new Set();
	const directives = new Set<string>();
	for (const part of raw.split(",")) {
		const name = part.trim().split("=", 1)[0]?.trim().toLowerCase();
		if (name) directives.add(name);
	}
	return directives;
}

function hasNoStore(headers: Record<string, string>): boolean {
	return cacheDirectives(headers).has("no-store");
}

function hasNoCache(headers: Record<string, string>): boolean {
	return cacheDirectives(headers).has("no-cache");
}

function mergeHeaders(
	previous: Record<string, string>,
	next: Record<string, string>,
): Record<string, string> {
	const merged: Record<string, string> = { ...previous };
	for (const [key, value] of Object.entries(next)) {
		for (const existing of Object.keys(merged)) {
			if (existing.toLowerCase() === key.toLowerCase() && existing !== key) {
				delete merged[existing];
			}
		}
		merged[key] = value;
	}
	return merged;
}

function mergeTags(...sets: Array<Iterable<string> | undefined>): Set<string> {
	const tags = new Set<string>();
	for (const set of sets) {
		if (!set) continue;
		for (const tag of set) tags.add(tag);
	}
	return tags;
}

function fullKeyFor(scope: string, partition: string, key: string): string {
	return JSON.stringify([scope, partition, key]);
}

export function createResponseCache(options: ResponseCacheOptions = {}): ResponseCache {
	const now = options.now ?? (() => Date.now());
	const defaultTtlMs = duration(options.defaultTtlMs, 0);
	const defaultSwaMs = duration(options.defaultStaleWhileRevalidateMs, 0);
	const configuredMaxEntries = options.maxEntries ?? 500;
	const maxEntries =
		Number.isFinite(configuredMaxEntries) && configuredMaxEntries >= 1
			? Math.floor(configuredMaxEntries)
			: 500;

	const entries = new Map<string, StoredEntry>();
	const flights = new Map<string, Flight>();
	let epoch = 0;
	let boundSession: SessionCoordinator<any> | null = options.session ?? null;
	let unsubscribe: (() => void) | null = null;

	function sessionScope(): string {
		if (!boundSession) return "session:none";
		const state = boundSession.getState();
		const authenticated = state.accessToken !== null || state.refreshToken !== null ? "1" : "0";
		return `session:${boundSession.getSessionGeneration()}:${authenticated}:${state.sessionId ?? ""}`;
	}

	function computeScope(): string {
		const custom = options.scope ? options.scope() : undefined;
		return `${sessionScope()}|scope:${custom === null || custom === undefined ? "" : String(custom)}`;
	}

	let currentScope = computeScope();

	function clearState(): void {
		entries.clear();
		flights.clear();
		epoch += 1;
	}

	function syncScope(): void {
		const next = computeScope();
		if (next === currentScope) return;
		currentScope = next;
		clearState();
	}

	function detachSession(): void {
		unsubscribe?.();
		unsubscribe = null;
	}

	function bindSession(session: SessionCoordinator<any> | null | undefined): void {
		const next = session ?? null;
		if (next === boundSession && (next === null || unsubscribe !== null)) return;
		detachSession();
		const changed = next !== boundSession;
		boundSession = next;
		currentScope = computeScope();
		if (next) {
			unsubscribe = next.subscribe(() => {
				syncScope();
			});
		}
		if (changed) clearState();
	}

	if (boundSession) {
		const initialSession = boundSession;
		boundSession = null;
		bindSession(initialSession);
	}

	function setEntry(entry: StoredEntry): void {
		entries.delete(entry.fullKey);
		entries.set(entry.fullKey, entry);
		while (entries.size > maxEntries) {
			const oldest = entries.keys().next().value as string | undefined;
			if (oldest === undefined) break;
			entries.delete(oldest);
		}
	}

	function dropMatching(
		entryMatches: (entry: StoredEntry) => boolean,
		flightMatches: (flight: Flight) => boolean,
	): void {
		for (const [key, entry] of entries) {
			if (entryMatches(entry)) entries.delete(key);
		}
		for (const [key, flight] of flights) {
			if (flightMatches(flight)) flights.delete(key);
		}
		epoch += 1;
	}

	function resolvePolicy(policy: CachePolicy | undefined): ResolvedPolicy {
		return {
			enabled: policy?.enabled !== false,
			tags: [...(policy?.tags ?? [])],
			ttlMs: duration(policy?.ttlMs, defaultTtlMs),
			staleWhileRevalidateMs: duration(policy?.staleWhileRevalidateMs, defaultSwaMs),
			revalidate: policy?.revalidate !== false,
			partition: policy?.partition ?? "",
		};
	}

	async function loadOnce<T>(
		key: string,
		fullKey: string,
		settings: ResolvedPolicy,
		entry: StoredEntry | undefined,
		loader: (context: CacheLoadContext) => Promise<CacheResponse<T>>,
		startedEpoch: number,
	): Promise<T> {
		const context: CacheLoadContext = {};
		if (entry?.etag && settings.revalidate) context.ifNoneMatch = entry.etag;

		let cached = entry;
		let response = await loader(context);

		if (response.status === 304 && hasNoStore(response.headers)) {
			if (startedEpoch === epoch) entries.delete(fullKey);
			cached = undefined;
			response = await loader({});
		}

		if (response.status === 304) {
			if (!cached) return response.body;
			const freshTime = now();
			const headers = mergeHeaders(cached.headers, response.headers);
			const responseDirectives = cacheDirectives(response.headers);
			const mustRevalidate =
				responseDirectives.size > 0 ? responseDirectives.has("no-cache") : cached.mustRevalidate;
			if (startedEpoch === epoch) {
				const nextEtag = headerValue(headers, "etag");
				setEntry({
					...cached,
					headers,
					etag: nextEtag && nextEtag.trim() !== "" ? nextEtag : cached.etag,
					tags: mergeTags(cached.tags, settings.tags),
					storedAt: freshTime,
					expiresAt: freshTime + settings.ttlMs,
					staleUntil: freshTime + settings.ttlMs + settings.staleWhileRevalidateMs,
					mustRevalidate,
				});
			}
			return cached.body as T;
		}

		if (hasNoStore(response.headers)) {
			if (startedEpoch === epoch) entries.delete(fullKey);
			return response.body;
		}

		if (response.status >= 200 && response.status < 300) {
			const freshTime = now();
			if (startedEpoch === epoch) {
				const previous = entries.get(fullKey);
				const etag = headerValue(response.headers, "etag");
				setEntry({
					key,
					fullKey,
					partition: settings.partition,
					status: response.status,
					headers: response.headers,
					body: response.body,
					etag: etag && etag.trim() !== "" ? etag : undefined,
					tags: mergeTags(previous?.tags, settings.tags),
					storedAt: freshTime,
					expiresAt: freshTime + settings.ttlMs,
					staleUntil: freshTime + settings.ttlMs + settings.staleWhileRevalidateMs,
					mustRevalidate: hasNoCache(response.headers),
				});
			}
			return response.body;
		}

		if (startedEpoch === epoch) entries.delete(fullKey);
		return response.body;
	}

	function startLoad<T>(
		key: string,
		fullKey: string,
		settings: ResolvedPolicy,
		entry: StoredEntry | undefined,
		loader: (context: CacheLoadContext) => Promise<CacheResponse<T>>,
	): Promise<T> {
		const existing = flights.get(fullKey);
		if (existing) return existing.promise as Promise<T>;

		const startedEpoch = epoch;
		const tags = mergeTags(entry?.tags, settings.tags);
		const promise = loadOnce(key, fullKey, settings, entry, loader, startedEpoch);
		const flight: Flight = {
			key,
			fullKey,
			partition: settings.partition,
			tags,
			promise,
		};
		flights.set(fullKey, flight);
		const cleanup = () => {
			if (flights.get(fullKey) === flight) flights.delete(fullKey);
		};
		promise.then(cleanup, cleanup);
		return promise;
	}

	async function run<T>(
		key: string,
		loader: (context: CacheLoadContext) => Promise<CacheResponse<T>>,
		policy?: CachePolicy,
	): Promise<T> {
		const settings = resolvePolicy(policy);
		if (!settings.enabled) {
			const response = await loader({});
			return response.body;
		}

		syncScope();
		const fullKey = fullKeyFor(currentScope, settings.partition, key);
		const entry = entries.get(fullKey);
		if (entry) {
			for (const tag of settings.tags) entry.tags.add(tag);
		}

		const timestamp = now();
		if (entry && !entry.mustRevalidate && timestamp < entry.expiresAt) {
			return entry.body as T;
		}

		if (entry && !entry.mustRevalidate && timestamp < entry.staleUntil) {
			if (!flights.has(fullKey)) {
				startLoad(key, fullKey, settings, entry, loader).catch(() => undefined);
			}
			return entry.body as T;
		}

		return await startLoad(key, fullKey, settings, entry, loader);
	}

	function invalidateKey(key: string): void {
		dropMatching(
			(entry) => entry.key === key,
			(flight) => flight.key === key,
		);
	}

	function invalidatePrefix(prefix: string): void {
		dropMatching(
			(entry) => entry.key.startsWith(prefix),
			(flight) => flight.key.startsWith(prefix),
		);
	}

	function invalidateTags(tags: string | readonly string[]): void {
		const list = typeof tags === "string" ? [tags] : [...tags];
		if (list.length === 0) return;
		const targets = new Set(list);
		dropMatching(
			(entry) => [...entry.tags].some((tag) => targets.has(tag)),
			(flight) => [...flight.tags].some((tag) => targets.has(tag)),
		);
	}

	function clear(): void {
		clearState();
	}

	function dispose(): void {
		detachSession();
		boundSession = null;
		currentScope = computeScope();
		clearState();
	}

	return {
		run,
		invalidateKey,
		invalidatePrefix,
		invalidateTags,
		clear,
		bindSession,
		dispose,
	};
}
