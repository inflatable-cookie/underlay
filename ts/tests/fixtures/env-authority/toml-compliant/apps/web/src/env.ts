import { ACME_PUBLIC_ORIGIN } from "$env/static/public";

export function readOrigin(): string {
	const mode = import.meta.env.MODE;
	const nodeEnv = process.env.NODE_ENV;
	return `${mode}:${nodeEnv}:${ACME_PUBLIC_ORIGIN}`;
}
