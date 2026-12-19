import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { RootErrorBoundary } from "./features/chrome/RootErrorBoundary";
// Bundled data font (OFL, license shipped as licenses/JetBrainsMono-OFL.txt, see
// vite.config.ts): regular and medium, plus the regular italic (NULL / DEFAULT placeholders in
// the grid), Latin subsets only. Nothing loads from the network.
import "@fontsource/jetbrains-mono/latin-400.css";
import "@fontsource/jetbrains-mono/latin-ext-400.css";
import "@fontsource/jetbrains-mono/latin-500.css";
import "@fontsource/jetbrains-mono/latin-ext-500.css";
import "@fontsource/jetbrains-mono/latin-400-italic.css";
import "@fontsource/jetbrains-mono/latin-ext-400-italic.css";
import "./index.css";
import { pageReady } from "./lib/pageLoad";
import { applyRememberedTheme } from "./lib/theme";
import { useSettings } from "./stores/settings";

// First of all, this page load tells the backend (#695): what it still holds for this window was
// opened by a page that is gone (a reload) and is closed. Workspace opens wait for it.
void pageReady();

// The theme shown last time, before anything renders (no frame of the OS theme, #53); then
// the saved settings, which win. Changes made before they arrive wait for them.
applyRememberedTheme();
void useSettings.getState().load();

// RootErrorBoundary: a render error anywhere in the app (portals included) shows a panel with
// Reload window and Close window instead of an empty frameless window (#581).
ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <RootErrorBoundary>
      <App />
    </RootErrorBoundary>
  </React.StrictMode>,
);
