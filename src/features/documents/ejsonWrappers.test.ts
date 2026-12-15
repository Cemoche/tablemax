import { expect, test } from "vitest";
import { copyValue, DocReader, memberOf, rootSpan, SHOWN_MAX, stringHead, valueInfo, type BsonType } from "./ejsonTree";

const BIDI = "‮";
const OID = "64b7f0c2a1b2c3d4e5f60718";

/** The info of `json` as the value of a field. */
function infoOf(json: string) {
  const src = `{"v": ${json}}`;
  const root = rootSpan(src)!;
  const span = memberOf(src, root, "v")!;
  return { src, span, info: valueInfo(src, span), reader: new DocReader(src) };
}

const valid: [string, string, BsonType, string][] = [
  ["oid", `{"$oid": "${OID}"}`, "objectId", OID],
  ["date iso", '{"$date": "2026-01-02T03:04:05.006Z"}', "date", "2026-01-02T03:04:05.006Z"],
  ["date long", '{"$date": {"$numberLong": "-62135596800001"}}', "date", "-62135596800001"],
  ["long", '{"$numberLong": "42"}', "int64", "42"],
  ["int", '{"$numberInt": "-7"}', "int32", "-7"],
  ["double", '{"$numberDouble": "1.5e3"}', "double", "1.5e3"],
  ["double inf", '{"$numberDouble": "-Infinity"}', "double", "-Infinity"],
  ["double nan", '{"$numberDouble": "NaN"}', "double", "NaN"],
  ["decimal", '{"$numberDecimal": "12345678901234567890.123456789"}', "decimal128", "12345678901234567890.123456789"],
  ["decimal nan", '{"$numberDecimal": "NaN"}', "decimal128", "NaN"],
  ["timestamp", '{"$timestamp": {"t": 1700000000, "i": 3}}', "timestamp", "1700000000, 3"],
  ["binary", '{"$binary": {"base64": "AAEC", "subType": "00"}}', "binary", "AAEC"],
  ["uuid binary", '{"$binary": {"base64": "EjRWeJASNFZ4kBI0VniQEg==", "subType": "04"}}', "uuid", "EjRWeJASNFZ4kBI0VniQEg=="],
  ["uuid", '{"$uuid": "123e4567-e89b-12d3-a456-426614174000"}', "uuid", "123e4567-e89b-12d3-a456-426614174000"],
  ["regex", '{"$regularExpression": {"pattern": "^a", "options": "i"}}', "regex", "/^a/i"],
  ["code", '{"$code": "f()"}', "javascript", "f()"],
  ["code scope", '{"$code": "f()", "$scope": {"x": 1}}', "javascript", "f()"],
  ["symbol", '{"$symbol": "s"}', "symbol", "s"],
  ["minKey", '{"$minKey": 1}', "minKey", "1"],
  ["maxKey", '{"$maxKey": 1}', "maxKey", "1"],
  ["undefined", '{"$undefined": true}', "undefined", "true"],
  ["dbPointer", `{"$dbPointer": {"$ref": "c", "$id": {"$oid": "${OID}"}}}`, "dbPointer", ""],
];

test.each(valid)("wrapper %s: a valid shape is the typed value", (_n, json, type, shown) => {
  const { info, src, span } = infoOf(json);
  expect(info.type).toBe(type);
  expect(info.container).toBe(false);
  if (shown) expect(info.shown).toBe(shown);
  expect(copyValue(src, span)).not.toBe("");
});

