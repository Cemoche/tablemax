import { act, render, screen } from "@testing-library/react";
import { renderToString } from "react-dom/server";
import { expect, test } from "vitest";
import { StatusText } from "./StatusText";

test("status_region_is_in_the_dom_before_its_text_changes", () => {
  const { rerender } = render(<StatusText text="" />);
  const region = screen.getByRole("status");
  expect(region).toHaveTextContent("");
  rerender(<StatusText text="Loading…" />);
  // The same element is filled: a region mounted together with its text is not announced.
  expect(screen.getByRole("status")).toBe(region);
  expect(region).toHaveTextContent("Loading…");
});

test("status_region_mounted_with_text_first_renders_empty", () => {
  // The first render (what is committed before the effect fills it) is the empty region.
  expect(renderToString(<StatusText text="Connecting…" />)).toBe('<p role="status"></p>');
  render(<StatusText text="Connecting…" />);
  expect(screen.getByRole("status")).toHaveTextContent("Connecting…");
});

test("status_region_without_text_takes_no_class_and_no_room", () => {
  render(<StatusText text={null} className="p-3" />);
  expect(screen.getByRole("status")).not.toHaveClass("p-3");
});

test("status_region_keeps_its_class_while_it_has_text", () => {
  render(<StatusText text="x" className="p-3" />);
  expect(screen.getByRole("status")).toHaveClass("p-3");
});

test("status_region_can_be_visually_hidden", () => {
  render(<StatusText text="Done" srOnly />);
  expect(screen.getByRole("status")).toHaveClass("sr-only");
});

test("status_region_text_change_in_act_updates", () => {
  const { rerender } = render(<StatusText text="a" />);
  act(() => rerender(<StatusText text="b" />));
  expect(screen.getByRole("status")).toHaveTextContent("b");
});
