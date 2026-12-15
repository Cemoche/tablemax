/// <reference types="node" />
import { readFileSync } from "node:fs";
import { expect, test } from "vitest";
import { MAX_EXPORT_BYTES } from "./exportSteps";

test("the_byte_limit_is_the_backends", () => {
  // The backend's limit, read from its source: the two cannot drift apart unnoticed.
  const rs = readFileSync("src-tauri/src/transfer/image.rs", "utf8");
  const m = /pub const MAX_IMAGE_BYTES: usize = ([\d_ *]+);/.exec(rs);
  expect(m).not.toBeNull();
  const value = (m as RegExpExecArray)[1]
    .split("*")
    .map((part) => Number(part.trim().replace(/_/g, "")))
    .reduce((a, b) => a * b, 1);
  expect(MAX_EXPORT_BYTES).toBe(value);
});