const invalid: [string, string][] = [
  ["oid number", '{"$oid": 5}'],
  ["oid nested", '{"$oid": {"a": [1, 2]}}'],
  ["oid short", '{"$oid": "abc"}'],
  ["oid non-hex", `{"$oid": "${"g".repeat(24)}"}`],
  ["oid extra key", `{"$oid": "${OID}", "x": 1}`],
  ["date text", '{"$date": "yesterday"}'],
  ["date number", '{"$date": 5}'],
  ["date long bad", '{"$date": {"$numberLong": "x"}}'],
  ["date long extra", '{"$date": {"$numberLong": "1", "y": 2}}'],
  ["long object", '{"$numberLong": {"x": "y"}}'],
  ["long text", '{"$numberLong": "12a"}'],
  ["long number", '{"$numberLong": 12}'],
  ["long too big", '{"$numberLong": "9223372036854775808"}'],
  ["int range", '{"$numberInt": "2147483648"}'],
  ["int text", '{"$numberInt": "1.5"}'],
  ["double text", '{"$numberDouble": "abc"}'],
  ["double number", '{"$numberDouble": 1.5}'],
  ["decimal text", '{"$numberDecimal": "1,5"}'],
  ["decimal array", '{"$numberDecimal": ["1"]}'],
  ["timestamp text", '{"$timestamp": {"t": "1", "i": 1}}'],
  ["timestamp missing", '{"$timestamp": {"t": 1}}'],
  ["timestamp extra", '{"$timestamp": {"t": 1, "i": 1, "z": 1}}'],
  ["timestamp negative", '{"$timestamp": {"t": -1, "i": 1}}'],
  ["timestamp float", '{"$timestamp": {"t": 1.5, "i": 1}}'],
  ["timestamp number", '{"$timestamp": 5}'],
  ["binary subtype number", '{"$binary": {"base64": "AA==", "subType": 0}}'],
  ["binary subtype junk", '{"$binary": {"base64": "AA==", "subType": "zz"}}'],
  ["binary missing", '{"$binary": {"base64": "AA=="}}'],
  ["binary base64 junk", '{"$binary": {"base64": "not base64!", "subType": "00"}}'],
  ["binary legacy", '{"$binary": "AA==", "$type": "00"}'],
  ["uuid short", '{"$uuid": "123"}'],
  ["regex number", '{"$regularExpression": 5}'],
  ["regex missing", '{"$regularExpression": {"pattern": "a"}}'],
  ["regex extra", '{"$regularExpression": {"pattern": "a", "options": "", "z": 1}}'],
  ["regex options number", '{"$regularExpression": {"pattern": "a", "options": 1}}'],
  ["code extra", '{"$code": "x", "zz": 1}'],
  ["code number", '{"$code": 5}'],
  ["code scope text", '{"$code": "x", "$scope": "s"}'],
  ["code scope first", '{"$scope": {}, "$code": "x"}'],
  ["symbol number", '{"$symbol": 5}'],
  ["minKey 2", '{"$minKey": 2}'],
  ["minKey text", '{"$minKey": "1"}'],
  ["maxKey true", '{"$maxKey": true}'],
  ["undefined false", '{"$undefined": false}'],
  ["undefined 1", '{"$undefined": 1}'],
  ["dbPointer text", '{"$dbPointer": "x"}'],
  ["dbPointer no id", '{"$dbPointer": {"$ref": "c"}}'],
  ["dbPointer bad id", '{"$dbPointer": {"$ref": "c", "$id": {"$oid": "x"}}}'],
  ["dbPointer ref number", `{"$dbPointer": {"$ref": 1, "$id": {"$oid": "${OID}"}}}`],
];

test.each(invalid)("near miss %s: a plain document, openable, content readable", (_n, json) => {
  const { info, span, reader } = infoOf(json);
  expect(info.type).toBe("document");
  expect(info.container).toBe(true);
  expect(reader.children(span, 10).total).toBeGreaterThan(0);
});

test("a $oid holding a document can be opened down to its content", () => {
  const { span, reader } = infoOf('{"$oid": {"a": [1, 2]}}');
  const [k] = reader.children(span, 10).children;
  expect(k.key).toBe("$oid");
  const inner = reader.info(k.value);
  expect(inner).toMatchObject({ type: "document", container: true });
  const [a] = reader.children(k.value, 10).children;
  expect(reader.info(a.value).type).toBe("array");
});

test("free texts of a wrapper are shown cut and with hidden characters escaped", () => {
  const long = `${BIDI}${"x".repeat(3000)}`;
  const texts: string[] = [
    JSON.stringify({ $code: long }),
    JSON.stringify({ $code: long, $scope: {} }),
    JSON.stringify({ $symbol: long }),
    JSON.stringify({ $regularExpression: { pattern: long, options: "" } }),
    JSON.stringify({ $regularExpression: { pattern: "a", options: `${BIDI}i` } }),
    JSON.stringify({ $dbPointer: { $ref: long, $id: { $oid: OID } } }),
  ];
  for (const json of texts) {
    const { info } = infoOf(json);
    expect(info.type, json.slice(0, 40)).not.toBe("document");
    expect(info.shown, json.slice(0, 40)).not.toContain(BIDI);
    expect(info.shown).toContain("\\xe2\\x80\\xae");
    expect(info.shown.length).toBeLessThan(SHOWN_MAX * 12 + 20);
  }
  // A wrapper bigger than 4 KB is a document (the cost bound of #616), never a raw row text.
  const huge = infoOf(JSON.stringify({ $symbol: "y".repeat(5000) }));
  expect(huge.info.type).toBe("document");
});

test("a timestamp row shows only its two numbers, through the sanitiser", () => {
  expect(infoOf('{"$timestamp": {"t": 4294967295, "i": 4294967295}}').info.shown).toBe("4294967295, 4294967295");
  // Text or a huge number in t / i is not a timestamp.
  expect(infoOf(`{"$timestamp": {"t": "${BIDI}abc", "i": 1}}`).info.type).toBe("document");
  expect(infoOf(`{"$timestamp": {"t": ${"9".repeat(3000)}, "i": 1}}`).info.type).toBe("document");
});

test("numberType: -0 is a double, not an Int32", () => {
  const { info } = infoOf("-0");
  expect(info.type).toBe("double");
  expect(infoOf("0").info.type).toBe("integer");
  expect(infoOf("-5").info.type).toBe("integer");
});

test("stringHead never ends on a lone high surrogate at the cut", () => {
  const src = JSON.stringify("ab😀cd");
  const span = { kind: "string" as const, start: 0, end: src.length };
  const r = stringHead(src, span, 3);
  expect(r.cut).toBe(true);
  expect(r.text).toBe("ab");
  expect(stringHead(src, span, 4).text).toBe("ab😀");
  // Escaped surrogate pair, same rule.
  const esc = '"ab\\ud83d\\ude00cd"';
  expect(stringHead(esc, { kind: "string", start: 0, end: esc.length }, 3).text).toBe("ab");
});
