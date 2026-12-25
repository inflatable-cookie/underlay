import { mount } from "svelte";
import { createAccountsClient, type AccountHandler } from "../../src/client/accounts";
import * as runtime from "../../src/runtime/accounts";
import Page from "./Page.svelte";
import SessionForm from "./SessionForm.svelte";
import { shown } from "./shown.svelte";

/** Where `http_client::every` mounts them. */
const paths: Record<AccountHandler, string> = {
	csrfToken: "/csrf",
	emailEntryStart: "/entry",
	emailEntryFinish: "/entry/finish",
	passwordSignIn: "/login",
	secondFactor: "/login/second",
	secondFactorByEmail: "/login/email",
	firstAuthenticatorStart: "/first/app",
	firstAuthenticatorFinish: "/first/app/finish",
	firstPasskeyStart: "/first/passkey",
	firstPasskeyFinish: "/first/passkey/finish",
	passkeyStart: "/passkey",
	passkeyFinish: "/passkey/finish",
	resetStart: "/reset",
	resetVerify: "/reset/verify",
	resetFinish: "/reset/finish",
	googleStart: "/google",
	googleFinish: "/google/finish",
	googleConfirm: "/google/confirm",
	refresh: "/refresh",
	signOut: "/logout",
	signOutEverywhere: "/logout-all",
	sessions: "/sessions",
	endSession: "DELETE /sessions/{id}",
	methods: "/methods",
	verifyEmailStart: "/verify",
	verifyEmailFinish: "/verify/finish",
	requestCode: "/code",
	proveByCode: "/prove/code",
	proveByAuthenticator: "/prove/app",
	proveByPassword: "/prove/password",
	proveByPasskeyStart: "/prove/passkey",
	proveByPasskeyFinish: "/prove/passkey/finish",
	raiseByAuthenticator: "/raise/app",
	raiseByEmailStart: "/raise/email",
	raiseByEmailFinish: "/raise/email/finish",
	raiseByPasskeyStart: "/raise/passkey",
	raiseByPasskeyFinish: "/raise/passkey/finish",
	authenticatorStart: "/app",
	authenticatorFinish: "/app/finish",
	authenticatorRemove: "/app/remove",
	passkeyAddStart: "/passkeys",
	passkeyAddFinish: "/passkeys/finish",
	passkeyRename: "PUT /passkeys/{id}",
	passkeyRemove: "DELETE /passkeys/{id}",
	passwordSet: "/password",
	passwordChange: "/password/change",
	emailChangeStart: "/email",
	emailChangeFinish: "/email/finish",
	googleAddStart: "/google/add",
	googleAddFinish: "/google/add/finish",
	googleRemove: "/google/remove",
};
for (const name of Object.keys(paths) as AccountHandler[]) {
	paths[name] = paths[name].replace("/", "/v1/auth/");
}

const accounts = createAccountsClient<{ shop: string }>({
	// The tests put it in the page before anything of it runs.
	baseUrl: (globalThis as unknown as { api: string }).api,
	paths,
	onChange: (who) => (shown.who = who?.user.email ?? ""),
});

/** What the tests drive the page by. */
const app = {
	accounts,
	runtime,
	flow: null as unknown,
	show(flow: runtime.Flow<any>) {
		shown.flow = flow;
		app.flow = flow;
	},
	showClosing(name: keyof typeof runtime, ...args: unknown[]) {
		mount(SessionForm, {
			target: document.body.appendChild(document.createElement("div")),
			props: { name, args },
		});
		app.flow = shown.flow!;
		return app.flow;
	},
};
export type App = typeof app;
(globalThis as unknown as { app: App }).app = app;
mount(Page, {
	target: document.getElementById("app")!,
	props: {
		get flow() {
			return shown.flow;
		},
		get who() {
			return shown.who;
		},
	},
});
