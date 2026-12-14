import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { DocumentQuery, ExplainResult } from "../../lib/types";
import { ExplainPanel } from "./ExplainPanel";

vi.mock("../../lib/ipc");

const S = strings.documents.explain;
const orders = { schema: "shop", name: "orders" };
const query: DocumentQuery = {
  filter: "{status: 'paid'}",
  project: "",
  sort: "{total: -1}",
  collation: "",
  hint: "",
  skip: null,
  limit: null,
  maxTimeMs: null,
};

function result(over: Partial<ExplainResult["summary"]> = {}, rest: Partial<ExplainResult> = {}): ExplainResult {
  return {
    summary: {
      returned: 50,
      docsExamined: 200000,
      keysExamined: 0,
      millis: 812,
      indexes: [],
      collectionScan: true,
      inMemorySort: true,
      summarised: true,
      ...over,
    },
    plan: [
      { depth: 0, stage: "SORT", index: null },
      { depth: 1, stage: "COLLSCAN", index: null },
    ],
    planCut: false,
    textsCut: false,
    rawEjson: '{\n  "queryPlanner": {"namespace": "shop.orders‮"}\n}',
    rawCut: false,
    replyBytes: 900,
    stopped: null,
    ...rest,
  };
}

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(ipc.documentsCancel).mockResolvedValue(undefined);
});

test("explain_panel_flags_collscan", async () => {
  vi.mocked(ipc.documentsExplain).mockResolvedValue(result());
  render(<ExplainPanel workspaceId="w" object={orders} query={query} offset={100} limit={50} onClose={() => {}} />);
  // The page's own query, offset and size are what is explained.
  expect(ipc.documentsExplain).toHaveBeenCalledWith("w", orders, query, 100, 50);
  // The full scan and the in-memory sort are said in words, not by colour alone.
  expect(await screen.findByText(S.collectionScan)).toBeInTheDocument();
  expect(screen.getByText(S.inMemorySort)).toBeInTheDocument();
  expect(screen.getByText("200,000")).toBeInTheDocument();
  expect(screen.getByText(S.millis("812"))).toBeInTheDocument();
  expect(screen.getByText(S.noIndex)).toBeInTheDocument();
  expect(screen.getByText("COLLSCAN")).toBeInTheDocument();
  // Server text is text: a bidi override is written as its escape.
  const raw = screen.getByLabelText(S.raw);
  expect(raw.textContent).toContain("shop.orders\\xe2\\x80\\xae");
  expect(raw.textContent).not.toContain("‮");
});

test("an index scan shows the index and no warning", async () => {
  vi.mocked(ipc.documentsExplain).mockResolvedValue(
    result(
      { indexes: ["status_1"], collectionScan: false, inMemorySort: false, docsExamined: 50, keysExamined: 50 },
      {
        plan: [
          { depth: 0, stage: "FETCH", index: null },
          { depth: 1, stage: "IXSCAN", index: "status​_1" },
        ],
        rawEjson: null,
        rawCut: true,
        replyBytes: 5 * 1024 * 1024,
      },
    ),
  );
  render(<ExplainPanel workspaceId="w" object={orders} query={query} offset={0} limit={50} onClose={() => {}} />);
  expect(await screen.findByText("status_1")).toBeInTheDocument();
  expect(screen.queryByText(S.collectionScan)).not.toBeInTheDocument();
  expect(screen.queryByText(S.inMemorySort)).not.toBeInTheDocument();
  expect(screen.getByText(S.stageIndex("IXSCAN", "status\\xe2\\x80\\x8b_1"))).toBeInTheDocument();
  expect(screen.getByText(/too large to show/)).toBeInTheDocument();
});

test("a reply that could not be summarised says so, not 'no index'; a stopped run is said", async () => {
  vi.mocked(ipc.documentsExplain).mockResolvedValue(
    result(
      { indexes: [], collectionScan: false, inMemorySort: false, summarised: false, returned: null, docsExamined: null },
      { plan: [], stopped: "the server stopped the query at its time limit (maxTimeMS)" },
    ),
  );
  render(<ExplainPanel workspaceId="w" object={orders} query={query} offset={0} limit={50} onClose={() => {}} />);
  expect(await screen.findByText(S.notSummarised)).toBeInTheDocument();
  expect(screen.queryByText(S.noIndex)).not.toBeInTheDocument();
  expect(screen.getByText(S.stopped("the server stopped the query at its time limit (maxTimeMS)"))).toBeInTheDocument();
});

test("cancel, failure and explain again", async () => {
  const user = userEvent.setup();
  let reject: (e: unknown) => void = () => {};
  vi.mocked(ipc.documentsExplain).mockReturnValueOnce(
    new Promise((_, r) => {
      reject = r;
    }),
  );
  const onClose = vi.fn();
  render(<ExplainPanel workspaceId="w" object={orders} query={query} offset={0} limit={50} onClose={onClose} />);
  expect(screen.getByRole("status")).toHaveTextContent(S.running);
  await user.click(screen.getByRole("button", { name: S.cancel }));
  expect(ipc.documentsCancel).toHaveBeenCalledWith("w", orders);
  reject({ kind: "cancelled", message: "query cancelled" });
  expect(await screen.findByText(S.cancelled)).toBeInTheDocument();

  vi.mocked(ipc.documentsExplain).mockRejectedValueOnce({
    kind: "query",
    message: "not authorized on shop to run this command (Unauthorized)",
  });
  await user.click(screen.getByRole("button", { name: S.refresh }));
  expect(await screen.findByRole("alert")).toHaveTextContent("not authorized on shop");

  vi.mocked(ipc.documentsExplain).mockResolvedValueOnce(result());
  await user.click(screen.getByRole("button", { name: S.refresh }));
  await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
  expect(screen.getByText(S.collectionScan)).toBeInTheDocument();

  await user.click(screen.getByRole("button", { name: S.closeHint }));
  expect(onClose).toHaveBeenCalled();
});
