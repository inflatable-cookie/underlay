/**
 * Example hooks.server.ts for an app with CSP configured in SvelteKit.
 *
 * This demonstrates the recommended security setup for a SvelteKit
 * application using Underlay.
 */

import type { Handle } from "@sveltejs/kit/hooks";
import {
	createLoginRedirect,
	isPublicPath,
} from "@inflatable-cookie/underlay/client/route-protection";
import { createCookieTokenStore } from "@inflatable-cookie/underlay/client/sveltekit";
import {
	applySecurityHeaders,
	createSecurityHeadersConfig,
} from "@inflatable-cookie/underlay/server";
import { env } from "$env/dynamic/public";

// =============================================================================
// Configuration
// =============================================================================

// Paths that don't require authentication
const PUBLIC_PATHS = ["/login", "/register", "/forgot-password", "/reset-password"];

// Cookie configuration
const ACCESS_TOKEN_COOKIE = "access_token";
const REFRESH_TOKEN_COOKIE = "refresh_token";

// Determine production mode from API URL
const isProduction = env.PUBLIC_API_BASE_URL?.startsWith("https://") ?? false;

// =============================================================================
// Additional Security Headers
// =============================================================================

const securityHeaders = createSecurityHeadersConfig();

// =============================================================================
// Request Handler
// =============================================================================

export const handle: Handle = async ({ event, resolve }) => {
	// Create token store for cookie management
	const tokenStore = createCookieTokenStore(event.cookies, {
		accessTokenName: ACCESS_TOKEN_COOKIE,
		refreshTokenName: REFRESH_TOKEN_COOKIE,
		secure: isProduction,
		sameSite: "lax",
	});

	// Check authentication for protected routes
	if (!isPublicPath(event.url.pathname, PUBLIC_PATHS)) {
		const accessToken = tokenStore.getAccessToken();

		if (!accessToken) {
			// Store intended destination and redirect to login
			return createLoginRedirect(event.url, "/login");
		}

		// Make token available to load functions
		event.locals.accessToken = accessToken;
	}

	const response = await resolve(event, {
		// Allow content-type header to be serialized for universal load functions
		filterSerializedResponseHeaders: (name) => name === "content-type",
	});

	applySecurityHeaders(response, securityHeaders);

	return response;
};
