let bypassCount = 0;

/**
 * Run a forced navigation, such as a session-expiry redirect, without asking
 * the user to discard work. Return the navigation promise from the callback.
 */
export async function withoutUnsavedChangesPrompt<T>(navigate: () => T): Promise<Awaited<T>> {
	bypassCount++;
	try {
		return await navigate();
	} finally {
		bypassCount--;
	}
}

export function isUnsavedChangesPromptBypassed(): boolean {
	return bypassCount > 0;
}
