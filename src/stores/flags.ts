import { create } from "zustand";
import type { AppFlags } from "../lib/types";

/**
 * The experimental features of the running app (`TABLEMAX_EXPERIMENTAL`, flags.rs), for the
 * components App does not render itself. All off until App has asked the backend
 * (`ipc.appFlags`): an experimental feature never shows by mistake.
 */
export const useFlags = create<AppFlags>(() => ({ mongodb: false, sqlserver: false, redis: false, clickhouse: false }));
