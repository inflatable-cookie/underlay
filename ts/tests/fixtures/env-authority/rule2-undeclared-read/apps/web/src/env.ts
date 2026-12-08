import { UNDECLARED_SVELTE } from "$env/static/private";

export function badTs(dynamicKey: string): string {
	return `${process.env.UNDECLARED_TS ?? ""}:${process.env[dynamicKey] ?? ""}:${UNDECLARED_SVELTE}`;
}
