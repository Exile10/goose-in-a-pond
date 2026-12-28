/** Cameras sub-screen wired to the Pond's own cameras, GET /vision/status. */
import { test, expect } from "@playwright/test";
import type { Page } from "@playwright/test";
import { navigateTo } from "./helpers/nav";

function camera(id: string, more: object = {}) {
  return {
    id, main: false, connected: true, state: "running", source: null, source_kind: "usb",
    fps: 10, measured_fps: 10, capture: "v4l2", last_frame_at: new Date().toISOString(),
    last_event_at: null, last_error: null, restarts: 0, ...more,
  };
}

const PORCH = camera("porch", { main: true });
const UNPLUGGED = camera("driveway", {
  connected: false,
  state: "disconnected",
  last_frame_at: new Date(Date.now() - 2 * 3600_000).toISOString(),
});

async function setupCamerasRoutes(
  page: Page,
  read: () => object[] | null, // null = 500 error
) {
  // ── App bootstrap routes ──
  await page.route("**/api/v1/health", (r) =>
    r.fulfill({ json: { status: "ok", version: "test" } }),
  );
  await page.route("**/api/v1/handshake", (r) =>
    r.fulfill({ json: { token: "e2e-test-token", session_id: "e2e-session" } }),
  );
  await page.route("**/api/v1/onboard/status", (r) =>
    r.fulfill({ json: { onboarded: true, current_step: "Completed", steps_completed: 9, total_steps: 9 } }),
  );
  await page.route("**/api/v1/onboard/complete", (r) =>
    r.fulfill({ json: { status: "completed" } }),
  );
  await page.route("**/api/v1/settings", (r) =>
    r.fulfill({
      json: {
        assistant_name: "Pond",
        user_name: "Jerry",
        chat_provider: "llamafile",
        chat_model: "llama3.2",
        agent_memory_inject: false,
        prompt_style: "balanced",
        llm_temperature: 0.7,
        llm_max_tokens: 1024,
      },
    }),
  );
  await page.route("**/api/v1/schedules",             (r) => r.fulfill({ json: [] }));
  await page.route("**/api/v1/sessions",              (r) => r.fulfill({ json: { sessions: [] } }));
  await page.route("**/api/v1/sessions/*/messages",   (r) => r.fulfill({ json: { messages: [] } }));
  await page.route("**/api/v1/memories",              (r) => r.fulfill({ json: [] }));
  await page.route("**/api/v1/skills",                (r) => r.fulfill({ json: [] }));
  await page.route("**/api/v1/prompts",               (r) => r.fulfill({ json: [] }));
  await page.route("**/api/v1/prompts/**",            (r) =>
    r.fulfill({ json: { name: "balanced", content: "You are a helpful assistant.", is_system: true } }),
  );
  await page.route("**/api/v1/agent/extras",          (r) => r.fulfill({ json: [] }));
  await page.route("**/api/v1/agent/tools",           (r) => r.fulfill({ json: [] }));
  await page.route("**/api/v1/recipes",               (r) => r.fulfill({ json: [] }));
  await page.route("**/api/v1/transcribe",            (r) => r.fulfill({ json: { text: "" } }));
  await page.route("**/api/v1/chat/stream", (r) =>
    r.fulfill({ status: 200, headers: { "Content-Type": "text/event-stream" }, body: 'data: {"done":true}\n\n' }),
  );
  await page.route("**/api/v1/tts",                   (r) => r.fulfill({ status: 503, json: { error: "off" } }));
  await page.route("**/api/v1/profiles",              (r) => r.fulfill({ json: { profiles: [] } }));
  await page.route("**/api/v1/extensions",            (r) => r.fulfill({ json: { extensions: [] } }));
  await page.route("**/api/v1/extensions/**",         (r) => r.fulfill({ json: { status: "ok" } }));
  await page.route("**/api/v1/marketplace",           (r) => r.fulfill({ json: { extensions: [] } }));
  await page.route("**/api/v1/marketplace/*/install", (r) => r.fulfill({ status: 201, json: {} }));
  await page.route("**/api/v1/secrets/**",            (r) => r.fulfill({ json: { keys: [] } }));
  await page.route("**/api/v1/logs",                  (r) => r.fulfill({ json: [] }));
  await page.route("**/api/v1/usage",                 (r) => r.fulfill({ json: { total_tokens: 0, session_count: 0 } }));
  await page.route("**/api/v1/oauth/**",              (r) => r.fulfill({ json: {} }));
  await page.route("**/api/v1/models/memory-status",  (r) =>
    r.fulfill({ json: { total_mb: 8192, available_for_llm_mb: 4096, loaded_model: null } }),
  );
  await page.route("**/api/v1/models/download/progress", (r) => r.fulfill({ json: { downloads: [] } }));
  await page.route("**/api/v1/models/ollama",         (r) => r.fulfill({ json: { models: [] } }));
  await page.route("**/api/v1/models/capabilities",   (r) =>
    r.fulfill({ json: { thinking: false, vision: false, audio_input: false, context_window_tokens: 4096, structured_output: false } }),
  );
  await page.route("**/api/v1/models/*/*/activate",   (r) => r.fulfill({ status: 204, body: "" }));
  await page.route("**/api/v1/models/scan",           (r) => r.fulfill({ json: { found: 0 } }));
  await page.route("**/api/v1/models/active-roles",   (r) =>
    r.fulfill({ json: { chat: null, tool: null, asr: null, tts: null, embedding: null } }),
  );
  await page.route("**/api/v1/models",                (r) =>
    r.fulfill({ json: { gguf: [], llamafile: [], whisper: [], tts: [], ollama: [], embedding: [] } }),
  );

  // Registered last, so it wins over any broader route.
  await page.route("**/api/v1/vision/status", (r) => {
    const cameras = read();
    return cameras === null
      ? r.fulfill({ status: 500, json: { error: "internal server error" } })
      : r.fulfill({ json: { cameras_enabled: true, vision_enabled: true, cameras } });
  });
}

