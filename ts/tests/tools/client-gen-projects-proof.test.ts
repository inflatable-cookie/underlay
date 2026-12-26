import { spawnSync } from "node:child_process";
import {
	cpSync,
	existsSync,
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createResponseCache } from "../../src/client/cache";
import { UnderlayHttpError } from "../../src/client/errors";
import { appendQueryParams, type QueryParams } from "../../src/client/query";
import { createSessionCoordinator } from "../../src/client/session";
import { createApiTransport, type CallOptions } from "../../src/client/transport";
import { runClientGenerator } from "../../src/tools/client-gen/index";
import {
	createProjectsCommands,
	createPublicCommands,
	createTasksCommands,
	operations,
	type components,
} from "../fixtures/client-gen-projects/generated/index.generated";

type Project = components["schemas"]["Project"];
type Task = components["schemas"]["Task"];
type PageListProject = components["schemas"]["PageList_Project"];
type CreateProjectRequest = components["schemas"]["CreateProjectRequest"];
type UpdateProjectRequest = components["schemas"]["UpdateProjectRequest"];
type CreateTaskRequest = components["schemas"]["CreateTaskRequest"];

const root = fileURLToPath(new URL("../../../", import.meta.url));
const fixtureDir = fileURLToPath(new URL("../fixtures/client-gen-projects/", import.meta.url));
const scratch: string[] = [];

function workspace() {
	const cwd = mkdtempSync(
		join(process.env.NUCLEUS_TEST_TMPDIR ?? tmpdir(), "underlay-projects-proof-"),
	);
	scratch.push(cwd);
	return cwd;
}

afterEach(() => {
	for (const cwd of scratch.splice(0)) rmSync(cwd, { recursive: true, force: true });
});

const jsonResponse = (status: number, body: unknown, headers: Record<string, string> = {}) =>
	new Response(JSON.stringify(body), {
		status,
		headers: { "content-type": "application/json", ...headers },
	});

const projectV1: Project = { id: "proj-1", title: "Alpha", status: "active", version: 1 };
const projectV2: Project = { id: "proj-1", title: "Alpha v2", status: "active", version: 2 };
const taskOne: Task = { id: "task-1", project_id: "proj-1", title: "Wire API", completed: false };

interface RecordedRequest {
	method: string;
	pathname: string;
	query: Array<[string, string]>;
	headers: Array<[string, string]>;
	body: string | undefined;
	credentials: RequestCredentials | undefined;
}

function recordRequest(input: RequestInfo | URL, init?: RequestInit): RecordedRequest {
	const url = new URL(String(input));
	const query = [...url.searchParams.entries()].sort(([a, av], [b, bv]) =>
		a === b ? (av < bv ? -1 : av === bv ? 0 : 1) : a < b ? -1 : 1,
	);
	const headers = [...new Headers(init?.headers).entries()].sort(([a], [b]) =>
		a < b ? -1 : a === b ? 0 : 1,
	);
	return {
		method: (init?.method ?? "GET").toUpperCase(),
		pathname: url.pathname,
		query,
		headers,
		body: typeof init?.body === "string" ? init.body : undefined,
		credentials: init?.credentials,
	};
}

function normalizeOutcome(outcome: { ok: true; value: unknown } | { ok: false; error: unknown }) {
	if (outcome.ok) return { ok: true, value: outcome.value };
	const error = outcome.error;
	if (error instanceof UnderlayHttpError) {
		return {
			ok: false,
			status: error.status,
			code: error.code,
			message: error.message,
			retryAfter: error.retryAfter,
			requestId: error.requestId,
			envelope: error.envelope,
		};
	}
	throw error;
}

async function capture(fn: () => Promise<unknown>) {
	try {
		return normalizeOutcome({ ok: true, value: await fn() });
	} catch (error) {
		return normalizeOutcome({ ok: false, error });
	}
}

