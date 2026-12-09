import { render } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { TabErrorBoundary } from "../features/workspace/TabErrorBoundary";
import { assertNoUnexpectedTabFailure, expectTabFailure } from "./tabFailures";

// setup.ts runs assertNoUnexpectedTabFailure() after every test: these tests call it themselves
// to see what it would say (it resets, so they end green).

function Throws(): never {
  throw new Error("unexpected in a tab");
}
const throwingTab = () => (
  <TabErrorBoundary workspaceId="w1" tabId="t1">
    <Throws />
  </TabErrorBoundary>
);

test("unexpected_tab_failure_fails_the_test: a tab that throws without the test saying so makes it red", () => {
  render(throwingTab());
  expect(() => assertNoUnexpectedTabFailure()).toThrow(/TabErrorBoundary caught it.*unexpected in a tab/);
});

test("expected_tab_failure_passes: expectTabFailure() lets a test show the panel on purpose", () => {
  expectTabFailure();
  render(throwingTab());
  expect(() => assertNoUnexpectedTabFailure()).not.toThrow();
});

test("mocked_console_error_passes: a test that replaced console.error handles the log itself", () => {
  const spy = vi.spyOn(console, "error").mockImplementation(() => {});
  render(throwingTab());
  spy.mockRestore();
  expect(() => assertNoUnexpectedTabFailure()).not.toThrow();
});
