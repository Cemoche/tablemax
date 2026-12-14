import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { CollectionInfo, IndexInfoDoc } from "../../lib/types";
import { CollectionStructure } from "./CollectionStructure";
import { visibleName } from "./fieldNames";

vi.mock("../../lib/ipc");

// CodeMirror measures text ranges, which jsdom does not lay out.
if (!Range.prototype.getClientRects) {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
}

const S = strings.collectionStructure;
const orders = { schema: "shop", name: "orders" };

function index(over: Partial<IndexInfoDoc>): IndexInfoDoc {
  return {
    name: "a_1",
    keysEjson: '{"a": 1}',
    kind: "regular",
    unique: false,
    sparse: false,
    hidden: false,
    ttlSeconds: null,
    partialFilterEjson: null,
    collationEjson: null,
    sizeBytes: 4096,
    ops: 12,
    since: "2026-12-09T10:04:05.000Z",
    idIndex: false,
    cut: false,
    ...over,
  };
}

function info(over: Partial<CollectionInfo> = {}): CollectionInfo {
  return {
    kind: "table",
    stats: {
      count: 1234,
      size: 120_000,
      avgObjSize: 97,
      storageSize: 40_960,
      nindexes: 3,
      totalIndexSize: 12_288,
      capped: false,
    },
    indexes: [
      index({ name: "_id_", keysEjson: '{"_id": 1}', idIndex: true, ops: 3 }),
      index({ name: "b_1_a_-1", keysEjson: '{"b": 1, "a": -1}', unique: true, ttlSeconds: 3600 }),
      index({
        name: "partial",
        keysEjson: '{"qty": 1}',
        kind: "compound (regular, 2dsphere)",
        partialFilterEjson: '{"qty": {"$gt": 5}}',
        collationEjson: '{"locale": "fr"}',
        hidden: true,
        sparse: true,
      }),
    ],
    indexesCapped: false,
    validatorEjson: '{\n  "$jsonSchema": {\n    "required": [\n      "sku"\n    ]\n  }\n}',
    validatorCut: false,
    validationLevel: "moderate",
    validationAction: "warn",
    optionsEjson: "{}",
    optionsCut: false,
    viewOn: null,
    pipelineEjson: null,
    pipelineCut: false,
    unavailable: [],
    ...over,
  };
}

function section(name: string) {
  return within(screen.getByRole("region", { name }));
}

beforeEach(() => {
  vi.resetAllMocks();
});

