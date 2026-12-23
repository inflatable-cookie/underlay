import {
	createSerializedAutosave,
	type SerializedAutosave,
	type SerializedAutosaveOptions,
} from "@inflatable-cookie/underlay/runtime/forms";

interface DraftAnswer {
	answer: string | null;
	requestKey: string;
}

const options: SerializedAutosaveOptions = {
	skipInitialSnapshot: false,
	isUncertainFailure: (error, isRetry) => {
		if (isRetry) return true;
		return !(error instanceof Error && error.message === "refused");
	},
	provesNotCommitted: (error) => error instanceof Error && error.message === "invalid",
	haltsOn: (error) => error instanceof Error && error.message === "conflict",
	onError: () => undefined,
};

export const autosave: SerializedAutosave<DraftAnswer> = createSerializedAutosave<DraftAnswer>(
	async () => undefined,
	400,
	options,
);

export async function runRoundTrip(value: DraftAnswer): Promise<boolean> {
	autosave.queue(value);
	await autosave.flush();
	const held = autosave.held();
	if (held) {
		await autosave.resume(held.value);
	} else {
		autosave.drop();
	}
	autosave.stop();
	return autosave.hasPending();
}
