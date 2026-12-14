import { defineConfig, devices } from "@playwright/test";
import process from "node:process";

/**
 * Layout suite (#590): the built frontend (`dist/`, from `vite build`) served by
 * `vite preview`, driven in Chromium with a fake Tauri backend, checked for geometry only
 * (no screenshot is compared). Run it with `pnpm test:layout` (builds first).
 *
 * Results go under `target/layout/` at the repository root (gitignored with `target/`).
 */
const PORT = 4179;

export default defineConfig({
  testDir: ".",
  testMatch: "*.spec.ts",
  outputDir: "../../target/layout/results",
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  retries: 0,
  workers: process.env.CI ? 4 : 2,
  timeout: 60_000,
  reporter: process.env.CI
    ? [["list"], ["html", { outputFolder: "../../target/layout/report", open: "never" }]]
    : [["list"]],
  use: {
    ...devices["Desktop Chrome"],
    baseURL: `http://127.0.0.1:${PORT}`,
    reducedMotion: "reduce",
    colorScheme: "light",
    locale: "en-US",
    timezoneId: "UTC",
    trace: "retain-on-failure",
  },
  projects: [{ name: "chromium", use: { browserName: "chromium" } }],
  webServer: {
    // The production build as it ships; nothing of tests/layout is in it.
    command: `pnpm exec vite preview --host 127.0.0.1 --port ${PORT} --strictPort`,
    cwd: "../..",
    url: `http://127.0.0.1:${PORT}`,
    reuseExistingServer: !process.env.CI,
    timeout: 30_000,
  },
});
