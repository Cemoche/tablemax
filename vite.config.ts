import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import process from "node:process";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname } from "node:path";
import { fileURLToPath } from "node:url";
import type { Plugin } from "vite";
import { inNestedCheckout } from "./scripts/vite-watch.mjs";

/**
 * Ships the OFL license of the bundled JetBrains Mono (imported in src/main.tsx) next to
 * the font files: dist/licenses/JetBrainsMono-OFL.txt, embedded in the app with dist/.
 */
function fontLicense(): Plugin {
  const require = createRequire(import.meta.url);
  return {
    name: "tablemax-font-license",
    apply: "build",
    generateBundle() {
      this.emitFile({
        type: "asset",
        fileName: "licenses/JetBrainsMono-OFL.txt",
        source: readFileSync(require.resolve("@fontsource/jetbrains-mono/LICENSE"), "utf8"),
      });
    },
  };
}

/**
 * Drops the `.woff` fallback of the fontsource stylesheets: the webviews TableMax runs in
 * (WebKitGTK, WebView2, WKWebView) all read woff2, so the woff files only add ~75 kB (#157).
 */
function woff2Only(): Plugin {
  return {
    name: "tablemax-woff2-only",
    enforce: "pre",
    transform(code, id) {
      if (!/[\\/]@fontsource[\\/].*\.css(\?|$)/.test(id)) return null;
      return {
        code: code.replace(/,\s*url\([^)]*\.woff\)\s*format\((['"])woff\1\)/g, ""),
        map: null,
      };
    },
  };
}

const host = process.env.TAURI_DEV_HOST;
/** The checkout this config belongs to: the main one, or a worktree. */
const root = dirname(fileURLToPath(import.meta.url));

// https://vite.dev/config/
export default defineConfig(() => ({
  plugins: [react(), tailwindcss(), fontLicense(), woff2Only()],

  // Do not obscure Rust errors
  clearScreen: false,
  // Tauri expects a fixed port
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host ? { protocol: "ws", host, port: 1421 } : undefined,
    // Other checkouts live inside the repository (CLAUDE.md, one worktree per issue): their
    // builds write dist/ and must not reload this dev server (#95). Only those nested in this
    // checkout: run from a worktree, the server still reloads on its own files (#608). Vite
    // keeps its defaults.
    watch: { ignored: ["**/src-tauri/**", (file: string) => inNestedCheckout(root, file)] },
  },
}));
