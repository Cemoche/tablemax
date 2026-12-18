import { create } from "zustand";
import type { AppFlags } from "../lib/types";

/**
 * The experimental features of the running app (`TABLEMAX_EXPERIMENTAL`, flags.rs), for the
 * components App does not render itself. All off until App has asked the backend
 * (`ipc.appFlags`): an experimental feature never shows by mistake. MongoDB is not one since
 * #76: it is in every build.
 */
export const useFlags = create<AppFlags>(() => ({ sqlserver: false, redis: false, clickhouse: false }));
