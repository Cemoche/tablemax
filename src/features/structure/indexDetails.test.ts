import { expect, test } from "vitest";
import { indexDetails } from "./indexDetails";

test("PostgreSQL: the access method and a partial index's condition", () => {
  expect(indexDetails("CREATE UNIQUE INDEX orders_pkey ON public.orders USING btree (id)")).toEqual({
    type: "btree",
    condition: "",
  });
  expect(
    indexDetails("CREATE INDEX open_idx ON public.orders USING hash (status) WHERE (status <> 'closed'::text)"),
  ).toEqual({ type: "hash", condition: "(status <> 'closed'::text)" });
  // INCLUDE and NULLS NOT DISTINCT sit before the condition.
  expect(
    indexDetails("CREATE UNIQUE INDEX u ON t USING btree (a) INCLUDE (b) NULLS NOT DISTINCT WHERE (a > 0)"),
  ).toEqual({ type: "btree", condition: "(a > 0)" });
});

test("SQLite: no access method; the condition as written, keywords in any case", () => {
  expect(indexDetails("CREATE INDEX note_idx ON items(note) where note IS NOT NULL")).toEqual({
    type: "",
    condition: "note IS NOT NULL",
  });
  expect(indexDetails("CREATE INDEX a ON t (a)\nWHERE\n  a > 1")).toEqual({ type: "", condition: "a > 1" });
});

test("WHERE or USING inside quotes, identifiers or the column list is not the index's", () => {
  expect(indexDetails(`CREATE INDEX "where using x" ON "where"("using", (a || ' where '))`)).toEqual({
    type: "",
    condition: "",
  });
  expect(indexDetails("CREATE INDEX i ON t USING gin ((data -> 'where')) WHERE (data ? 'using')")).toEqual({
    type: "gin",
    condition: "(data ? 'using')",
  });
});

test("no definition (MySQL, SQLite automatic indexes): nothing to show", () => {
  expect(indexDetails(null)).toEqual({ type: "", condition: "" });
  expect(indexDetails("")).toEqual({ type: "", condition: "" });
});

test("SQLite [bracketed] identifiers and SQL comments are not the index's WHERE (review #103)", () => {
  expect(indexDetails("CREATE INDEX [where] ON t(a)")).toEqual({ type: "", condition: "" });
  expect(indexDetails("CREATE INDEX [x using y] ON [t where](a)")).toEqual({ type: "", condition: "" });
  expect(indexDetails("CREATE INDEX i ON t(a) -- where a > 1\n")).toEqual({ type: "", condition: "" });
  expect(indexDetails("CREATE INDEX i ON t(a) /* where a > 1 */")).toEqual({ type: "", condition: "" });
  // A real condition after a comment still counts.
  expect(indexDetails("CREATE INDEX i ON t(a) /* partial */ WHERE a > 1")).toEqual({ type: "", condition: "a > 1" });
  expect(indexDetails("CREATE INDEX i ON t(a) -- note\nWHERE b IS NULL")).toEqual({ type: "", condition: "b IS NULL" });
});

test("MySQL / MariaDB definitions (#52): the method after the key parts, never a condition", () => {
  expect(indexDetails("CREATE UNIQUE INDEX `ix` ON `d`.`t` (`code`(10), `id` DESC) USING BTREE")).toEqual({
    type: "BTREE",
    condition: "",
  });
  expect(indexDetails("ALTER TABLE `d`.`t` ADD PRIMARY KEY (`id`) USING BTREE")).toEqual({ type: "BTREE", condition: "" });
  expect(indexDetails("CREATE INDEX `h` ON `d`.`t` (`code`) USING BTREE INVISIBLE")).toEqual({ type: "BTREE", condition: "" });
  // A name or an expression saying "using" / "where" is no clause.
  expect(indexDetails("CREATE INDEX `where using` ON `d`.`t` ((concat(`a`,_utf8mb4'where'))) USING HASH")).toEqual({
    type: "HASH",
    condition: "",
  });
  // FULLTEXT and SPATIAL have no USING: no type (the definition names the kind).
  expect(indexDetails("CREATE FULLTEXT INDEX `f` ON `d`.`t` (`body`)")).toEqual({ type: "", condition: "" });
  expect(indexDetails("CREATE SPATIAL INDEX `s` ON `d`.`t` (`g`)")).toEqual({ type: "", condition: "" });
});
