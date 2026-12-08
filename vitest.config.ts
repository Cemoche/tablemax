import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  test: {
    environment: "jsdom",
    setupFiles: ["./src/test/setup.ts"],
    passWithNoTests: true,
    include: ["src/**/*.test.{ts,tsx}", "scripts/**/*.test.mjs"],
    // A hang detector, not a speed check (#58). On a loaded machine (several runs in
    // parallel, load average 20+) ordinary UI tests take 4 to 9 s, so the 5 s default failed
    // tests that pass alone. Slow tests stay visible: the report lists every test over
    // 300 ms (slowTestThreshold) with its time.
    testTimeout: 30_000,
  },
});