function createHandwrittenProjectsClient(transport: ReturnType<typeof createApiTransport>) {
	return {
		async listPublicProjects(options?: CallOptions): Promise<Project[]> {
			const res = await transport.execute<{ data: Project[] }>(
				{ method: "GET", path: "/public/projects", auth: "none", credentials: "omit" },
				undefined,
				options,
			);
			return res.data;
		},
		async browseProjects(
			params: QueryParams & { search?: string },
			options?: CallOptions,
		): Promise<PageListProject> {
			let path = appendQueryParams("/projects", params);
			if (params.search !== undefined) {
				const sep = path.includes("?") ? "&" : "?";
				path = `${path}${sep}search=${encodeURIComponent(params.search)}`;
			}
			return transport.execute<PageListProject>(
				{
					method: "GET",
					path,
					auth: "required",
					cache: { tags: ["projects"], ttlMs: 100 },
				},
				undefined,
				options,
			);
		},
		async createProject(body: CreateProjectRequest, options?: CallOptions): Promise<Project> {
			const res = await transport.execute<{ data: Project }>(
				{
					method: "POST",
					path: "/projects",
					auth: "required",
					csrf: "cached-with-retry",
					invalidatesTags: ["projects"],
				},
				body,
				options,
			);
			return res.data;
		},
		async getProject(projectId: string, options?: CallOptions): Promise<Project> {
			const res = await transport.execute<{ data: Project }>(
				{
					method: "GET",
					path: `/projects/${encodeURIComponent(projectId)}`,
					auth: "required",
					cache: { tags: ["projects", "project-detail"], ttlMs: 100 },
				},
				undefined,
				options,
			);
			return res.data;
		},
		async updateProject(
			projectId: string,
			body: UpdateProjectRequest,
			options?: CallOptions,
		): Promise<Project> {
			const res = await transport.execute<{ data: Project }>(
				{
					method: "PATCH",
					path: `/projects/${encodeURIComponent(projectId)}`,
					auth: "required",
					csrf: "cached-with-retry",
					invalidatesTags: ["projects", "project-detail"],
				},
				body,
				options,
			);
			return res.data;
		},
		async deleteProject(projectId: string, options?: CallOptions): Promise<void> {
			await transport.execute<unknown>(
				{
					method: "DELETE",
					path: `/projects/${encodeURIComponent(projectId)}`,
					auth: "required",
					csrf: "cached-with-retry",
					invalidatesTags: ["projects", "project-detail", "tasks"],
				},
				undefined,
				options,
			);
		},
		async listTasks(projectId: string, options?: CallOptions): Promise<Task[]> {
			const res = await transport.execute<{ data: Task[] }>(
				{
					method: "GET",
					path: `/projects/${encodeURIComponent(projectId)}/tasks`,
					auth: "required",
					cache: { tags: ["tasks"], ttlMs: 100 },
				},
				undefined,
				options,
			);
			return res.data;
		},
		async createTask(
			projectId: string,
			body: CreateTaskRequest,
			options?: CallOptions,
		): Promise<Task> {
			const res = await transport.execute<{ data: Task }>(
				{
					method: "POST",
					path: `/projects/${encodeURIComponent(projectId)}/tasks`,
					auth: "required",
					csrf: "cached-with-retry",
					invalidatesTags: ["tasks"],
				},
				body,
				options,
			);
			return res.data;
		},
	};
}

