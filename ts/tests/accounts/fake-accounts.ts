import { vi, type Mock } from "vitest";
import type { AccountCalls, AccountsClient } from "../../src/client/accounts";
import { UnderlayHttpError } from "../../src/client/errors";

export const refused = (code: string, retryAfter?: number, status = 422) =>
	new UnderlayHttpError(status, "No.", { error: { code, message: "No." } }, retryAfter);

type Replies = Partial<Record<keyof AccountCalls, unknown>>;
export type FakeAccounts = AccountsClient<any, any> & Record<keyof AccountCalls, Mock>;

/** A client whose calls give these replies, or throw the ones that are errors. */
export function fakeAccounts(replies: Replies = {}): FakeAccounts {
	const session = {
		getAccessToken: () => null as string | null,
		// The ID of the session a person is signed in with; null while it is not restored.
		getSessionId: vi.fn((): string | null => "session-1"),
		initialize: vi.fn(),
	};
	const calls: Record<string, unknown> = { session };
	return new Proxy(calls, {
		get: (_, name: string) =>
			(calls[name] ??= vi.fn(async () => {
				const reply = await replies[name as keyof AccountCalls];
				if (reply instanceof Error) throw reply;
				return reply ?? {};
			})),
	}) as FakeAccounts;
}
