import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { expect, it, vi } from "vitest";
import ForgotPasswordFlow from "../../src/patterns/auth-workflows/ForgotPasswordFlow.svelte";
import LoginPage from "../../src/patterns/auth-workflows/LoginPage.svelte";
import { PasswordReset, SignIn } from "../../src/runtime/accounts";
import { fakeAccounts, refused } from "./fake-accounts";

const type = async (label: RegExp, value: string) =>
	fireEvent.input(screen.getByLabelText(label), { target: { value } });
const submit = () => fireEvent.submit(document.querySelector("form")!);

it("draws the login page from the shared sign-in", async () => {
	const accounts = fakeAccounts();
	accounts.passwordSignIn
		.mockRejectedValueOnce(refused("auth.wrong_credentials"))
		.mockResolvedValueOnce({ status: "second_factor", login_state_id: "l", choices: ["totp"] })
		.mockResolvedValueOnce({ status: "signed_in" });
	const onComplete = vi.fn();
	render(LoginPage, { flow: new SignIn(accounts), methods: ["password"], onComplete });
	await type(/^Email/, "robin@acme.example");
	await type(/^Password/, "a green bicycle");
	await submit();
	await screen.findByText("No.");
	await submit();
	await fireEvent.click(await screen.findByRole("button", { name: "Use a different account" }));
	await type(/^Password/, "a green bicycle");
	await submit();
	await waitFor(() => expect(onComplete).toHaveBeenCalledOnce());
});

it("draws the reset from the shared one", async () => {
	const accounts = fakeAccounts({ resetStart: { attempt_id: "attempt" } });
	render(ForgotPasswordFlow, {
		flow: new PasswordReset(accounts),
		fetchRequirements: vi.fn(async () => ({}) as any),
	});
	await type(/^Email/, "robin@acme.example");
	await submit();
	await screen.findByRole("button", { name: "Change email" });
	expect(accounts.resetStart).toHaveBeenCalledOnce();
});
