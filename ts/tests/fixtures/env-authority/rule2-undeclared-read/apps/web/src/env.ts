import { UNDECLARED_SVELTE } from "$env/static/private";

export function badTs(dynamicKey: string): string {
	const { ...rest } = process.env;
	const optChain = process.env?.UNDECLARED_OPTCHAIN ?? "";
	const optBracket = process.env?.["UNDECLARED_OPTCHAIN_BRACKET"] ?? "";
	const aliased = rest?.UNDECLARED_ALIAS ?? "";
	const keys = Object.keys(process.env);
	const spread = { ...Bun.env };
	return `${process.env.UNDECLARED_TS ?? ""}:${process.env[dynamicKey] ?? ""}:${UNDECLARED_SVELTE}:${optChain}:${optBracket}:${aliased}:${keys.length}:${Object.keys(spread).length}`;
}
