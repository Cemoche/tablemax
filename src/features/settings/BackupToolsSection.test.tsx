import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { BackupToolsState, DumpTool } from "../../lib/types";
import { BackupToolsSection } from "./BackupToolsSection";

vi.mock("../../lib/ipc");

const B = strings.backupTools;

const tool = (over: Partial<DumpTool>): DumpTool => ({
  id: "0123456789abcdef",
  kind: "pgDump",
  flavor: "postgres",
  version: "16.4",
  path: "/usr/lib/postgresql/16/bin/pg_dump",
  source: "folder",
  ...over,
});

const STATE: BackupToolsState = {
  pgDumpMinMajor: 12,
  folders: ["/usr/lib/postgresql/16/bin"],
  tools: [
    tool({}),
    tool({
      id: "1111111111111111",
      kind: "mysqlDump",
      flavor: "mariadb",
      version: "10.11.6",
      path: "/usr/bin/mysqldump",
      source: "path",
    }),
    tool({
      id: "2222222222222222",
      kind: "mariadbDump",
      flavor: "mariadb",
      version: "11.4.2",
      path: "/opt/homebrew/bin/mariadb-dump",
      source: "known",
    }),
  ],
};

const EMPTY: BackupToolsState = { pgDumpMinMajor: 12, folders: [], tools: [] };

beforeEach(() => {
  vi.resetAllMocks();
});

const toolsList = () => screen.getByRole("list", { name: B.toolsLabel });
const foldersList = () => screen.getByRole("list", { name: B.foldersLabel });

test("lists_tools_with_version_path_and_origin", async () => {
  vi.mocked(ipc.backupTools).mockResolvedValue(STATE);
  render(<BackupToolsSection shown />);
  const rows = await within(await screen.findByRole("list", { name: B.toolsLabel })).findAllByRole("listitem");
  expect(rows).toHaveLength(3);
  expect(rows[0]).toHaveTextContent("pg_dump");
  expect(rows[0]).toHaveTextContent("16.4");
  expect(rows[0]).toHaveTextContent(B.flavor.postgres);
  expect(rows[0]).toHaveTextContent(B.source.folder);
  const path = within(rows[0]).getByText("/usr/lib/postgresql/16/bin/pg_dump");
  // The path may be cut: its tooltip shows it whole only then.
  expect(path).toHaveAttribute("data-tooltip", "/usr/lib/postgresql/16/bin/pg_dump");
  expect(path).toHaveAttribute("data-tooltip-overflow");
  expect(rows[1]).toHaveTextContent("mysqldump");
  expect(rows[1]).toHaveTextContent(B.flavor.mariadb);
  expect(rows[1]).toHaveTextContent(B.source.path);
  expect(rows[2]).toHaveTextContent("mariadb-dump");
  expect(rows[2]).toHaveTextContent(B.source.known);
  expect(ipc.backupTools).toHaveBeenCalledTimes(1);
});

test("nothing is asked of the backend while the section is not shown", async () => {
  vi.mocked(ipc.backupTools).mockResolvedValue(STATE);
  const { rerender } = render(<BackupToolsSection shown={false} />);
  expect(ipc.backupTools).not.toHaveBeenCalled();
  rerender(<BackupToolsSection shown />);
  await screen.findByRole("list", { name: B.toolsLabel });
  // Hidden again then shown: the first scan is kept (Rescan scans again).
  rerender(<BackupToolsSection shown={false} />);
  rerender(<BackupToolsSection shown />);
  expect(ipc.backupTools).toHaveBeenCalledTimes(1);
});

test("add_folder_calls_backend_and_refreshes", async () => {
  vi.mocked(ipc.backupTools).mockResolvedValue(EMPTY);
  vi.mocked(ipc.backupToolsAddFolder).mockResolvedValue(STATE);
  render(<BackupToolsSection shown />);
  await screen.findByText(B.emptyTitle);
  await userEvent.click(screen.getByRole("button", { name: B.addFolder }));
  expect(ipc.backupToolsAddFolder).toHaveBeenCalledTimes(1);
  // No path ever goes to the backend: the folder dialog is opened by Rust.
  expect(vi.mocked(ipc.backupToolsAddFolder).mock.calls[0]).toEqual([]);
  expect(await within(toolsList()).findAllByRole("listitem")).toHaveLength(3);
  expect(within(foldersList()).getByText("/usr/lib/postgresql/16/bin")).toBeInTheDocument();
  expect(screen.queryByText(B.emptyTitle)).toBeNull();
});

test("cancelled_picker_changes_nothing", async () => {
  vi.mocked(ipc.backupTools).mockResolvedValue(STATE);
  vi.mocked(ipc.backupToolsAddFolder).mockResolvedValue(null);
  render(<BackupToolsSection shown />);
  await screen.findByRole("list", { name: B.toolsLabel });
  await userEvent.click(screen.getByRole("button", { name: B.addFolder }));
  expect(ipc.backupToolsAddFolder).toHaveBeenCalledTimes(1);
  expect(within(toolsList()).getAllByRole("listitem")).toHaveLength(3);
  expect(within(foldersList()).getAllByRole("listitem")).toHaveLength(1);
  expect(screen.queryByRole("alert")).toBeNull();
  expect(ipc.backupTools).toHaveBeenCalledTimes(1);
});