async function goToCamerasScreen(page: Page) {
  await page.addInitScript(() => {
    localStorage.setItem("giap-section", "hub");
    localStorage.setItem("giap-force-hub", "1");
    localStorage.setItem("goosehub_route", "home");
  });
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/");
  await page.waitForSelector(".ghub", { timeout: 10_000 });
  // The hub's icon rail is gone; Settings now lives in the drawer.
  await navigateTo(page, "Settings");
  await page.waitForSelector(".set", { timeout: 5_000 });
  await page.getByRole("button", { name: /^Cameras$/ }).first().click();
  await page.waitForTimeout(600);
}

test.describe("Hub — Cameras sub-screen wiring", () => {
  test("lists the Pond's cameras, and offers only a connected one for viewing", async ({ page }) => {
    await setupCamerasRoutes(page, () => [PORCH, UNPLUGGED]);
    await goToCamerasScreen(page);

    const rows = page.locator(".devlist .srow");
    await expect(rows).toHaveCount(2, { timeout: 5_000 });
    await expect(rows.filter({ hasText: "porch" })).toContainText("Live");
    await expect(rows.filter({ hasText: "driveway" })).toContainText("Disconnected");
    await expect(page.getByRole("button", { name: "View porch" })).toBeVisible();
    await expect(page.getByRole("button", { name: "View driveway" })).toHaveCount(0);
    await expect(page.getByText("1 camera connected")).toBeVisible();
  });

  test("a camera plugged in while the page is open appears by itself", async ({ page }) => {
    let cameras: object[] = [PORCH];
    await setupCamerasRoutes(page, () => cameras);
    await goToCamerasScreen(page);
    await expect(page.locator(".devlist .srow")).toHaveCount(1, { timeout: 5_000 });

    cameras = [PORCH, camera("desk")];
    await expect(page.getByRole("button", { name: "View desk" })).toBeVisible({ timeout: 8_000 });
  });

  test("says the cameras could not be read, and invents none, when the API fails", async ({ page }) => {
    await setupCamerasRoutes(page, () => null);
    await goToCamerasScreen(page);

    await expect(page.getByText(/could not reach your pond's cameras/i)).toBeVisible({ timeout: 5_000 });
    await expect(page.locator(".devlist .srow")).toHaveCount(0);
  });

  test("says so when no camera is set up", async ({ page }) => {
    await setupCamerasRoutes(page, () => []);
    await goToCamerasScreen(page);

    await expect(page.getByText(/no camera is set up/i)).toBeVisible({ timeout: 5_000 });
  });
});
