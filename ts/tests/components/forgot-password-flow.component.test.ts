// @vitest-environment jsdom
import { beforeEach, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/svelte";
import ForgotPasswordFlow from "../../src/patterns/auth-workflows/ForgotPasswordFlow.svelte";
import { PasswordReset } from "../../src/runtime/accounts/in-session";

beforeEach(() => sessionStorage.clear());

it("passes the trimmed address to the shared reset flow", async () => {
	const resetStart = vi.fn(async () => ({ attempt_id: "attempt" }));
	const flow = new PasswordReset({ resetStart } as any);
	render(ForgotPasswordFlow, { flow, fetchRequirements: vi.fn(async () => ({}) as any) });
	const email = screen.getByLabelText(/^Email/) as HTMLInputElement;
	await fireEvent.input(email, { target: { value: "  person@example.com  " } });
	await fireEvent.submit(email.closest("form")!);
	expect(resetStart).toHaveBeenCalledWith({ email: "person@example.com" }, expect.anything());
});

it("uses a scoped email id and sanitizes the login link", () => {
	const flow = new PasswordReset({} as any);
	render(ForgotPasswordFlow, {
		flow,
		fetchRequirements: vi.fn(async () => ({}) as any),
		loginHref: "javascript:alert(1)",
	});
	expect((screen.getByLabelText(/^Email/) as HTMLInputElement).id).not.toBe(
		"forgot-password-email",
	);
	expect(screen.getByRole("link", { name: "Back to login" }).getAttribute("href")).toBe("/login");
});

it("ignores a second submit and tolerates unmount during a request", async () => {
	let release!: (value: { attempt_id: string }) => void;
	const resetStart = vi.fn(
		() =>
			new Promise<{ attempt_id: string }>((resolve) => {
				release = resolve;
			}),
	);
	const flow = new PasswordReset({ resetStart } as any);
	const { unmount } = render(ForgotPasswordFlow, {
		flow,
		fetchRequirements: vi.fn(async () => ({}) as any),
	});
	const email = screen.getByLabelText(/^Email/) as HTMLInputElement;
	await fireEvent.input(email, { target: { value: "person@example.com" } });
	const form = email.closest("form")!;
	await fireEvent.submit(form);
	await fireEvent.submit(form);
	expect(resetStart).toHaveBeenCalledTimes(1);
	unmount();
	release({ attempt_id: "attempt" });
	await vi.waitFor(() => expect(document.body.textContent?.trim()).toBe(""));
});
