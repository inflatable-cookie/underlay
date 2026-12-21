import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { configureAuth } from "../../src/patterns/auth";
import Page from "../../src/templates/SystemScheduledTaskDetailPage.svelte";

vi.mock("../../src/runtime/feedback", async (original) => ({ ...(await original()), useToasts: () => ({ push: vi.fn() }) }));

const task = (id: string) => ({ id, name: `task_${id}`, schedule: "0 0 * * * *", jobType: "test", enabled: true });
const job = (id: string) => ({ id, status: "succeeded", attempts: 1, maxAttempts: 3, createdAt: "2026-12-19T12:00:00Z" });

beforeEach(() => configureAuth({ getToken: () => "token", onRefresh: async () => "token", getAuthLoading: () => false, getCurrentUser: () => ({ id: "admin" }) as never }));

async function openRuns(props: Record<string, unknown>) {
  const view = render(Page, { id: "a", dataLoader: async (id: string) => task(id), ...props } as never);
  await fireEvent.click(await screen.findByRole("tab", { name: "Job runs" }));
  return view;
}

describe("scheduled task job runs", () => {
  const pause = () => new Promise((resolve) => setTimeout(resolve, 50));
  const refresh = async () => {
    await fireEvent.click(screen.getByRole("button", { name: "Task actions" }));
    await fireEvent.click(await screen.findByText("Refresh"));
  };

  it("retains the three-argument loader contract and displays a total", async () => {
    const loader = vi.fn(async () => ({ data: [job("a")], total: 12 }));
    await openRuns({ jobRunsLoader: loader });
    expect(await screen.findByText("Showing 1 of 12")).toBeTruthy();
    expect(loader.mock.calls[0]).toHaveLength(3);
  });

  it("uses the custom row href", async () => {
    const navigate = vi.fn();
    await openRuns({ jobRunsLoader: async () => [job("a/b")], jobHref: (id: string) => `/custom/${id}`, navigate });
    await fireEvent.click(await screen.findByText("succeeded"));
    expect(navigate).toHaveBeenCalledWith("/custom/a/b");
  });

  it("paginates and retries a failed page", async () => {
    const loader = vi.fn(async (_task, _fetch, _token, pagination) => {
      if (pagination.page === 2 && loader.mock.calls.length === 2) throw new Error("Page failed");
      return { data: [job(String(pagination.page))], total: 2 };
    });
    await openRuns({ jobRunsLoader: loader, jobRunsPageSize: 1 });
    await screen.findByText("2 job runs");
    await fireEvent.click(screen.getByRole("button", { name: /next/i }));
    expect(await screen.findByText("Page failed")).toBeTruthy();
    await fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(loader).toHaveBeenCalledTimes(3));
    expect(loader.mock.calls[2][3]).toEqual({ page: 2, limit: 1 });
  });
  it("prefers navigateToJob over jobHref", async () => {
    const navigate = vi.fn();
    const navigateToJob = vi.fn();
    await openRuns({ jobRunsLoader: async () => [job("a")], jobHref: () => "/custom", navigate, navigateToJob });
    await fireEvent.click(await screen.findByText("succeeded"));
    expect(navigateToJob).toHaveBeenCalledWith(job("a"));
    expect(navigate).not.toHaveBeenCalled();
  });

  it.each([[undefined, "/system/jobs/a%2Fb"], [(id: string) => `/custom/${id}`, "/custom/a/b"]])("routes triggered jobs", async (jobHref, expected) => {
    const navigate = vi.fn();
    render(Page, { id: "a", dataLoader: async (id: string) => task(id), triggerAction: async () => ({ jobId: "a/b" }), navigate, ...(jobHref ? { jobHref } : {}) } as never);
    await fireEvent.click(await screen.findByRole("button", { name: "Task actions" }));
    await fireEvent.click(await screen.findByText("Trigger now"));
    await waitFor(() => expect(navigate).toHaveBeenCalledWith(expected));
  });

  it("uses hasMore to navigate forwards and back", async () => {
    const loader = vi.fn(async (_task, _fetch, _token, pagination) => ({ data: [job(String(pagination.page))], hasMore: pagination.page === 1 }));
    await openRuns({ jobRunsLoader: loader, jobRunsPageSize: 1 });
    await fireEvent.click(await screen.findByRole("button", { name: /next/i }));
    await waitFor(() => expect(loader).toHaveBeenCalledTimes(2));
    await fireEvent.click(screen.getByRole("button", { name: /previous/i }));
    await waitFor(() => expect(loader).toHaveBeenCalledTimes(3));
    expect(loader.mock.calls[2][3]).toEqual({ page: 1, limit: 1 });
  });

  it("ignores a late page and resets paging on task change", async () => {
    let settlePage: ((value: { data: ReturnType<typeof job>[]; total: number }) => void) | undefined;
    const loader = vi.fn((currentTask, _fetch, _token, pagination) => {
      if (currentTask.id === "a" && pagination.page === 2) return new Promise<{ data: ReturnType<typeof job>[]; total: number }>((resolve) => { settlePage = resolve; });
      return Promise.resolve({ data: [job(currentTask.id)], total: 2 });
    });
    const view = await openRuns({ jobRunsLoader: loader, jobRunsPageSize: 1 });
    await screen.findByText("2 job runs");
    await fireEvent.click(screen.getByRole("button", { name: /next/i }));
    await waitFor(() => expect(settlePage).toBeDefined());
    await view.rerender({ id: "b" } as never);
    await fireEvent.click(await screen.findByRole("tab", { name: "Job runs" }));
    await waitFor(() => expect(loader).toHaveBeenCalledTimes(3));
    expect(loader.mock.calls[2][3]).toEqual({ page: 1, limit: 1 });
    settlePage?.({ data: [job("old")], total: 100 });
    await waitFor(() => expect(screen.getByText("2 job runs")).toBeTruthy());
    expect(screen.queryByText("100 job runs")).toBeNull();
  });

  it("does not show an empty state after an initial failure", async () => {
    await openRuns({ jobRunsLoader: async () => { throw new Error("Unavailable"); } });
    expect(await screen.findByText("Unavailable")).toBeTruthy();
    expect(screen.queryByText("No job runs found for this task")).toBeNull();
  });

  it("keeps hasMore controls while returning to a failed previous page", async () => {
    let rejectPage: (error: Error) => void = () => {};
    const loader = vi.fn((_task, _fetch, _token, pagination) => {
      if (loader.mock.calls.length === 3) return new Promise((_resolve, reject) => { rejectPage = reject; });
      return Promise.resolve({ data: [job(String(pagination.page))], hasMore: pagination.page === 1 });
    });
    await openRuns({ jobRunsLoader: loader, jobRunsPageSize: 1 });
    await fireEvent.click(await screen.findByRole("button", { name: /next/i }));
    await waitFor(() => expect(loader).toHaveBeenCalledTimes(2));
    await fireEvent.click(screen.getByRole("button", { name: /previous/i }));
    expect(screen.getByRole("navigation", { name: "Job runs pagination" })).toBeTruthy();
    rejectPage(new Error("Failed previous"));
    await screen.findByText("Failed previous");
    expect(screen.getByRole("navigation", { name: "Job runs pagination" })).toBeTruthy();
  });

  it("ignores a late page that a refresh has overtaken", async () => {
    let settle: (value: { data: ReturnType<typeof job>[]; total: number }) => void = () => {};
    const loader = vi.fn((_task, _fetch, _token, pagination) => {
      if (pagination.page === 2) return new Promise<{ data: ReturnType<typeof job>[]; total: number }>((resolve) => { settle = resolve; });
      return Promise.resolve({ data: [job("first")], total: 2 });
    });
    await openRuns({ jobRunsLoader: loader, jobRunsPageSize: 1 });
    await screen.findByText("2 job runs");
    await fireEvent.click(screen.getByRole("button", { name: /next/i }));
    await refresh();
    await waitFor(() => expect(loader).toHaveBeenCalledTimes(3));
    expect(loader.mock.calls[2][3]).toEqual({ page: 1, limit: 1 });
    settle({ data: [job("old")], total: 100 });
    await waitFor(() => expect(screen.getByText("2 job runs")).toBeTruthy());
    expect(screen.queryByText("100 job runs")).toBeNull();
  });

  it("refreshes the current page and falls back when it vanishes", async () => {
    let total = 2;
    const loader = vi.fn(async (_task, _fetch, _token, pagination) => ({ data: pagination.page <= total ? [job(String(pagination.page))] : [], total }));
    await openRuns({ jobRunsLoader: loader, jobRunsPageSize: 1 });
    await screen.findByText("2 job runs");
    await fireEvent.click(screen.getByRole("button", { name: /next/i }));
    await waitFor(() => expect(loader).toHaveBeenCalledTimes(2));
    total = 1;
    await fireEvent.click(screen.getByRole("button", { name: "Task actions" }));
    await fireEvent.click(await screen.findByText("Refresh"));
    await waitFor(() => expect(loader.mock.calls.some((call, index) => index >= 2 && call[3].page === 1)).toBe(true));
    expect(loader.mock.calls[2][3]).toEqual({ page: 2, limit: 1 });
    expect(await screen.findByText("1 job run")).toBeTruthy();
  });

  it("navigates both ways using a total", async () => {
    const loader = vi.fn(async (_task, _fetch, _token, pagination) => ({ data: [job(String(pagination.page))], total: 2 }));
    await openRuns({ jobRunsLoader: loader, jobRunsPageSize: 1 });
    await screen.findByText("2 job runs");
    await fireEvent.click(screen.getByRole("button", { name: /next/i }));
    await waitFor(() => expect(loader).toHaveBeenCalledTimes(2));
    await fireEvent.click(screen.getByRole("button", { name: /previous/i }));
    await waitFor(() => expect(loader).toHaveBeenCalledTimes(3));
    expect(loader.mock.calls[2][3]).toEqual({ page: 1, limit: 1 });
  });

  it("makes one request for a failing load until the user retries", async () => {
    const loader = vi.fn(async () => { throw new Error("Forbidden"); });
    await openRuns({ jobRunsLoader: loader });
    await screen.findByText("Forbidden");
    await pause();
    expect(loader).toHaveBeenCalledTimes(1);
    await fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await pause();
    expect(loader).toHaveBeenCalledTimes(2);
    expect(screen.getByText("Forbidden")).toBeTruthy();
  });

  it.each(["succeeds", "fails"])("reads the runs once per refresh when a slow task detail follows and the read %s", async (outcome) => {
    let finishDetail: (() => void) | undefined;
    let details = 0;
    const dataLoader = (id: string) => ++details === 1 ? Promise.resolve(task(id)) : new Promise((resolve) => { finishDetail = () => resolve(task(id)); });
    const loader = vi.fn(async () => {
      if (loader.mock.calls.length > 1 && outcome === "fails") throw new Error("Forbidden");
      return [job("a")];
    });
    await openRuns({ dataLoader, jobRunsLoader: loader });
    await screen.findByText("succeeded");
    await refresh();
    await waitFor(() => expect(finishDetail).toBeDefined());
    await pause();
    finishDetail?.();
    await pause();
    expect(details).toBe(2);
    expect(loader).toHaveBeenCalledTimes(2);
  });

  it("reloads the runs when the tab reopens after a refresh elsewhere", async () => {
    const loader = vi.fn(async () => [job("a")]);
    await openRuns({ jobRunsLoader: loader });
    await screen.findByText("succeeded");
    await fireEvent.click(screen.getByRole("tab", { name: "Details" }));
    await refresh();
    await pause();
    expect(loader).toHaveBeenCalledTimes(1);
    await fireEvent.click(screen.getByRole("tab", { name: "Job runs" }));
    await waitFor(() => expect(loader).toHaveBeenCalledTimes(2));
  });

  it("keeps the page number with the rows while another page loads, fails and is retried", async () => {
    const settlers: Array<{ resolve: (value: unknown) => void; reject: (error: Error) => void }> = [];
    const page = (number: number) => ({ data: [job(`run-${number}`)], total: 2 });
    const loader = vi.fn((_task, _fetch, _token, pagination) => pagination.page === 1
      ? Promise.resolve(page(1))
      : new Promise((resolve, reject) => settlers.push({ resolve, reject })));
    const navigateToJob = vi.fn();
    await openRuns({ jobRunsLoader: loader, jobRunsPageSize: 1, navigateToJob });
    await screen.findByText("2 job runs");

    const previous = () => screen.getByRole<HTMLButtonElement>("button", { name: /previous/i });
    const next = () => screen.getByRole<HTMLButtonElement>("button", { name: /next/i });
    const expectPage = async (number: number) => {
      expect([previous().disabled, next().disabled]).toEqual([number === 1, number === 2]);
      navigateToJob.mockClear();
      await fireEvent.click(screen.getByText("succeeded"));
      expect(navigateToJob.mock.calls.map(([run]) => run.id)).toEqual([`run-${number}`]);
    };

    await expectPage(1);
    await fireEvent.click(next());
    await waitFor(() => expect(settlers).toHaveLength(1));
    await expectPage(1);
    settlers[0].reject(new Error("Forbidden"));
    await screen.findByText("Forbidden");
    await expectPage(1);
    await fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(settlers).toHaveLength(2));
    expect(loader.mock.calls.at(-1)?.[3]).toEqual({ page: 2, limit: 1 });
    await expectPage(1);
    settlers[1].resolve(page(2));
    await waitFor(() => expect(next().disabled).toBe(true));
    await expectPage(2);
    expect(screen.queryByText("Forbidden")).toBeNull();
  });
});
