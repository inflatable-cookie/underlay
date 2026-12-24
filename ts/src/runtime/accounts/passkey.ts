import type {
	PasskeyAnswer,
	PasskeyChallengeReply,
	PasskeyCreated,
	PasskeyCreationReply,
} from "../../client/account-types";
import { usePasskeyAuthentication, usePasskeyRegistration } from "../../patterns/passkey.svelte";

/** Let the person pick a passkey for a challenge. */
export async function usePasskey(
	challenge: () => Promise<PasskeyChallengeReply>,
	signal: AbortSignal,
): Promise<PasskeyAnswer> {
	let challenge_id = "";
	let credential: unknown;
	const ceremony = usePasskeyAuthentication({
		async onStart() {
			const asked = await challenge();
			challenge_id = asked.challenge_id;
			return asked.options;
		},
		async onFinish(answer) {
			credential = answer;
		},
	});
	await ceremony.start({ signal });
	return { challenge_id, credential };
}

/** Let the person make a passkey. */
export async function makePasskey(
	creation: () => Promise<PasskeyCreationReply>,
	signal: AbortSignal,
	name?: string,
): Promise<PasskeyCreated> {
	let challenge_id = "";
	let credential: unknown;
	const ceremony = usePasskeyRegistration({
		async onStart() {
			const asked = await creation();
			challenge_id = asked.challenge_id;
			return asked.options;
		},
		async onFinish(made) {
			credential = made;
		},
	});
	await ceremony.start({ signal });
	return { challenge_id, credential, name };
}
