// Seeds the MongoDB test server (run once by the image's entrypoint, as root).
// tablemax_test: collections `orders`, `customers`, `odd_names`, `mixed`, `shuffled` and
// `typed_ids`, views `paid_orders` and `shuffled_view`; user `reader` / `tablemax` (in
// admin) with the `read` role on tablemax_test only. Tests that need more (a large
// collection, a 15 MiB document) create a collection `t_<random>_…` as root and drop it.
const t = db.getSiblingDB("tablemax_test");

t.customers.insertMany([
  { _id: 1, name: "Ada", city: "London" },
  { _id: 2, name: "Linus", city: "Helsinki" },
  { _id: 3, name: "Grace", city: "New York" },
]);

t.orders.insertMany([
  { _id: 1, customer: 1, status: "paid", total: 120.5 },
  { _id: 2, customer: 2, status: "open", total: 40 },
  { _id: 3, customer: 1, status: "paid", total: 15.25 },
  { _id: 4, customer: 3, status: "cancelled", total: 99 },
]);

t.createView("paid_orders", "orders", [{ $match: { status: "paid" } }]);

// Field names a dotted path cannot reach (`a.b`, `$x`, ""), and values a plain match would
// interpret (a regex, an operator-like document): "Filter by this value" filters.
t.odd_names.insertMany([
  { _id: 1, "a.b": 1, $x: "$y", "": "e", a: { b: 1, "b.c": 1 }, re: /^a/, d: { $gt: 1 } },
  { _id: 2, "a.b": 2, $x: "z", "": "f", a: { b: 2, "b.c": 2 }, re: "abc", d: 5 },
]);

// The same field with several types, a field absent or null, odd field names: the table
// view's columns and cells.
t.mixed.insertMany([
  { _id: 1, v: 1, n: null, only1: "x" },
  { _id: 2, v: "one", n: 5 },
  { _id: 3, v: { a: 1 }, "a.b": true, $x: 1, "": 0 },
  { _id: 4, v: [1, 2], late: ISODate("2024-01-02T03:04:05.678Z") },
]);

// Inserted out of `_id` order: a collection is paged by `_id`, a view in natural order.
t.shuffled.insertMany([
  { _id: 3, n: "c" },
  { _id: 1, n: "a" },
  { _id: 2, n: "b" },
  { _id: 5, n: "e" },
  { _id: 4, n: "d" },
]);
t.createView("shuffled_view", "shuffled", []);

// One `_id` of each kind a document is reloaded by (`kind` says which).
t.typed_ids.insertMany([
  { _id: 7, kind: "int" },
  { _id: "7", kind: "string" },
  { _id: 7.25, kind: "double" },
  { _id: NumberLong("9007199254740993"), kind: "long" },
  { _id: NumberDecimal("0.10"), kind: "decimal" },
  { _id: UUID("0b0c7f5e-3f0a-4c53-9d3b-6a1d2c3e4f50"), kind: "uuid" },
  { _id: { a: 1, b: "x" }, kind: "document" },
  { _id: { b: "x", a: 1 }, kind: "document, other order" },
  { _id: ObjectId("65f1a2b3c4d5e6f708091a2b"), kind: "objectId" },
  { _id: ISODate("2024-01-02T03:04:05.678Z"), kind: "date" },
]);

db.getSiblingDB("admin").createUser({
  user: "reader",
  pwd: "tablemax",
  roles: [{ role: "read", db: "tablemax_test" }],
});
