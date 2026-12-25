// @vitest-environment jsdom
import { expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/svelte";
import LoginPage from "../../src/patterns/auth-workflows/LoginPage.svelte";
import { SignIn } from "../../src/runtime/accounts/sign-in";

it("validates credentials before passing them to the shared flow", async () => {
	const flow = new SignIn({} as any);
	const password = vi.spyOn(flow, "password").mockResolvedValue();
	render(LoginPage, { flow });
	const form = screen.getByRole("button", { name: "Log in" }).closest("form")!;
	await fireEvent.submit(form);
	expect(screen.getByRole("alert").textContent).toContain("Email and password are required");
	await fireEvent.input(screen.getByLabelText(/^Email/), {
		target: { value: "  person@example.com  " },
	});
	await fireEvent.input(screen.getByLabelText(/^Password/), {
		target: { value: "  secret-pass  " },
	});
	await fireEvent.submit(form);
	expect(password).toHaveBeenCalledWith("person@example.com", "  secret-pass  ");
});
