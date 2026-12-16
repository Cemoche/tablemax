import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { strings } from "../../lib/strings";
import { useSessionSkipped } from "../../stores/session";
import { SessionSkippedNotice } from "./SessionSkippedNotice";

vi.mock("../../lib/ipc");

beforeEach(() => {
  useSessionSkipped.setState({ skipped: false });
});
afterEach(cleanup);

test("session_skipped_notice_says_nothing_is_saved_and_offers_to_save_this_window_instead", async () => {
  render(<SessionSkippedNotice />);
  expect(screen.queryByText(strings.sessionSkipped.notice)).toBeNull();
  act(() => useSessionSkipped.setState({ skipped: true }));
  expect(await screen.findByText(strings.sessionSkipped.notice)).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: strings.sessionSkipped.saveThisWindow }));
  expect(useSessionSkipped.getState().skipped).toBe(false);
  expect(screen.queryByText(strings.sessionSkipped.notice)).toBeNull();
});
