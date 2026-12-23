/** Send feedback: what the link to GitHub carries is what the screen showed, and nothing leaves before the tap. */
import { test, expect } from "@playwright/test";
import { mockAllApiRoutes } from "./helpers/api-mocks";
import { navigateTo } from "./helpers/nav";

const ERROR_LINE = {
  id: 1,
  timestamp: "2026-12-23T08:00:00Z",
  level: "ERROR",
  source: "pond_server::schedule_executors",
  message: "Scheduled task 'Wake Amina for school' failed: connection refused (http://192.168.1.10:8080/x?token=abc)",
  metadata: null,
};

test.describe("Send feedback", () => {
  test.beforeEach(async ({ page, context }) => {
    await mockAllApiRoutes(page);
    await page.route("**/api/v1/logs*", (r) => r.fulfill({ json: [ERROR_LINE] }));
    // Never the real GitHub.
    await context.route("https://github.com/**", (r) => r.fulfill({ contentType: "text/html", body: "<title>form</title>" }));
  });

  test("opens the form with exactly what the preview shows", async ({ page, context }) => {
    const toGitHub: string[] = [];
    context.on("request", (r) => {
      if (r.url().startsWith("https://github.com/")) toGitHub.push(r.url());
    });
    await page.goto("/");
    await navigateTo(page, "Settings");
    await page.getByRole("button", { name: "Send feedback" }).click();
    await page.getByLabel("What happened, and what you expected").fill("The lamp stays on & won't turn off");
    await page.getByLabel("Steps to reproduce").fill("1. Say \"lights off\"\n2. Wait");
    await page.getByRole("switch", { name: "Add diagnostics" }).click();

    const logs = page.locator('pre[data-param="logs"]');
    await expect(logs).toContainText("connection refused");
    await expect(logs).not.toContainText(/Amina|192\.168|token|abc/);
    const shown = Object.fromEntries(
      await page.locator("pre[data-param]").evaluateAll((all) =>
        all.map((e) => [(e as HTMLElement).dataset["param"] ?? "", e.textContent ?? ""]),
      ),
    );
    expect(toGitHub).toEqual([]);

    const [form] = await Promise.all([
      context.waitForEvent("page"),
      page.getByRole("button", { name: "Open on GitHub" }).click(),
    ]);
    await form.waitForLoadState();
    const link = new URL(form.url());
    expect(link.origin + link.pathname).toBe("https://github.com/jarida-io/goose-in-a-pond/issues/new");
    expect(Object.fromEntries(link.searchParams)).toEqual(shown);

    await expect(page.getByRole("button", { name: "I sent it" })).toBeVisible();
  });
});