test("folder_without_tool_shows_the_error", async () => {
  vi.mocked(ipc.backupTools).mockResolvedValue(STATE);
  vi.mocked(ipc.backupToolsAddFolder).mockRejectedValue({
    kind: "invalid",
    message: "this folder holds no pg_dump, mysqldump or mariadb-dump",
  });
  render(<BackupToolsSection shown />);
  await screen.findByRole("list", { name: B.toolsLabel });
  const add = screen.getByRole("button", { name: B.addFolder });
  await userEvent.click(add);
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent("this folder holds no pg_dump, mysqldump or mariadb-dump");
  // Under the button, tied to it; the lists are unchanged.
  expect(add).toHaveAccessibleDescription(alert.textContent!);
  expect(within(toolsList()).getAllByRole("listitem")).toHaveLength(3);
  // The next try clears it.
  vi.mocked(ipc.backupToolsAddFolder).mockResolvedValue(null);
  await userEvent.click(add);
  expect(screen.queryByRole("alert")).toBeNull();
});

test("remove_only_added_folders", async () => {
  const two: BackupToolsState = { ...STATE, folders: ["/opt/pg16/bin", "/opt/mysql-8.0/bin"] };
  vi.mocked(ipc.backupTools).mockResolvedValue(two);
  vi.mocked(ipc.backupToolsRemoveFolder).mockResolvedValue({ ...STATE, folders: ["/opt/pg16/bin"] });
  render(<BackupToolsSection shown />);
  await screen.findByRole("list", { name: B.toolsLabel });
  // A tool found on the PATH or in a known place has no Remove: only added folders do.
  expect(within(toolsList()).queryByRole("button")).toBeNull();
  const removes = within(foldersList()).getAllByRole("button", { name: /Remove/ });
  expect(removes).toHaveLength(2);
  await userEvent.click(within(foldersList()).getByRole("button", { name: B.removeFolder("/opt/mysql-8.0/bin") }));
  // By index, never by path.
  expect(ipc.backupToolsRemoveFolder).toHaveBeenCalledWith(1);
  expect(within(foldersList()).getAllByRole("listitem")).toHaveLength(1);
  expect(within(foldersList()).queryByText("/opt/mysql-8.0/bin")).toBeNull();
});

test("rescan_reloads", async () => {
  vi.mocked(ipc.backupTools).mockResolvedValueOnce(EMPTY).mockResolvedValueOnce(STATE);
  render(<BackupToolsSection shown />);
  await screen.findByText(B.emptyTitle);
  await userEvent.click(screen.getByRole("button", { name: B.rescan }));
  expect(ipc.backupTools).toHaveBeenCalledTimes(2);
  expect(await within(toolsList()).findAllByRole("listitem")).toHaveLength(3);
});

test("a failed scan says so and Rescan tries again", async () => {
  vi.mocked(ipc.backupTools)
    .mockRejectedValueOnce({ kind: "io", message: "cannot read backup-tools.json" })
    .mockResolvedValueOnce(STATE);
  render(<BackupToolsSection shown />);
  expect(await screen.findByRole("alert")).toHaveTextContent(B.loadFailed("cannot read backup-tools.json"));
  await userEvent.click(screen.getByRole("button", { name: B.rescan }));
  expect(await within(toolsList()).findAllByRole("listitem")).toHaveLength(3);
  expect(screen.queryByRole("alert")).toBeNull();
});

test("empty_state_explains_how_to_install", async () => {
  vi.mocked(ipc.backupTools).mockResolvedValue(EMPTY);
  render(<BackupToolsSection shown />);
  expect(await screen.findByText(B.emptyTitle)).toBeInTheDocument();
  const help = screen.getByRole("list", { name: B.installLabel });
  const items = within(help).getAllByRole("listitem");
  expect(items).toHaveLength(B.install.length);
  const text = help.textContent ?? "";
  for (const pkg of ["postgresql-client", "default-mysql-client", "mariadb-client", "libpq", "mysql-client"]) {
    expect(text).toContain(pkg);
  }
  for (const system of ["Debian / Ubuntu", "Fedora", "Homebrew", "Windows"]) {
    expect(text).toContain(system);
  }
  expect(screen.getByText(B.noFolders)).toBeInTheDocument();
  expect(screen.queryByRole("list", { name: B.toolsLabel })).toBeNull();
});

test("a press while a call runs does not start a second one", async () => {
  vi.mocked(ipc.backupTools).mockResolvedValue(STATE);
  let release: (s: BackupToolsState | null) => void = () => {};
  vi.mocked(ipc.backupToolsAddFolder).mockReturnValue(new Promise((r) => (release = r)));
  render(<BackupToolsSection shown />);
  await screen.findByRole("list", { name: B.toolsLabel });
  const add = screen.getByRole("button", { name: B.addFolder });
  await userEvent.click(add);
  expect(add).toHaveAttribute("aria-disabled", "true");
  await userEvent.click(add);
  await userEvent.click(screen.getByRole("button", { name: B.rescan }));
  expect(ipc.backupToolsAddFolder).toHaveBeenCalledTimes(1);
  expect(ipc.backupTools).toHaveBeenCalledTimes(1);
  release(null);
  await vi.waitFor(() => expect(add).not.toHaveAttribute("aria-disabled"));
});

test("says_why_a_pg_dump_before_the_minimum_is_not_used", async () => {
  vi.mocked(ipc.backupTools).mockResolvedValue({
    ...STATE,
    tools: [tool({ id: "3333333333333333", version: "11.22" }), tool({})],
  });
  render(<BackupToolsSection shown />);
  const rows = await within(await screen.findByRole("list", { name: B.toolsLabel })).findAllByRole("listitem");
  expect(rows[0]).toHaveTextContent(B.tooOld(12));
  expect(rows[1]).not.toHaveTextContent(B.tooOld(12));
});
