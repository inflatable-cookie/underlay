// @vitest-environment jsdom
import { render, screen } from "@testing-library/svelte";
import { describe, expect, it } from "vitest";
import ContentCard from "../../src/nightfire/ContentCard.svelte";

describe("nightfire/ContentCard.svelte", () => {
	it("shows the title and empty message when there is no value", () => {
		render(ContentCard, { title: "Notes", value: null, emptyMessage: "Nothing here." });

		expect(screen.getByRole("heading", { name: "Notes" })).toBeTruthy();
		expect(screen.getByText("Nothing here.")).toBeTruthy();
	});

	it("renders markdown content when a value is given", () => {
		render(ContentCard, { title: "Notes", value: "Hello from markdown", markdown: true });

		expect(screen.getByText("Hello from markdown")).toBeTruthy();
	});
});
