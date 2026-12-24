import type { GoogleAddFinish, GoogleStarted } from "../../client/account-types";

/** This tab's trip to Google: what it is for, and a hash of the state that belongs to it. */
const TRIP = "underlay.google";

export type GoogleTrip = "sign_in" | "link";
export type GoTo = (url: string) => void;

async function hashed(state: string): Promise<string> {
	const bytes = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(state));
	return Array.from(new Uint8Array(bytes), (byte) => byte.toString(16).padStart(2, "0")).join("");
}

/** Send the browser to Google. It never resolves, so the flow stays busy until the page goes. */
export async function goToGoogle(
	trip: GoogleTrip,
	start: Promise<GoogleStarted>,
	signal: AbortSignal,
	left: () => void,
	go?: GoTo,
): Promise<never> {
	const { authorization_url } = await start;
	const state = new URL(authorization_url).searchParams.get("state") ?? "";
	const hash = await hashed(state);
	signal.throwIfAborted();
	sessionStorage.setItem(TRIP, `${trip} ${hash}`);
	// The back button can bring this page back as it was, still busy.
	addEventListener("pageshow", (event) => event.persisted && left(), { signal });
	if (go) go(authorization_url);
	else location.assign(authorization_url);
	return new Promise(() => {});
}

/** What Google sent this page, taken out of the address bar. Null if it sent nothing. */
export function takeAnswer(): GoogleAddFinish | null {
	const asked = new URLSearchParams(location.search);
	const state = asked.get("state");
	if (state === null) return null;
	history.replaceState(history.state, "", location.pathname);
	return {
		state,
		code: asked.get("code") ?? undefined,
		error: asked.get("error") ?? undefined,
	};
}

/** What this tab went to Google for, if this is the way back from that. It says so once. */
export async function tripOf(state: string): Promise<GoogleTrip | null> {
	const [trip, hash] = sessionStorage.getItem(TRIP)?.split(" ") ?? [];
	if (hash !== (await hashed(state))) return null;
	sessionStorage.removeItem(TRIP);
	return trip as GoogleTrip;
}
