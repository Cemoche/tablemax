import { expect, test } from "vitest";
import { type MatchColumn, matchByName, matchByPosition } from "./columnMatch";

const col = (name: string, generated = false): MatchColumn => ({ name, generated });

test("by_name_ignores_case_and_spaces", () => {
  const columns = [col("id"), col("Name"), col("total")];
  expect(matchByName([" ID ", "name", "missing", "TOTAL"], columns)).toEqual(["id", "Name", null, "total"]);
});

test("by_name_takes_each_column_once", () => {
  expect(matchByName(["id", "ID"], [col("id")])).toEqual(["id", null]);
});

test("by_name_prefers_the_exact_name", () => {
  // Two columns that differ only by case: each header gets the one it names exactly.
  expect(matchByName(["Name", "name"], [col("name"), col("Name")])).toEqual(["Name", "name"]);
});

test("by_position_stops_at_shorter", () => {
  expect(matchByPosition(["x", "y", "z"], [col("a"), col("b")])).toEqual(["a", "b", null]);
  expect(matchByPosition(["x"], [col("a"), col("b"), col("c")])).toEqual(["a"]);
});

test("generated_columns_are_not_targets", () => {
  const columns = [col("id"), col("total", true), col("note")];
  expect(matchByName(["id", "total", "note"], columns)).toEqual(["id", null, "note"]);
  expect(matchByPosition(["x", "y", "z"], columns)).toEqual(["id", "note", null]);
});
