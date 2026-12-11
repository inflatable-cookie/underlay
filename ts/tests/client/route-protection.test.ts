import { describe, expect, it } from "vitest";
import {
	createLoginRedirect,
	createRouteProtection,
	isPublicPath,
	normalizePath,
	resolveRedirectTo,
	shouldProtectRoute,
} from "../../src/client/route-protection";

describe("client/route-protection", () => {
	it("matches exact and wildcard public paths with trailing-slash normalization without widening plain paths", () => {
		const publicPaths = ["/login", "/auth/*", "/health", "/public"];

		expect(isPublicPath("/login", publicPaths)).toBe(true);
		expect(isPublicPath("/login/", publicPaths)).toBe(true);
		expect(isPublicPath("/login-help", publicPaths)).toBe(false);
		expect(isPublicPath("/auth", publicPaths)).toBe(true);
		expect(isPublicPath("/auth/", publicPaths)).toBe(true);
		expect(isPublicPath("/auth/callback", publicPaths)).toBe(true);
		expect(isPublicPath("/auth-helper", publicPaths)).toBe(false);
		expect(isPublicPath("/health", publicPaths)).toBe(true);
		expect(isPublicPath("/health/check", publicPaths)).toBe(false);
		expect(isPublicPath("/public/", publicPaths)).toBe(true);
		expect(isPublicPath("/public", ["/public/"])).toBe(true);
		expect(isPublicPath("/private", publicPaths)).toBe(false);
	});

	it("determines route protection from public path matching", () => {
		const publicPaths = ["/login", "/public/*"];
		expect(shouldProtectRoute("/login", publicPaths)).toBe(false);
		expect(shouldProtectRoute("/public/docs", publicPaths)).toBe(false);
		expect(shouldProtectRoute("/admin", publicPaths)).toBe(true);
	});

	it("creates login redirects with defaults and custom options", () => {
		const source = new URL("https://example.com/admin/users");

		const withDefault = createLoginRedirect(source);
		expect(withDefault.status).toBe(302);
		expect(withDefault.headers.get("location")).toBe(
			"https://example.com/login?redirectTo=%2Fadmin%2Fusers",
		);

		const withStringConfig = createLoginRedirect(source, "/sign-in");
		expect(withStringConfig.headers.get("location")).toBe(
			"https://example.com/sign-in?redirectTo=%2Fadmin%2Fusers",
		);

		const withCustomQuery = createLoginRedirect(source, {
			loginPath: "/sign-in",
			useRedirectTo: true,
			redirectToParam: "next",
		});
		expect(withCustomQuery.headers.get("location")).toBe(
			"https://example.com/sign-in?next=%2Fadmin%2Fusers",
		);

		const noRedirectTo = createLoginRedirect(source, { useRedirectTo: false });
		expect(noRedirectTo.headers.get("location")).toBe("https://example.com/login");

		const alreadyOnLogin = createLoginRedirect(new URL("https://example.com/login"));
		expect(alreadyOnLogin.headers.get("location")).toBe("https://example.com/login");
	});

	it("resolveRedirectTo accepts legitimate same-origin paths and returns decoded/normalized path", () => {
		expect(resolveRedirectTo("/admin/users")).toBe("/admin/users");
		expect(resolveRedirectTo("/admin/users?tab=2")).toBe("/admin/users?tab=2");
		expect(resolveRedirectTo("/")).toBe("/");
		expect(resolveRedirectTo("/a/b/c#frag")).toBe("/a/b/c#frag");
		expect(resolveRedirectTo("%2Fdashboard")).toBe("/dashboard");
		expect(resolveRedirectTo("%2Fadmin%2Fusers%3Ftab%3D2")).toBe("/admin/users?tab=2");
		expect(resolveRedirectTo("/./dashboard/")).toBe("/dashboard/");
	});

	it("resolveRedirectTo rejects off-origin and malformed targets", () => {
		expect(resolveRedirectTo("//evil.com")).toBe("/");
		expect(resolveRedirectTo("//evil.com/path")).toBe("/");
		expect(resolveRedirectTo("\\evil")).toBe("/");
		expect(resolveRedirectTo("/\\evil.com")).toBe("/");
		expect(resolveRedirectTo("https://evil.com")).toBe("/");
		expect(resolveRedirectTo("javascript:alert(1)")).toBe("/");
		expect(resolveRedirectTo("%2F%2Fevil.com")).toBe("/");
		expect(resolveRedirectTo("/%2e%2e/admin")).toBe("/");
		expect(resolveRedirectTo("/%252e%252e/admin")).toBe("/");
		expect(resolveRedirectTo("/a/../b")).toBe("/");
		expect(resolveRedirectTo("/a/..?x")).toBe("/");
		expect(resolveRedirectTo("/a/..#frag")).toBe("/");
		expect(resolveRedirectTo("/..?x")).toBe("/");
		expect(resolveRedirectTo("/line%0d%0abreak")).toBe("/");
		expect(resolveRedirectTo("")).toBe("/");
		expect(resolveRedirectTo(null)).toBe("/");
		expect(resolveRedirectTo(undefined)).toBe("/");
		expect(resolveRedirectTo("%zz")).toBe("/");
		expect(resolveRedirectTo("/%2525252e%2525252e/admin")).toBe("/");
		expect(resolveRedirectTo("/a/b?next=..")).toBe("/a/b?next=..");
	});

	it("resolveRedirectTo honours a custom fallback", () => {
		expect(resolveRedirectTo("//evil.com", "/home")).toBe("/home");
	});

	it("preserves query and hash encoding through the login redirect round trip", () => {
		expect(resolveRedirectTo("/search?q=a%26b%3D1")).toBe("/search?q=a%26b%3D1");
		const target = "/search?q=a%26b%3D1&progress=50%25effort";
		const response = createLoginRedirect(new URL(target, "https://example.com"));
		const location = new URL(response.headers.get("location") ?? "");

		expect(resolveRedirectTo(location.searchParams.get("redirectTo"))).toBe(target);
		expect(resolveRedirectTo(`${target}#tag%23a%3Fb`)).toBe(`${target}#tag%23a%3Fb`);
		expect(resolveRedirectTo(encodeURIComponent(target))).toBe(target);
		expect(resolveRedirectTo("/docs/question%3Fmark?tab=2")).toBe("/docs/question%3Fmark?tab=2");
	});

	it.each(["?q=%", "?q=%250d%250a", "#tag%255c", "#tag\n"])(
		"rejects unsafe suffix %j",
		(suffix) => {
			expect(resolveRedirectTo(`/search${suffix}`, "/fallback")).toBe("/fallback");
		},
	);

	it("normalizePath decodes and collapses traversal", () => {
		expect(normalizePath("/docs/../admin")).toBe("/admin");
		expect(normalizePath("/docs/%2e%2e/admin")).toBe("/admin");
		expect(normalizePath("/%70ublic/page")).toBe("/public/page");
		expect(normalizePath("/docs/")).toBe("/docs/");
		expect(normalizePath("/")).toBe("/");
	});

	it("isPublicPath is not bypassed by encoded traversal or malformed encodings", () => {
		const publicPaths = ["/docs/*"];

		expect(isPublicPath("/docs/guide", publicPaths)).toBe(true);
		expect(isPublicPath("/docs/../admin", publicPaths)).toBe(false);
		expect(isPublicPath("/docs/%2e%2e/admin", publicPaths)).toBe(false);
		expect(shouldProtectRoute("/docs/%2e%2e/admin", publicPaths)).toBe(true);

		expect(normalizePath("/public/%ZZ/../../admin")).toBe("");
		expect(isPublicPath("/public/%ZZ/../../admin", ["/public/*"])).toBe(false);
		expect(shouldProtectRoute("/public/%ZZ/../../admin", ["/public/*"])).toBe(true);

		// Still changes after max decode iterations (3) -> fail closed
		expect(normalizePath("/public/%2525252e%2525252e/admin")).toBe("");
		expect(isPublicPath("/public/%2525252e%2525252e/admin", ["/public/*"])).toBe(false);
		expect(shouldProtectRoute("/public/%2525252e%2525252e/admin", ["/public/*"])).toBe(true);
	});

	it("fails closed on encoded separators that SvelteKit routing never decodes", () => {
		// SvelteKit never decodes %2F into a segment boundary, so a gate that
		// decodes to a fixpoint and collapses `..` disagrees with the router:
		// the router serves /admin/users/[id], never /login.
		const loginPublic = ["/login"];
		const bypasses = [
			"/admin/users/..%2F..%2Flogin",
			"/admin/users/..%2f..%2flogin",
			"/admin/..%5C..%5Clogin",
			"/admin/..%252F..%252Flogin",
			"/admin/..%25252F..%25252Flogin",
			"/admin%2Fusers",
		];
		for (const path of bypasses) {
			expect(isPublicPath(path, loginPublic), path).toBe(false);
			expect(shouldProtectRoute(path, loginPublic), path).toBe(true);
			expect(normalizePath(path), path).toBe("");
		}

		// Encoded separators must not launder a protected path into a public
		// wildcard either.
		expect(isPublicPath("/admin/..%2Fpublic%2Fx", ["/public/*"])).toBe(false);
		expect(shouldProtectRoute("/admin/..%2Fpublic%2Fx", ["/public/*"])).toBe(true);
		expect(isPublicPath("/public/..%2Fadmin", ["/public/*"])).toBe(false);

		// Ordinary public paths still match.
		expect(isPublicPath("/login", loginPublic)).toBe(true);
		expect(isPublicPath("/public/guide", ["/public/*"])).toBe(true);
	});

	it("does not let a nested %25 encoding reach a public path the router serves dynamically", () => {
		// SvelteKit's decode_pathname splits on %25 and decodes once, so
		// /%256cogin keeps %25 and routes as a dynamic segment (for example
		// /[page]), never as the static /login route. Decoding to a fixpoint
		// would turn %256c into %6c and then into `login`, skipping the
		// login redirect for protected server loads.
		const loginPublic = ["/login"];
		expect(isPublicPath("/%256cogin", loginPublic)).toBe(false);
		expect(shouldProtectRoute("/%256cogin", loginPublic)).toBe(true);
		expect(normalizePath("/%256cogin")).toBe("");
		expect(isPublicPath("/users/%256cogin", loginPublic)).toBe(false);
		expect(isPublicPath("/public/%2520guide", ["/public/*"])).toBe(false);
	});

	it("does not write protocol-relative pathnames into the redirect param", () => {
		const redirect = createLoginRedirect(new URL("https://example.com//evil.com"));
		expect(redirect.headers.get("location")).toBe("https://example.com/login");
	});

	it("preserves the query string in the redirect param", () => {
		const redirect = createLoginRedirect(new URL("https://example.com/admin/users?tab=2&q=ada"));

		expect(redirect.headers.get("location")).toBe(
			"https://example.com/login?redirectTo=%2Fadmin%2Fusers%3Ftab%3D2%26q%3Dada",
		);
	});

	it("keeps rejecting traversal attempted through a path with a query string", () => {
		const redirect = createLoginRedirect(new URL("https://example.com/a/%252e%252e/b?x=1"));
		expect(redirect.headers.get("location")).toBe("https://example.com/login");
	});

	it("builds a route protection function", () => {
		const protectRoute = createRouteProtection({
			publicPaths: ["/login", "/auth/*"],
			loginPath: "/login",
			redirectToParam: "next",
		});

		expect(protectRoute(new URL("https://example.com/login"))).toBeNull();
		const redirect = protectRoute(new URL("https://example.com/admin"));
		expect(redirect?.status).toBe(302);
		expect(redirect?.headers.get("location")).toBe("https://example.com/login?next=%2Fadmin");
	});
});
