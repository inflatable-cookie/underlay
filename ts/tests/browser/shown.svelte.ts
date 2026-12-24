import type { Flow } from "../../src/runtime/accounts";

class Shown {
	flow = $state.raw<Flow<any> | null>(null);
	who = $state("");
}
export const shown = new Shown();
