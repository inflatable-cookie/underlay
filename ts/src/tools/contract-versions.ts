export interface ContractVersion {
	epoch: number;
	revision: number;
}

export function field(value: unknown, ...keys: string[]): unknown {
	for (const key of keys) {
		if (typeof value !== "object" || value === null || !Object.hasOwn(value, key)) {
			return undefined;
		}
		value = Reflect.get(value, key);
	}
	return value;
}

function versionNumber(value: unknown, fieldName: string, min: number): number {
	if (typeof value !== "number" || !Number.isInteger(value) || value < min || value > 0xffffffff) {
		throw new Error(`${fieldName} must be an integer between ${min} and 4294967295.`);
	}
	return value;
}

export function contractVersion(value: unknown, label: string): ContractVersion {
	return {
		epoch: versionNumber(field(value, "epoch"), `${label}.epoch`, 1),
		revision: versionNumber(field(value, "revision"), `${label}.revision`, 0),
	};
}

export function wireRequirement(value: unknown, label: string): ContractVersion {
	return {
		epoch: versionNumber(field(value, "epoch"), `${label}.epoch`, 1),
		revision: versionNumber(field(value, "requires"), `${label}.requires`, 0),
	};
}

export function showContract({ epoch, revision }: ContractVersion): string {
	return `${epoch}.${revision}`;
}