describe("CollectionStructure", () => {
  test("structure_tab_sections", async () => {
    vi.mocked(ipc.collectionInfo).mockResolvedValue(info());
    render(<CollectionStructure workspaceId="w" object={orders} />);
    expect(screen.getByRole("status")).toHaveTextContent(S.loading);
    await screen.findByRole("table", { name: S.indexes.table });
    expect(ipc.collectionInfo).toHaveBeenCalledWith("w", orders);

    const stats = section(S.sections.stats);
    expect(stats.getByText(S.stats.documents).nextSibling).toHaveTextContent("1,234");
    expect(stats.getByText(S.stats.dataSize).nextSibling).toHaveTextContent("120 KB");
    expect(stats.getByText(S.stats.capped).nextSibling).toHaveTextContent(S.stats.no);

    const rows = within(screen.getByRole("table", { name: S.indexes.table })).getAllByRole("row");
    expect(rows).toHaveLength(4);
    expect(rows[1]).toHaveTextContent("_id_");
    expect(rows[1]).toHaveTextContent(S.indexes.idIndex);
    // A compound index keeps its key order, as the backend wrote it.
    expect(rows[2]).toHaveTextContent('{"b": 1, "a": -1}');
    expect(rows[2]).toHaveTextContent(`${S.indexes.unique}, ${S.indexes.ttl(3600)}`);
    expect(rows[2]).toHaveTextContent(S.indexes.ops(12, "2026-12-09 10:04 UTC"));
    expect(rows[2]).toHaveTextContent("4.1 KB");
    expect(rows[3]).toHaveTextContent("compound (regular, 2dsphere)");
    expect(rows[3]).toHaveTextContent(`${S.indexes.sparse}, ${S.indexes.hidden}`);
    expect(rows[3]).toHaveTextContent('{"qty": {"$gt": 5}}');
    expect(rows[3]).toHaveTextContent('{"locale": "fr"}');

    const validation = section(S.sections.validation);
    expect(validation.getByText(S.validation.level).nextSibling).toHaveTextContent("moderate");
    expect(validation.getByText(S.validation.action).nextSibling).toHaveTextContent("warn");
    // The rules: read-only JSON (display only).
    const rules = await validation.findByRole("textbox", { name: S.validation.rules });
    expect(rules).toHaveAttribute("aria-readonly", "true");
    expect(rules).toHaveAttribute("contenteditable", "false");
    expect(rules.textContent).toContain('"$jsonSchema"');

    expect(section(S.sections.options).getByText(S.options.none)).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: S.sections.view })).toBeNull();
    expect(screen.queryByText(S.refused)).toBeNull();
  });

  test("a part refused to the account says so, never 0 or none", async () => {
    vi.mocked(ipc.collectionInfo).mockResolvedValue(
      info({
        stats: null,
        indexes: [index({ name: "_id_", idIndex: true, sizeBytes: null, ops: null, since: null })],
        unavailable: [
          { part: "stats", refused: true, message: "not authorized on shop to run this command (Unauthorized)" },
          { part: "indexUsage", refused: true, message: "not authorized" },
        ],
      }),
    );
    render(<CollectionStructure workspaceId="w" object={orders} />);
    const table = await screen.findByRole("table", { name: S.indexes.table });
    expect(section(S.sections.stats).getByRole("note")).toHaveTextContent(S.refused);
    expect(screen.getByText(S.indexes.sizesRefused)).toBeInTheDocument();
    expect(screen.getByText(S.indexes.usageRefused)).toBeInTheDocument();
    // No size or usage column at all, rather than empty or zero cells.
    expect(within(table).queryByText(S.indexes.size)).toBeNull();
    expect(within(table).queryByText(S.indexes.usage)).toBeNull();
    expect(table).not.toHaveTextContent(/\b0\b/);
    expect(section(S.sections.stats).queryByText(S.stats.documents)).toBeNull();
  });

  test("an account that may list nothing: every section says it, the view still shows", async () => {
    const refused = (part: "options" | "indexes" | "stats" | "indexUsage") => ({ part, refused: true, message: "no" });
    vi.mocked(ipc.collectionInfo).mockResolvedValue(
      info({
        stats: null,
        indexes: [],
        validatorEjson: null,
        validationLevel: null,
        validationAction: null,
        optionsEjson: "",
        unavailable: [refused("options"), refused("indexes"), refused("stats"), refused("indexUsage")],
      }),
    );
    render(<CollectionStructure workspaceId="w" object={orders} />);
    await screen.findByRole("region", { name: S.sections.stats });
    for (const name of [S.sections.stats, S.sections.indexes, S.sections.validation, S.sections.options]) {
      expect(section(name).getByRole("note")).toHaveTextContent(S.refused);
    }
    expect(screen.queryByText(S.validation.none)).toBeNull();
    expect(screen.queryByText(S.options.none)).toBeNull();
    expect(screen.queryByText(S.indexes.none)).toBeNull();
  });

  test("a part the server does not have shows its reason, not a refusal", async () => {
    vi.mocked(ipc.collectionInfo).mockResolvedValue(
      info({
        stats: null,
        unavailable: [{ part: "stats", refused: false, message: "Unrecognized pipeline stage name: '$collStats'" }],
      }),
    );
    render(<CollectionStructure workspaceId="w" object={orders} />);
    const note = within(await screen.findByRole("region", { name: S.sections.stats })).getByRole("note");
    expect(note).toHaveTextContent(S.failed("Unrecognized pipeline stage name: '$collStats'"));
    expect(screen.queryByText(S.refused)).toBeNull();
  });

  test("a view shows its source and pipeline, no statistics", async () => {
    vi.mocked(ipc.collectionInfo).mockResolvedValue(
      info({
        kind: "view",
        stats: null,
        indexes: [],
        validatorEjson: null,
        validationLevel: null,
        validationAction: null,
        viewOn: "orders",
        pipelineEjson: '[\n  {\n    "$match": {\n      "status": "paid"\n    }\n  }\n]',
        pipelineCut: true,
      }),
    );
    render(<CollectionStructure workspaceId="w" object={{ schema: "shop", name: "paid_orders" }} />);
    const view = within(await screen.findByRole("region", { name: S.sections.view }));
    expect(view.getByText(S.view.on).nextSibling).toHaveTextContent("orders");
    const pipeline = await view.findByRole("textbox", { name: S.view.pipeline });
    expect(pipeline.textContent).toContain('"$match"');
    expect(view.getByText(S.cut)).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: S.sections.stats })).toBeNull();
    expect(screen.queryByRole("table")).toBeNull();
  });

  test("server strings stay text", async () => {
    const hostile = '<img src=x onerror="alert(1)">';
    vi.mocked(ipc.collectionInfo).mockResolvedValue(
      info({
        indexes: [index({ name: hostile, keysEjson: `{"${hostile}": 1}`, kind: hostile, cut: true })],
        validationLevel: hostile,
        validatorEjson: `{"a": "${hostile}"}`,
      }),
    );
    const { container } = render(<CollectionStructure workspaceId="w" object={orders} />);
    await screen.findByRole("table", { name: S.indexes.table });
    expect(container.querySelector("img")).toBeNull();
    expect(screen.getAllByText(hostile).length).toBeGreaterThan(0);
    expect(screen.getByText(S.cut)).toBeInTheDocument();
  });

  test("hidden and bidi characters of the server are shown as escapes", async () => {
    const name = "abc\u202Edef";
    const keys = '{"x\u202Ey": 1}';
    vi.mocked(ipc.collectionInfo).mockResolvedValue(
      info({
        indexes: [index({ name, keysEjson: keys, partialFilterEjson: '{"\u2068q": 1}' })],
        validationLevel: "strict\u202B",
        validatorEjson: '{\n  "a\u202Ab": 1\n}',
      }),
    );
    render(<CollectionStructure workspaceId="w" object={orders} />);
    const table = await screen.findByRole("table", { name: S.indexes.table });
    for (const raw of [name, keys, '{"\u2068q": 1}']) {
      expect(visibleName(raw)).not.toBe(raw);
      expect(table).toHaveTextContent(visibleName(raw), { normalizeWhitespace: false });
    }
    expect(table.textContent).not.toMatch(/[\u202A-\u202E\u2066-\u2069]/);
    expect(section(S.sections.validation).getByText(S.validation.level).nextSibling).toHaveTextContent(
      visibleName("strict\u202B"),
    );
    // The tooltip of a cut name carries the escaped text too.
    expect(within(table).getByText(visibleName(name))).toHaveAttribute("data-tooltip", visibleName(name));
    // In the JSON, CodeMirror draws the embedding as a mark, not as the character.
    const rules = await screen.findByRole("textbox", { name: S.validation.rules });
    expect(rules.querySelector(".cm-specialChar")).not.toBeNull();
  });

  test("capped and cut options are said", async () => {
    vi.mocked(ipc.collectionInfo).mockResolvedValue(
      info({
        stats: { ...info().stats!, capped: true },
        optionsEjson: '{\n  "capped": true,\n  "size": 4096\n}',
        optionsCut: true,
        indexesCapped: true,
      }),
    );
    render(<CollectionStructure workspaceId="w" object={orders} />);
    const options = within(await screen.findByRole("region", { name: S.sections.options }));
    expect((await options.findByRole("textbox", { name: S.options.json })).textContent).toContain('"capped": true');
    expect(options.getByText(S.cut)).toBeInTheDocument();
    expect(section(S.sections.stats).getByText(S.stats.capped).nextSibling).toHaveTextContent(S.stats.yes);
    expect(screen.getByText(S.indexes.capped(3))).toBeInTheDocument();
  });

  test("a failed read can be retried; a reload reads again; leaving never cancels", async () => {
    vi.mocked(ipc.collectionInfo).mockRejectedValueOnce({ kind: "connectionLost", message: "the connection is closed" });
    vi.mocked(ipc.collectionInfo).mockResolvedValue(info());
    const { rerender, unmount } = render(<CollectionStructure workspaceId="w" object={orders} />);
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent(S.loadFailed);
    expect(alert).toHaveTextContent("the connection is closed");
    await userEvent.click(within(alert).getByRole("button", { name: strings.grid.retry }));
    await screen.findByRole("table", { name: S.indexes.table });
    expect(ipc.collectionInfo).toHaveBeenCalledTimes(2);
    rerender(<CollectionStructure workspaceId="w" object={orders} version={1} />);
    await waitFor(() => expect(ipc.collectionInfo).toHaveBeenCalledTimes(3));
    await screen.findByRole("table", { name: S.indexes.table });
    unmount();
    expect(ipc.documentsCancel).not.toHaveBeenCalled();
  });

  test("a late answer for another collection is dropped", async () => {
    let first: (v: CollectionInfo) => void = () => {};
    vi.mocked(ipc.collectionInfo)
      .mockImplementationOnce(() => new Promise((resolve) => (first = resolve)))
      .mockResolvedValueOnce(info({ kind: "view", stats: null, indexes: [], viewOn: "second", pipelineEjson: "[]" }));
    const { rerender } = render(<CollectionStructure workspaceId="w" object={orders} />);
    rerender(<CollectionStructure workspaceId="w" object={{ schema: "shop", name: "v" }} />);
    await screen.findByRole("region", { name: S.sections.view });
    first(info());
    await Promise.resolve();
    expect(screen.queryByRole("table")).toBeNull();
    expect(screen.getByText("second")).toBeInTheDocument();
  });
});
