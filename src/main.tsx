import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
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
import { applyRememberedTheme } from "./lib/theme";
import { useSettings } from "./stores/settings";

// The theme shown last time, before anything renders (no frame of the OS theme, #53); then
// the saved settings, which win. Changes made before they arrive wait for them.
applyRememberedTheme();
void useSettings.getState().load();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
