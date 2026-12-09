import { expect, test } from "vitest";
import { indexDetails, MAX_SCANNED_CHARS, MAX_TYPE_CHARS } from "./indexDetails";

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

// ---- ClickHouse data skipping indexes: `INDEX <name> <expr> TYPE <type> GRANULARITY <n>` ----

const ch = (type: string) => ({ type, condition: "" });

test("index_type_from_clickhouse_definition: the type after the depth-0 TYPE word, parentheses included", () => {
  expect(indexDetails("INDEX idx_url url TYPE bloom_filter(0.01) GRANULARITY 4")).toEqual(ch("bloom_filter(0.01)"));
  expect(indexDetails("INDEX i `a` TYPE minmax GRANULARITY 1")).toEqual(ch("minmax"));
  expect(indexDetails("INDEX i lower(a) TYPE set(100) GRANULARITY 2")).toEqual(ch("set(100)"));
  expect(indexDetails("INDEX i a TYPE ngrambf_v1(3, 256, 2, 0) GRANULARITY 1")).toEqual(ch("ngrambf_v1(3, 256, 2, 0)"));
  expect(indexDetails("INDEX i a TYPE tokenbf_v1(256, 2, 0) GRANULARITY 1")).toEqual(ch("tokenbf_v1(256, 2, 0)"));
  expect(indexDetails("INDEX i a TYPE vector_similarity('hnsw', 'L2Distance', 3) GRANULARITY 1")).toEqual(
    ch("vector_similarity('hnsw', 'L2Distance', 3)"),
  );
  // Newlines and tabs between the parts.
  expect(indexDetails("INDEX i a\n\tTYPE   set(10)\nGRANULARITY 3")).toEqual(ch("set(10)"));
  // GRANULARITY missing: the type still reads.
  expect(indexDetails("INDEX i a TYPE minmax")).toEqual(ch("minmax"));
  expect(indexDetails("INDEX i a TYPE bloom_filter(0.01)")).toEqual(ch("bloom_filter(0.01)"));
});

test("clickhouse index: TYPE in a string, a name, a comment or a nested expression is not the clause", () => {
  // Inside parentheses, strings and backticks.
  expect(indexDetails("INDEX i (lower(TYPE)) TYPE minmax GRANULARITY 1")).toEqual(ch("minmax"));
  expect(indexDetails("INDEX i concat(a, ' TYPE bad ') TYPE minmax GRANULARITY 1")).toEqual(ch("minmax"));
  expect(indexDetails("INDEX i concat(a, '\\' TYPE bad') TYPE set(5) GRANULARITY 1")).toEqual(ch("set(5)"));
  expect(indexDetails("INDEX `a TYPE b` `c TYPE d` TYPE minmax GRANULARITY 1")).toEqual(ch("minmax"));
  expect(indexDetails("INDEX i /* TYPE bad */ a TYPE minmax -- TYPE worse\n GRANULARITY 1")).toEqual(ch("minmax"));
  // Only TYPE words inside quotes or parentheses: no clause at all.
  expect(indexDetails("INDEX i concat(a, ' TYPE x ')")).toEqual(ch(""));
  expect(indexDetails("INDEX i (a TYPE minmax)")).toEqual(ch(""));
  // lower case, mixed case
  expect(indexDetails("index i a type minmax granularity 1")).toEqual(ch("minmax"));
  expect(indexDetails("Index i a TyPe Set(3) Granularity 1")).toEqual(ch("Set(3)"));
});

