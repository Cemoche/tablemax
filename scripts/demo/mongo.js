// MongoDB demo database "shop" for scripts/demo-db.sh (run by mongosh inside the test
// container). Re-running drops and recreates it. Two collections, one view:
// - customers: a $jsonSchema validator (name and email required, email shaped like one),
//   a unique index on email, an address sub-document, a tags array, fields some documents
//   do not have (phone) or hold with another type (loyalty: number or null).
// - orders: items (an array of sub-documents with Decimal128 prices), a shipping
//   sub-document, a status; a partial index (paid orders by customer and date) and a TTL
//   index on expiresAt, which only pending orders carry (a year ahead, so nothing
//   disappears during a demo).
// - paid_orders: a view of the paid orders.
// Deterministic: no random value, so two runs give the same data (dates excepted).
const shop = db.getSiblingDB("shop");
shop.dropDatabase();

shop.createCollection("customers", {
  validator: {
    $jsonSchema: {
      bsonType: "object",
      required: ["name", "email"],
      properties: {
        name: { bsonType: "string", description: "the customer's name" },
        email: { bsonType: "string", pattern: "^[^@\\s]+@[^@\\s]+$" },
        tags: { bsonType: "array", items: { bsonType: "string" } },
      },
    },
  },
  validationLevel: "strict",
  validationAction: "error",
});
shop.customers.createIndex({ email: 1 }, { unique: true, name: "email_unique" });

const cities = [
  ["Lyon", "FR", "69002"],
  ["Berlin", "DE", "10115"],
  ["Madrid", "ES", "28013"],
  ["Porto", "PT", "4050-001"],
  ["Gent", "BE", "9000"],
];
const first = ["Ada", "Alan", "Grace", "Edsger", "Barbara", "Donald", "Frances", "Ken", "Radia", "Niklaus"];
const last = ["Lovelace", "Turing", "Hopper", "Dijkstra", "Liskov", "Knuth", "Allen", "Thompson", "Perlman", "Wirth"];
const day = 24 * 3600 * 1000;
const start = new Date("2026-01-05T09:00:00Z").getTime();

const customers = [];
for (let i = 0; i < 40; i++) {
  const [city, country, zip] = cities[i % cities.length];
  const name = `${first[i % first.length]} ${last[(i * 3) % last.length]}`;
  const c = {
    _id: i + 1,
    name,
    email: `${name.toLowerCase().replace(" ", ".")}.${i + 1}@example.com`,
    address: { street: `${10 + i} Demo Street`, city, zip, country },
    tags: i % 3 === 0 ? ["newsletter", "vip"] : i % 3 === 1 ? ["newsletter"] : [],
    createdAt: new Date(start + i * 3 * day),
    // Another type, or null, in some documents: the grid tells them apart.
    loyalty: i % 7 === 0 ? null : i % 5 === 0 ? "gold" : i * 10,
  };
  if (i % 4 === 0) c.phone = `+33 4 00 00 ${String(i).padStart(2, "0")} 00`;
  customers.push(c);
}
shop.customers.insertMany(customers);

const products = [
  ["KB-01", "Mechanical keyboard", "89.90"],
  ["MS-02", "Wireless mouse", "24.50"],
  ["MN-27", "27-inch monitor", "249.00"],
  ["HD-05", "USB-C hub", "39.99"],
  ["CB-10", "Cable pack", "9.95"],
];
const statuses = ["paid", "paid", "pending", "shipped", "cancelled"];
const orders = [];
for (let i = 0; i < 300; i++) {
  const items = [];
  for (let k = 0; k <= i % 3; k++) {
    const [sku, label, price] = products[(i + k * 2) % products.length];
    items.push({ sku, name: label, qty: 1 + ((i + k) % 3), price: NumberDecimal(price) });
  }
  const total = items.reduce((sum, it) => sum + Number(it.price.toString()) * it.qty, 0);
  const customer = customers[(i * 7) % customers.length];
  const status = statuses[i % statuses.length];
  const createdAt = new Date(start + i * 0.8 * day);
  const o = {
    number: `SO-${String(1000 + i)}`,
    customerId: customer._id,
    status,
    items,
    total: NumberDecimal(total.toFixed(2)),
    shipping: { method: i % 2 === 0 ? "standard" : "express", address: customer.address },
    createdAt,
  };
  if (status === "paid" || status === "shipped") o.paidAt = new Date(createdAt.getTime() + 3600 * 1000);
  if (status === "pending") o.expiresAt = new Date(Date.now() + 365 * day);
  if (i % 10 === 0) o.note = "gift wrap";
  orders.push(o);
}
shop.orders.insertMany(orders);
shop.orders.createIndex(
  { customerId: 1, createdAt: -1 },
  { name: "paid_by_customer", partialFilterExpression: { status: "paid" } },
);
shop.orders.createIndex({ expiresAt: 1 }, { name: "pending_expiry", expireAfterSeconds: 0 });
shop.orders.createIndex({ number: 1 }, { unique: true, name: "number_unique" });

shop.createView("paid_orders", "orders", [
  { $match: { status: "paid" } },
  { $project: { number: 1, customerId: 1, total: 1, paidAt: 1, itemCount: { $size: "$items" } } },
]);

print(
  `shop: ${shop.customers.countDocuments()} customers, ${shop.orders.countDocuments()} orders, ` +
    `${shop.getCollectionInfos({ type: "view" }).length} view`,
);