describe("projects/tasks representative domain proof slice", () => {
	it("matches the committed generated client with zero drift", async () => {
		const result = await runClientGenerator(join(fixtureDir, "client-gen.yaml"), { check: true });
		expect(result).toEqual({ changed: [], stale: [] });
	});

	it("keeps fixture operation descriptors domain-local and exports the full aggregate map", () => {
		const expectedByDomain = {
			projects: ["browseProjects", "createProject", "deleteProject", "getProject", "updateProject"],
			public: ["listPublicProjects"],
			tasks: ["createTask", "listTasks"],
		} as const;
		const all = Object.values(expectedByDomain).flat();
		for (const [domain, ids] of Object.entries(expectedByDomain)) {
			const source = readFileSync(
				join(fixtureDir, `generated/domains/${domain}.generated.ts`),
				"utf8",
			);
			expect(source, domain).not.toContain("operations.generated");
			for (const id of ids) expect(source, domain).toContain(`[${JSON.stringify(id)}]`);
			for (const other of all.filter((id) => !(ids as readonly string[]).includes(id))) {
				expect(source, domain).not.toContain(other);
			}
		}
		expect(Object.keys(operations).sort()).toEqual([...all].sort());
		expect(operations.listPublicProjects.credentials).toBe("omit");
		expect(operations.createTask.invalidatesTags).toEqual(["tasks"]);
	});

	it("exercises envelopes, QueryParams, public omit, caching, invalidation, session clear, CSRF, 401 refresh, 412, and 429", async () => {
		let clock = 0;
		const session = createSessionCoordinator({
			refresh: vi.fn(async () => ({ accessToken: "fresh-tok", sessionId: "sess-1" })),
		});
		session.setSession({ accessToken: "tok-1", sessionId: "sess-1" });

		let csrfCounter = 0;
		const csrf = vi.fn<() => Promise<string>>(async () => `csrf-${++csrfCounter}`);

		let getProjectHits = 0;
		let browseHits = 0;
		let taskListHits = 0;
		let currentProject = projectV1;
		let currentEtag = '"proj-v1"';
		let projectCacheControl = "private, max-age=60";
		let nextMode:
			| "normal"
			| "conflict"
			| "csrf-once"
			| "csrf-twice"
			| "expired-then-ok"
			| "rate-header"
			| "rate-body" = "normal";
		let csrfFailures = 0;

		const calls: RecordedRequest[] = [];
		const fetchImpl = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
			const rec = recordRequest(input, init);
			calls.push(rec);
			const headers = new Headers(init?.headers);

			if (rec.pathname === "/public/projects" && rec.method === "GET") {
				return jsonResponse(200, { data: [projectV1] });
			}
			if (rec.pathname === "/projects" && rec.method === "GET") {
				if (nextMode === "rate-header") {
					nextMode = "normal";
					return jsonResponse(
						429,
						{ error: { code: "rate_limit.exceeded", message: "Too many requests" } },
						{ "retry-after": "12", "x-request-id": "req-429-hdr" },
					);
				}
				if (nextMode === "rate-body") {
					nextMode = "normal";
					return jsonResponse(
						429,
						{
							error: {
								code: "rate_limit.exceeded",
								message: "Slow down",
								retry_after_secs: 9,
							},
						},
						{ "x-request-id": "req-429-body" },
					);
				}
				browseHits += 1;
				return jsonResponse(200, { data: [currentProject], total: 3, has_more: true });
			}
			if (rec.pathname === "/projects/proj-1" && rec.method === "GET") {
				getProjectHits += 1;
				if (headers.get("if-none-match") === currentEtag) {
					return new Response(null, {
						status: 304,
						headers: { etag: currentEtag, "x-request-id": "req-304" },
					});
				}
				return jsonResponse(
					200,
					{ data: currentProject },
					{ etag: currentEtag, "cache-control": projectCacheControl },
				);
			}
			if (rec.pathname === "/projects/proj-1" && rec.method === "PATCH") {
				if (nextMode === "conflict" || headers.get("if-match") !== currentEtag) {
					nextMode = "normal";
					return jsonResponse(
						412,
						{ error: { code: "conflict.precondition_failed", message: "ETag mismatch" } },
						{ "x-error-code": "conflict.precondition_failed", "x-request-id": "req-412" },
					);
				}
				currentProject = projectV2;
				currentEtag = '"proj-v2"';
				return jsonResponse(200, { data: currentProject }, { etag: currentEtag });
			}
			if (rec.pathname === "/projects/proj-1" && rec.method === "DELETE") {
				return new Response(null, { status: 204 });
			}
			if (rec.pathname === "/projects/proj-1/tasks" && rec.method === "GET") {
				taskListHits += 1;
				return jsonResponse(200, { data: [taskOne] });
			}
			if (rec.pathname === "/projects/proj-1/tasks" && rec.method === "POST") {
				if (nextMode === "csrf-once") {
					nextMode = "normal";
					return jsonResponse(
						403,
						{ error: { code: "auth.csrf.invalid", message: "Invalid CSRF token" } },
						{ "x-error-code": "auth.csrf.invalid", "x-request-id": "req-csrf-1" },
					);
				}
				if (nextMode === "csrf-twice") {
					csrfFailures += 1;
					return jsonResponse(
						403,
						{ error: { code: "auth.csrf.invalid", message: "Still invalid" } },
						{ "x-error-code": "auth.csrf.invalid", "x-request-id": `req-csrf-${csrfFailures}` },
					);
				}
				if (nextMode === "expired-then-ok") {
					if (headers.get("authorization") === "Bearer tok-1") {
						return jsonResponse(
							401,
							{ error: { code: "auth.token_expired", message: "Expired" } },
							{ "x-error-code": "auth.token_expired", "x-request-id": "req-401" },
						);
					}
					nextMode = "normal";
				}
				return jsonResponse(201, { data: taskOne });
			}
			if (rec.pathname === "/projects" && rec.method === "POST") {
				return jsonResponse(201, { data: currentProject }, { etag: currentEtag });
			}
			throw new Error(`Unhandled mock request: ${rec.method} ${rec.pathname}`);
		});

		const onRateLimit = vi.fn();
		const cache = createResponseCache({ now: () => clock });
		const transport = createApiTransport({
			baseUrl: "https://api.example.test",
			fetch: fetchImpl as unknown as typeof globalThis.fetch,
			session,
			cache,
			csrf: { mode: "cached-with-retry", getToken: csrf },
			// Verify 429 is stripped from retryStatuses and surfaced immediately.
			retryStatuses: [429],
			onRateLimit,
		});
		const leakyPublicTransport = createApiTransport({
			baseUrl: "https://api.example.test",
			fetch: fetchImpl as unknown as typeof globalThis.fetch,
			session,
			csrf: { mode: "cached-with-retry", getToken: csrf },
			defaultHeaders: {
				Authorization: "Bearer leaked-default",
				Cookie: "session=leaked-default",
				"X-Csrf-Token": "leaked-csrf",
			},
		});

		const projects = createProjectsCommands(transport);
		const tasks = createTasksCommands(transport);
		const pub = createPublicCommands(leakyPublicTransport);

		// 1. Public call omits credentials and strips auth/cookie/CSRF headers.
		const publicProjects = await pub.listPublicProjects({});
		expect(publicProjects).toEqual([projectV1]);
		expect(calls[0]?.credentials).toBe("omit");
		expect(new Map(calls[0]?.headers).has("authorization")).toBe(false);
		expect(new Map(calls[0]?.headers).has("cookie")).toBe(false);
		expect(new Map(calls[0]?.headers).has("x-csrf-token")).toBe(false);
		expect(csrf).not.toHaveBeenCalled();

		// 2. PageList preserves has_more in snake_case and encodes QueryParams.
		const page = await projects.browseProjects({
			query: {
				variant: "open",
				sort: "title:asc",
				filter: { status: "active", priority: null },
				search: "alpha",
				page: 2,
				limit: 1,
			},
		});
		expect(page).toEqual({ data: [projectV1], total: 3, has_more: true });
		expect("hasMore" in page).toBe(false);
		expect(calls[1]?.query).toEqual([
			["filter[status]", "active"],
			["limit", "1"],
			["page", "2"],
			["search", "alpha"],
			["sort", "title:asc"],
			["variant", "open"],
		]);

		// 3. SingleResponse + ETag caching + 304 If-None-Match revalidation.
		expect(await projects.getProject({ path: { project_id: "proj-1" } })).toEqual(projectV1);
		expect(await projects.getProject({ path: { project_id: "proj-1" } })).toEqual(projectV1);
		expect(getProjectHits).toBe(1);

		clock = 150;
		expect(await projects.getProject({ path: { project_id: "proj-1" } })).toEqual(projectV1);
		expect(getProjectHits).toBe(2);
		expect(new Map(calls.at(-1)?.headers).get("if-none-match")).toBe('"proj-v1"');

		// Server `no-cache` (CACHE_CONTROL_ADMIN_REVALIDATE) forces 304 revalidation even within TTL.
		projectCacheControl = "private, no-cache, must-revalidate";
		await projects.updateProject(
			{ path: { project_id: "proj-1" }, body: { title: "Alpha" } },
			{ ifMatch: '"proj-v1"' },
		);
		currentProject = projectV1;
		currentEtag = '"proj-v1"';
		const hitsBeforeNoCache = getProjectHits;
		expect(await projects.getProject({ path: { project_id: "proj-1" } })).toEqual(projectV1);
		expect(await projects.getProject({ path: { project_id: "proj-1" } })).toEqual(projectV1);
		expect(getProjectHits).toBe(hitsBeforeNoCache + 2);
		expect(new Map(calls.at(-1)?.headers).get("if-none-match")).toBe('"proj-v1"');
		projectCacheControl = "private, max-age=60";

		// 4. ListResponse for tasks (cached separately under tag "tasks").
		expect(await tasks.listTasks({ path: { project_id: "proj-1" } })).toEqual([taskOne]);
		expect(taskListHits).toBe(1);

		// 5. If-Match 412 conflict surfaces cleanly and does NOT invalidate cache tags.
		const hitsBeforeConflict = getProjectHits;
		nextMode = "conflict";
		const conflict = await capture(() =>
			projects.updateProject(
				{ path: { project_id: "proj-1" }, body: { title: "Stale" } },
				{ ifMatch: '"stale-etag"' },
			),
		);
		expect(conflict).toMatchObject({
			ok: false,
			status: 412,
			code: "conflict.precondition_failed",
			requestId: "req-412",
		});
		expect(new Map(calls.at(-1)?.headers).get("if-match")).toBe('"stale-etag"');
		// Under no-cache it revalidates with 304; refresh cache with max-age to prove tag wasn't invalidated.
		expect(await projects.getProject({ path: { project_id: "proj-1" } })).toEqual(projectV1);
		expect(getProjectHits).toBe(hitsBeforeConflict + 1);
		expect(new Map(calls.at(-1)?.headers).get("if-none-match")).toBe('"proj-v1"');

		// 6. Successful mutation invalidates tagged reads ("projects", "project-detail").
		expect(
			await projects.updateProject(
				{ path: { project_id: "proj-1" }, body: { title: "Alpha v2" } },
				{ ifMatch: '"proj-v1"' },
			),
		).toEqual(projectV2);
		expect(await projects.getProject({ path: { project_id: "proj-1" } })).toEqual(projectV2);
		expect(getProjectHits).toBe(hitsBeforeConflict + 2);
		expect(new Map(calls.at(-1)?.headers).has("if-none-match")).toBe(false);
		expect(await tasks.listTasks({ path: { project_id: "proj-1" } })).toEqual([taskOne]);
		expect(taskListHits).toBe(1);

		// 7. CSRF 403 auth.csrf.invalid single-retry recovery (csrf-1 -> csrf-2).
		nextMode = "csrf-once";
		expect(
			await tasks.createTask({ path: { project_id: "proj-1" }, body: { title: "Retry me" } }),
		).toEqual(taskOne);
		expect(csrf).toHaveBeenCalledTimes(2);
		expect(new Map(calls.at(-2)?.headers).get("x-csrf-token")).toBe("csrf-1");
		expect(new Map(calls.at(-1)?.headers).get("x-csrf-token")).toBe("csrf-2");

		// 8. Double CSRF failure stops after exactly one retry.
		nextMode = "csrf-twice";
		const beforeDouble = calls.length;
		const csrfFailed = await capture(() =>
			tasks.createTask({ path: { project_id: "proj-1" }, body: { title: "Fail twice" } }),
		);
		expect(csrfFailed).toMatchObject({ ok: false, status: 403, code: "auth.csrf.invalid" });
		expect(calls.length - beforeDouble).toBe(2);

		// 9. 401 refresh + replay + CSRF cache clear.
		nextMode = "expired-then-ok";
		const csrfBefore401 = csrf.mock.calls.length;
		const callsBefore401 = calls.length;
		expect(
			await tasks.createTask({ path: { project_id: "proj-1" }, body: { title: "After refresh" } }),
		).toEqual(taskOne);
		expect(calls.length - callsBefore401).toBe(2);
		expect(new Map(calls[callsBefore401]?.headers).get("authorization")).toBe("Bearer tok-1");
		expect(new Map(calls[callsBefore401 + 1]?.headers).get("authorization")).toBe(
			"Bearer fresh-tok",
		);
		// The 401 cleared the cached CSRF token, so the next mutation fetches a fresh one.
		await projects.createProject({ body: { title: "Next", status: "active" } });
		expect(csrf.mock.calls.length).toBe(csrfBefore401 + 1);
		expect(new Map(calls.at(-1)?.headers).get("x-csrf-token")).toBe(`csrf-${csrfBefore401 + 1}`);

		// 10. Session swap clears cache; logout clears cache too.
		expect(await projects.getProject({ path: { project_id: "proj-1" } })).toEqual(projectV2);
		const hitsBeforeSwap = getProjectHits;
		session.setSession({ accessToken: "tok-2", sessionId: "sess-2" });
		expect(await projects.getProject({ path: { project_id: "proj-1" } })).toEqual(projectV2);
		expect(getProjectHits).toBe(hitsBeforeSwap + 1);
		await session.logout();
		session.setSession({ accessToken: "tok-3", sessionId: "sess-3" });
		expect(await projects.getProject({ path: { project_id: "proj-1" } })).toEqual(projectV2);
		expect(getProjectHits).toBe(hitsBeforeSwap + 2);

		// 11. 429 surfaces immediately with Retry-After header and body retry_after_secs + observer.
		nextMode = "rate-header";
		const callsBeforeHdr = calls.length;
		const rateHdr = await capture(() => projects.browseProjects({ query: { page: 1 } }));
		expect(calls.length - callsBeforeHdr).toBe(1);
		expect(rateHdr).toMatchObject({
			ok: false,
			status: 429,
			code: "rate_limit.exceeded",
			retryAfter: 12,
			requestId: "req-429-hdr",
		});

		nextMode = "rate-body";
		const callsBeforeBody = calls.length;
		const rateBody = await capture(() => projects.browseProjects({ query: { page: 1 } }));
		expect(calls.length - callsBeforeBody).toBe(1);
		expect(rateBody).toMatchObject({
			ok: false,
			status: 429,
			code: "rate_limit.exceeded",
			retryAfter: 9,
			requestId: "req-429-body",
		});
		expect(onRateLimit).toHaveBeenCalledTimes(2);
		expect(onRateLimit.mock.calls[0]?.[0].operation.path).toBe("/projects?page=1");
		expect(onRateLimit.mock.calls[0]?.[0].error.retryAfter).toBe(12);
		expect(onRateLimit.mock.calls[1]?.[0].error.retryAfter).toBe(9);

		// 12. 204 delete returns undefined and invalidates projects, project-detail, and tasks.
		expect(await tasks.listTasks({ path: { project_id: "proj-1" } })).toEqual([taskOne]);
		const tasksBeforeDelete = taskListHits;
		expect(await projects.deleteProject({ path: { project_id: "proj-1" } })).toBeUndefined();
		expect(await tasks.listTasks({ path: { project_id: "proj-1" } })).toEqual([taskOne]);
		expect(taskListHits).toBe(tasksBeforeDelete + 1);
		expect(browseHits).toBe(1);
		expect(operations.deleteProject.invalidatesTags).toEqual([
			"projects",
			"project-detail",
			"tasks",
		]);
	});

	it("matches handwritten wrappers on recorded wire requests, outputs, and errors", async () => {
		async function runScenario(kind: "generated" | "handwritten") {
			const recorded: RecordedRequest[] = [];
			let csrfCount = 0;
			let csrfOnce = true;

			const fetchImpl = async (input: RequestInfo | URL, init?: RequestInit) => {
				const rec = recordRequest(input, init);
				recorded.push(rec);

				if (rec.pathname === "/public/projects" && rec.method === "GET") {
					return jsonResponse(200, { data: [projectV1] });
				}
				if (rec.pathname === "/projects" && rec.method === "GET") {
					if (rec.query.some(([k, v]) => k === "page" && v === "99")) {
						return jsonResponse(
							429,
							{ error: { code: "rate_limit.exceeded", message: "Slow down" } },
							{ "retry-after": "5", "x-request-id": "req-rate" },
						);
					}
					return jsonResponse(200, { data: [projectV1], total: 4, has_more: true });
				}
				if (rec.pathname === "/projects" && rec.method === "POST") {
					return jsonResponse(201, { data: projectV1 });
				}
				if (rec.pathname === "/projects/proj%2F1" && rec.method === "GET") {
					return jsonResponse(200, { data: projectV1 }, { etag: '"proj-v1"' });
				}
				if (rec.pathname === "/projects/proj%2F1" && rec.method === "PATCH") {
					if (new Map(rec.headers).get("if-match") === '"stale"') {
						return jsonResponse(
							412,
							{ error: { code: "conflict.precondition_failed", message: "Version changed" } },
							{ "x-error-code": "conflict.precondition_failed", "x-request-id": "req-412" },
						);
					}
					return jsonResponse(200, { data: projectV2 });
				}
				if (rec.pathname === "/projects/proj%2F1" && rec.method === "DELETE") {
					return new Response(null, { status: 204 });
				}
				if (rec.pathname === "/projects/proj%2F1/tasks" && rec.method === "GET") {
					return jsonResponse(200, { data: [taskOne] });
				}
				if (rec.pathname === "/projects/proj%2F1/tasks" && rec.method === "POST") {
					if (csrfOnce) {
						csrfOnce = false;
						return jsonResponse(
							403,
							{ error: { code: "auth.csrf.invalid", message: "Bad CSRF" } },
							{ "x-error-code": "auth.csrf.invalid", "x-request-id": "req-csrf" },
						);
					}
					return jsonResponse(201, { data: taskOne });
				}
				throw new Error(`Unexpected request: ${rec.method} ${rec.pathname}`);
			};

			const transport = createApiTransport({
				baseUrl: "https://api.example.test",
				fetch: fetchImpl as typeof globalThis.fetch,
				session: false,
				apiVersion: "v1",
				csrf: {
					mode: "cached-with-retry",
					getToken: async () => `csrf-${++csrfCount}`,
				},
			});

			const callOpts: CallOptions = { accessToken: "tok-parity", requestId: "req-parity" };
			const outcomes =
				kind === "generated"
					? await (async () => {
							const projects = createProjectsCommands(transport);
							const tasks = createTasksCommands(transport);
							const pub = createPublicCommands(transport);
							return [
								await capture(() => pub.listPublicProjects({})),
								await capture(() =>
									projects.browseProjects(
										{
											query: {
												variant: "open",
												sort: "title:asc",
												filter: { status: "active" },
												search: "alpha",
												page: 2,
												limit: 10,
											},
										},
										callOpts,
									),
								),
								await capture(() =>
									projects.createProject({ body: { title: "Alpha", status: "active" } }, callOpts),
								),
								await capture(() =>
									projects.getProject({ path: { project_id: "proj/1" } }, callOpts),
								),
								await capture(() =>
									projects.updateProject(
										{ path: { project_id: "proj/1" }, body: { title: "Alpha v2" } },
										{ ...callOpts, ifMatch: '"proj-v1"' },
									),
								),
								await capture(() =>
									projects.updateProject(
										{ path: { project_id: "proj/1" }, body: { title: "Conflict" } },
										{ ...callOpts, ifMatch: '"stale"' },
									),
								),
								await capture(() => tasks.listTasks({ path: { project_id: "proj/1" } }, callOpts)),
								await capture(() =>
									tasks.createTask(
										{ path: { project_id: "proj/1" }, body: { title: "Wire API" } },
										callOpts,
									),
								),
								await capture(() => projects.browseProjects({ query: { page: 99 } }, callOpts)),
								await capture(() =>
									projects.deleteProject({ path: { project_id: "proj/1" } }, callOpts),
								),
							];
						})()
					: await (async () => {
							const client = createHandwrittenProjectsClient(transport);
							return [
								await capture(() => client.listPublicProjects({})),
								await capture(() =>
									client.browseProjects(
										{
											variant: "open",
											sort: [{ field: "title", direction: "asc" }],
											filters: [{ field: "status", value: "active" }],
											search: "alpha",
											page: 2,
											limit: 10,
										},
										callOpts,
									),
								),
								await capture(() =>
									client.createProject({ title: "Alpha", status: "active" }, callOpts),
								),
								await capture(() => client.getProject("proj/1", callOpts)),
								await capture(() =>
									client.updateProject(
										"proj/1",
										{ title: "Alpha v2" },
										{ ...callOpts, ifMatch: '"proj-v1"' },
									),
								),
								await capture(() =>
									client.updateProject(
										"proj/1",
										{ title: "Conflict" },
										{ ...callOpts, ifMatch: '"stale"' },
									),
								),
								await capture(() => client.listTasks("proj/1", callOpts)),
								await capture(() => client.createTask("proj/1", { title: "Wire API" }, callOpts)),
								await capture(() => client.browseProjects({ page: 99 }, callOpts)),
								await capture(() => client.deleteProject("proj/1", callOpts)),
							];
						})();

			return { recorded, outcomes };
		}

		const generated = await runScenario("generated");
		const handwritten = await runScenario("handwritten");

		expect(generated.recorded).toEqual(handwritten.recorded);
		expect(generated.outcomes).toEqual(handwritten.outcomes);
	});

	it("typechecks and executes in an isolated workspace with no SvelteKit installed", () => {
		const cwd = workspace();
		cpSync(join(fixtureDir, "generated"), join(cwd, "generated"), { recursive: true });

		const packageDir = join(cwd, "node_modules/@inflatable-cookie/underlay");
		mkdirSync(join(packageDir, "ts"), { recursive: true });
		cpSync(join(root, "package.json"), join(packageDir, "package.json"));
		cpSync(join(root, "ts/src"), join(packageDir, "ts/src"), { recursive: true });
		expect(existsSync(join(cwd, "node_modules/@sveltejs/kit"))).toBe(false);

		writeFileSync(join(cwd, "package.json"), '{"type":"module"}');
		writeFileSync(
			join(cwd, "tsconfig.json"),
			JSON.stringify({
				compilerOptions: {
					target: "ES2022",
					module: "ESNext",
					moduleResolution: "Bundler",
					lib: ["ES2022", "DOM", "DOM.Iterable"],
					types: [],
					strict: true,
					noEmit: true,
				},
				include: ["proof.ts"],
			}),
		);
		writeFileSync(
			join(cwd, "proof.ts"),
			readFileSync(join(fixtureDir, "isolated-proof.ts.txt"), "utf8"),
		);

		const typecheck = spawnSync(
			process.execPath,
			[join(root, "node_modules/typescript/bin/tsc"), "--noEmit", "-p", "tsconfig.json"],
			{ cwd, encoding: "utf8" },
		);
		expect(typecheck.status, typecheck.stdout + typecheck.stderr).toBe(0);

		const runtime = spawnSync("bun", ["proof.ts"], { cwd, encoding: "utf8" });
		expect(runtime.status, runtime.stdout + runtime.stderr).toBe(0);
	}, 15000);
});