test("clickhouse index: TYPE as the index name or as a column, no TYPE at all, odd input: the same shape, never a throw", () => {
  // The name is TYPE (bare or quoted), the clause follows.
  expect(indexDetails("INDEX type a TYPE minmax GRANULARITY 1")).toEqual(ch("minmax"));
  expect(indexDetails("INDEX TYPE type TYPE set(2) GRANULARITY 1")).toEqual(ch("set(2)"));
  expect(indexDetails("INDEX `type` a TYPE minmax GRANULARITY 1")).toEqual(ch("minmax"));
  // The name is TYPE and nothing is a clause: the name's word is not read as one.
  expect(indexDetails("INDEX type a GRANULARITY 1")).toEqual(ch(""));
  // A column called type.
  expect(indexDetails("INDEX i type TYPE minmax GRANULARITY 1")).toEqual(ch("minmax"));
  expect(indexDetails("INDEX i type GRANULARITY 1")).toEqual(ch(""));
  expect(indexDetails("INDEX i type")).toEqual(ch(""));
  // No TYPE at all, only a name, empty-ish.
  expect(indexDetails("INDEX i a GRANULARITY 1")).toEqual(ch(""));
  expect(indexDetails("INDEX")).toEqual(ch(""));
  expect(indexDetails("INDEX i a TYPE")).toEqual(ch(""));
  expect(indexDetails("INDEX i a TYPE (")).toEqual(ch(""));
  // Unbalanced parentheses.
  expect(indexDetails("INDEX i (a TYPE minmax GRANULARITY 1")).toEqual(ch(""));
  expect(indexDetails("INDEX i a TYPE bloom_filter(0.01 GRANULARITY 4")).toEqual(ch("bloom_filter"));
  expect(indexDetails("INDEX i a)) TYPE minmax GRANULARITY 1")).toEqual(ch("minmax"));
  // Unclosed string / backtick / comment.
  expect(indexDetails("INDEX i 'TYPE minmax")).toEqual(ch(""));
  expect(indexDetails("INDEX i `TYPE minmax")).toEqual(ch(""));
  expect(indexDetails("INDEX i /* TYPE minmax")).toEqual(ch(""));
  // A primary key entry has no type.
  expect(indexDetails("PRIMARY KEY (event_date, user_id)")).toEqual({ type: "", condition: "" });
});

test("clickhouse index: a 1 MiB definition is read in bounded work and a long type is cut", () => {
  const big = "x".repeat(1024 * 1024);
  const t0 = performance.now();
  expect(indexDetails(`INDEX i ${big} TYPE minmax GRANULARITY 1`)).toEqual(ch(""));
  expect(indexDetails(`INDEX i a TYPE minmax ${big}`)).toEqual(ch("minmax"));
  expect(indexDetails(`INDEX i (${"(".repeat(1024 * 1024)}`)).toEqual(ch(""));
  expect(indexDetails(`INDEX i ${"a(".repeat(500_000)}`)).toEqual(ch(""));
  expect(indexDetails(`INDEX i a TYPE ${"x".repeat(5000)}(${"1,".repeat(4000)}1) GRANULARITY 1`).type).toHaveLength(
    MAX_TYPE_CHARS + 1,
  );
  expect(performance.now() - t0).toBeLessThan(3000);
  // The scan is bounded: a clause past the cap is not looked for.
  expect(indexDetails(`INDEX i ${"a ".repeat(MAX_SCANNED_CHARS)}TYPE minmax`)).toEqual(ch(""));
});

test("index_details_unchanged_for_postgres_and_sqlite: their definitions read as before, TYPE or not", () => {
  expect(indexDetails("CREATE INDEX type ON t USING btree (a)")).toEqual({ type: "btree", condition: "" });
  expect(indexDetails("CREATE INDEX i ON t (type) WHERE type = 'x'")).toEqual({ type: "", condition: "type = 'x'" });
  expect(indexDetails("CREATE INDEX i ON t USING gin ((a -> 'TYPE')) WHERE (a ? 'type')")).toEqual({
    type: "gin",
    condition: "(a ? 'type')",
  });
  expect(indexDetails("CREATE INDEX index ON t(a)")).toEqual({ type: "", condition: "" });
  expect(indexDetails("CREATE INDEX i ON t(a) -- INDEX type minmax")).toEqual({ type: "", condition: "" });
  expect(indexDetails("CREATE UNIQUE INDEX `type` ON `d`.`t` (`a`) USING HASH")).toEqual({ type: "HASH", condition: "" });
  expect(indexDetails("ALTER TABLE `d`.`t` ADD PRIMARY KEY (`id`) USING BTREE")).toEqual({ type: "BTREE", condition: "" });
});
