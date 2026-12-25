// @vitest-environment jsdom
import { expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/svelte";
import ForgotPasswordFlow from "../../src/patterns/auth-workflows/ForgotPasswordFlow.svelte";
import { PasswordReset } from "../../src/runtime/accounts/in-session";

it("passes the trimmed address to the shared reset flow", async () => {
	const resetStart = vi.fn(async () => ({ attempt_id: "attempt" }));
	const flow = new PasswordReset({ resetStart } as any);
	render(ForgotPasswordFlow, { flow, fetchRequirements: vi.fn(async () => ({}) as any) });
	const email = screen.getByLabelText(/^Email/) as HTMLInputElement;
	await fireEvent.input(email, { target: { value: "  person@example.com  " } });
	await fireEvent.submit(email.closest("form")!);
	expect(resetStart).toHaveBeenCalledWith({ email: "person@example.com" }, expect.anything());
});
