import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { KEYMAP_ACTIONS, actionCapability, useAction } from "../../lib/keymap";
import { formatShortcut } from "../../lib/platform";
import { strings } from "../../lib/strings";
import type { BackupToolsState } from "../../lib/types";
import type { Workspace } from "../../stores/workspaces";
import { sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { useFlags } from "../../stores/flags";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { SettingsDialog } from "./SettingsDialog";

vi.mock("../../lib/ipc");

const platform = vi.hoisted(() => ({ mac: false }));
vi.mock("../../lib/platform", async (orig) => ({
  ...(await orig<typeof import("../../lib/platform")>()),
  isMac: () => platform.mac,
}));

beforeEach(() => {
  vi.resetAllMocks();
  platform.mac = false;
  delete document.documentElement.dataset.theme;
  useSettings.setState({ settings: DEFAULT_SETTINGS, confirmed: DEFAULT_SETTINGS, loaded: true, error: null });
  useFlags.setState({ sqlserver: false, redis: false, clickhouse: false });
  useWorkspaces.setState({ workspaces: [] });
  vi.mocked(ipc.settingsSet).mockImplementation(async (s) => s);
  vi.mocked(ipc.appVersion).mockResolvedValue("1.2.3");
});

const setup = () => {
  const onClose = vi.fn();
  render(<SettingsDialog onClose={onClose} />);
  return { onClose };
};

const SEC = strings.settings.sections;
/** Shows the section `name` (a tab of the dialog's section list). */
const openSection = (name: string) => userEvent.click(screen.getByRole("tab", { name }));
const setupKeymap = async () => {
  const r = setup();
  await openSection(SEC.keymap);
  return r;
};

test("settings_sections_and_fields: General, Table, Editor, Fonts & Themes, Backup Tools and Keymap, each with its labelled fields", async () => {
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, interfaceScale: 1.15, dataFontSize: 14, editorFontSize: 15 } });
  setup();
  const list = screen.getByRole("tablist", { name: strings.settings.sectionsLabel });
  expect(list).toHaveAttribute("aria-orientation", "vertical");
  const tabs = within(list).getAllByRole("tab");
  expect(tabs.map((t) => t.textContent)).toEqual([SEC.general, SEC.table, SEC.editor, SEC.fonts, SEC.backupTools, SEC.keymap]);
  // General is shown first; one Tab stop for the list (the selected section).
  expect(tabs[0]).toHaveAttribute("aria-selected", "true");
  expect(tabs.map((t) => t.tabIndex)).toEqual([0, -1, -1, -1, -1, -1]);
  const panel = () => screen.getByRole("tabpanel");
  expect(panel()).toHaveAccessibleName(SEC.general);
  expect(tabs[0]).toHaveAttribute("aria-controls", panel().id);
  expect(within(panel()).getByRole("checkbox", { name: strings.settings.systemTitleBar })).toBeInTheDocument();
  expect(within(panel()).getByText(strings.settings.license)).toBeInTheDocument();

  await openSection(SEC.table);
  expect(panel()).toHaveAccessibleName(SEC.table);
  expect(within(panel()).getByLabelText(strings.settings.pageSize)).toHaveValue(String(DEFAULT_SETTINGS.pageSize));
  expect(within(panel()).getByLabelText(strings.settings.exactCount)).toBeInTheDocument();
  // Every section stays mounted (drafts survive a switch); the others are hidden, each
  // tab controlling its own panel.
  const panels = document.querySelectorAll('[role="tabpanel"]');
  expect(panels).toHaveLength(6);
  expect([...panels].filter((p) => !(p as HTMLElement).hidden)).toEqual([panel()]);
  for (const t of tabs) {
    const own = document.getElementById(t.getAttribute("aria-controls") ?? "");
    expect(own).toHaveAttribute("role", "tabpanel");
    expect(own).toHaveAttribute("aria-labelledby", t.id);
  }
  expect(screen.queryByRole("checkbox", { name: strings.settings.systemTitleBar })).toBeNull();
  expect(
    screen.getByRole("checkbox", { name: strings.settings.systemTitleBar, hidden: true }).closest("[hidden]"),
  ).not.toBeNull();

  await openSection(SEC.editor);
  expect(within(panel()).getByRole("checkbox", { name: strings.settings.autoLimit })).toBeInTheDocument();
  expect(within(panel()).getByLabelText(strings.settings.autoLimitValue)).toBeInTheDocument();

  await openSection(SEC.fonts);
  const theme = within(panel()).getByRole("radiogroup", { name: strings.settings.theme });
  expect(within(theme).getAllByRole("radio").map((r) => r.getAttribute("value"))).toEqual(["system", "light", "dark"]);
  expect(within(theme).getByRole("radio", { name: strings.settings.themeSystem })).toBeChecked();
  expect(within(panel()).getByRole("combobox", { name: strings.settings.interfaceSize })).toHaveValue("1.15");
  expect(within(panel()).getByLabelText(strings.settings.dataFontSize)).toHaveValue("14");
  expect(within(panel()).getByLabelText(strings.settings.editorFontSize)).toHaveValue("15");
  expect(within(panel()).getByLabelText(strings.settings.fontFamily)).toBeInTheDocument();
  // The font size keys are named next to the sizes (Ctrl+= / Ctrl+-).
  expect(panel()).toHaveTextContent(strings.settings.fontSizeKeysHint("Ctrl+=", "Ctrl+-"));

  await openSection(SEC.keymap);
  // Grouped by where the shortcut acts; each action in its scope's group.
  const group = (scope: keyof typeof strings.settings.scopes) =>
    within(panel()).getByRole("group", { name: strings.settings.scopes[scope] });
  expect(within(group("global")).getByText(strings.keymap["palette.all"])).toBeInTheDocument();
  expect(within(group("tableTab")).getByText(strings.keymap["grid.commit"])).toBeInTheDocument();
  expect(within(group("filterBar")).getByText(strings.keymap["filters.toggle"])).toBeInTheDocument();
  expect(within(group("queryTab")).getByText(strings.keymap["query.save"])).toBeInTheDocument();
  expect(within(group("editor")).getByText(strings.keymap["editor.run"])).toBeInTheDocument();
  expect(within(group("connectionList")).getByText(strings.keymap["connections.search"])).toBeInTheDocument();
  expect(within(group("global")).queryByText(strings.keymap["editor.run"])).toBeNull();
});

test("an invalid draft and its error survive a section switch", async () => {
  setup();
  await openSection(SEC.table);
  const input = screen.getByLabelText(strings.settings.pageSize);
  await userEvent.clear(input);
  await userEvent.type(input, "6000");
  await openSection(SEC.fonts);
  await openSection(SEC.table);
  expect(screen.getByLabelText(strings.settings.pageSize)).toHaveValue("6000");
  expect(screen.getByLabelText(strings.settings.pageSize)).toHaveAttribute("aria-invalid", "true");
  expect(screen.getByText(strings.settings.range(50, 5000))).toBeVisible();
  expect(ipc.settingsSet).not.toHaveBeenCalled();
});

test("Tab never lands in a hidden section", async () => {
  setup();
  const dialog = screen.getByRole("dialog");
  for (let i = 0; i < 30; i++) {
    await userEvent.tab();
    expect(dialog).toContainElement(document.activeElement as HTMLElement);
    expect((document.activeElement as HTMLElement).closest("[hidden]")).toBeNull();
  }
  for (let i = 0; i < 10; i++) {
    await userEvent.tab({ shift: true });
    expect((document.activeElement as HTMLElement).closest("[hidden]")).toBeNull();
  }
});

test("the section list moves with the arrow keys, Home and End", async () => {
  setup();
  const tab = (name: string) => screen.getByRole("tab", { name });
  tab(SEC.general).focus();
  await userEvent.keyboard("{ArrowDown}");
  expect(tab(SEC.table)).toHaveFocus();
  expect(tab(SEC.table)).toHaveAttribute("aria-selected", "true");
  expect(screen.getByRole("tabpanel")).toHaveAccessibleName(SEC.table);
  await userEvent.keyboard("{End}");
  expect(tab(SEC.keymap)).toHaveFocus();
  await userEvent.keyboard("{ArrowDown}");
  expect(tab(SEC.general)).toHaveFocus();
  await userEvent.keyboard("{ArrowUp}");
  expect(tab(SEC.keymap)).toHaveFocus();
  await userEvent.keyboard("{Home}");
  expect(tab(SEC.general)).toHaveFocus();
  expect(tab(SEC.general)).toHaveAttribute("aria-selected", "true");
});

test("the Backup Tools section is listed, reached with the keyboard, and scans only once shown", async () => {
  vi.mocked(ipc.backupTools).mockResolvedValue({ pgDumpMinMajor: 12, folders: [], tools: [] });
  setup();
  // Every section is mounted: the hidden Backup Tools one asks the backend nothing yet.
  expect(ipc.backupTools).not.toHaveBeenCalled();
  const tab = (name: string) => screen.getByRole("tab", { name });
  tab(SEC.fonts).focus();
  await userEvent.click(tab(SEC.fonts));
  await userEvent.keyboard("{ArrowDown}");
  expect(tab(SEC.backupTools)).toHaveFocus();
  expect(tab(SEC.backupTools)).toHaveAttribute("aria-selected", "true");
  expect(screen.getByRole("tabpanel")).toHaveAccessibleName(SEC.backupTools);
  expect(await screen.findByText(strings.backupTools.emptyTitle)).toBeInTheDocument();
  expect(ipc.backupTools).toHaveBeenCalledTimes(1);
  await userEvent.keyboard("{ArrowDown}");
  expect(tab(SEC.keymap)).toHaveFocus();
});

test("interface_size_control_updates_zoom: choosing a size zooms the window at once and saves it", async () => {
  setup();
  await openSection(SEC.fonts);
  const size = screen.getByRole("combobox", { name: strings.settings.interfaceSize });
  expect(size).toHaveValue("1");
  const options = within(size).getAllByRole("option");
  expect(options.map((o) => o.textContent)).toEqual(["90%", "95%", "100%", "105%", "110%", "115%", "120%", "125%", "130%"]);
  await userEvent.selectOptions(size, "1.3");
  expect(ipc.windowSetZoom).toHaveBeenLastCalledWith(1.3);
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, interfaceScale: 1.3 });
  expect(size).toHaveValue("1.3");
  await userEvent.selectOptions(size, "0.95");
  expect(ipc.windowSetZoom).toHaveBeenLastCalledWith(0.95);
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, interfaceScale: 0.95 });
});

test("a stored scale off the 5 % grid shows its nearest step", async () => {
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, interfaceScale: 1.2999999523162842 } });
  setup();
  await openSection(SEC.fonts);
  expect(screen.getByRole("combobox", { name: strings.settings.interfaceSize })).toHaveValue("1.3");
});

test("the data font size is saved like the editor's", async () => {
  setup();
  await openSection(SEC.fonts);
  const input = screen.getByLabelText(strings.settings.dataFontSize);
  await userEvent.clear(input);
  await userEvent.type(input, "16{Enter}");
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, dataFontSize: 16 });
});

test("is a modal dialog labelled by its title with focus inside", async () => {
  setup();
  const dialog = screen.getByRole("dialog", { name: strings.settings.title });
  expect(dialog).toHaveAttribute("aria-modal", "true");
  expect(dialog).toContainElement(document.activeElement as HTMLElement);
  await screen.findByText(/1\.2\.3/);
});

test("changing the theme saves it and sets data-theme at once", async () => {
  setup();
  await openSection(SEC.fonts);
  await userEvent.click(screen.getByRole("radio", { name: strings.settings.themeDark }));
  expect(document.documentElement.dataset.theme).toBe("dark");
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...DEFAULT_SETTINGS, theme: "dark" });
});

test("an out-of-range page size shows an error and sends nothing", async () => {
  setup();
  await openSection(SEC.table);
  const input = screen.getByLabelText(strings.settings.pageSize);
  await userEvent.clear(input);
  await userEvent.click(input);
  await userEvent.paste("6000");
  expect(input).toHaveAttribute("aria-invalid", "true");
  const msg = document.getElementById(input.getAttribute("aria-describedby") ?? "");
  expect(msg).toHaveTextContent(strings.settings.range(50, 5000));
  expect(ipc.settingsSet).not.toHaveBeenCalled();
});

test("a non-integer value is rejected", async () => {
  setup();
  await openSection(SEC.fonts);
  const input = screen.getByLabelText(strings.settings.editorFontSize);
  await userEvent.clear(input);
  await userEvent.type(input, "1.5");
  expect(input).toHaveAttribute("aria-invalid", "true");
  expect(ipc.settingsSet).not.toHaveBeenCalled();
});

test("a valid number is saved and clears the error", async () => {
  setup();
  await openSection(SEC.table);
  const input = screen.getByLabelText(strings.settings.pageSize);
  await userEvent.clear(input);
  await userEvent.paste("6000");
  expect(input).toHaveAttribute("aria-invalid", "true");
  await userEvent.clear(input);
  await userEvent.paste("500");
  expect(input).not.toHaveAttribute("aria-invalid", "true");
  await userEvent.keyboard("{Enter}");
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, pageSize: 500 });
});

test("a number is saved on Enter or blur, not while typing", async () => {
  setup();
  await openSection(SEC.table);
  const input = screen.getByLabelText(strings.settings.pageSize);
  await userEvent.clear(input);
  await userEvent.type(input, "6");
  await userEvent.type(input, "0");
  await userEvent.type(input, "0");
  expect(input).toHaveValue("600");
  expect(ipc.settingsSet).not.toHaveBeenCalled();
  await userEvent.keyboard("{Enter}");
  expect(ipc.settingsSet).toHaveBeenCalledTimes(1);
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, pageSize: 600 });
  await openSection(SEC.fonts);
  const size = screen.getByLabelText(strings.settings.editorFontSize);
  await userEvent.clear(size);
  await userEvent.type(size, "16");
  expect(ipc.settingsSet).toHaveBeenCalledTimes(1);
  await userEvent.tab();
  expect(ipc.settingsSet).toHaveBeenCalledTimes(2);
  expect(ipc.settingsSet).toHaveBeenLastCalledWith(expect.objectContaining({ editorFontSize: 16 }));
});

test("an invalid number keeps its draft and error on Enter and blur, and sends nothing", async () => {
  setup();
  await openSection(SEC.table);
  const input = screen.getByLabelText(strings.settings.pageSize);
  await userEvent.clear(input);
  await userEvent.type(input, "6000");
  await userEvent.keyboard("{Enter}");
  await userEvent.tab();
  expect(input).toHaveAttribute("aria-invalid", "true");
  expect(input).toHaveValue("6000");
  expect(screen.getByText(strings.settings.range(50, 5000))).toBeInTheDocument();
  expect(ipc.settingsSet).not.toHaveBeenCalled();
});

test("Escape reverts a number draft without closing the dialog; without a draft it closes", async () => {
  const { onClose } = setup();
  await openSection(SEC.table);
  const input = screen.getByLabelText(strings.settings.pageSize);
  await userEvent.clear(input);
  await userEvent.type(input, "77");
  await userEvent.keyboard("{Escape}");
  expect(input).toHaveValue(String(DEFAULT_SETTINGS.pageSize));
  expect(onClose).not.toHaveBeenCalled();
  expect(ipc.settingsSet).not.toHaveBeenCalled();
  await userEvent.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalled();
});

test("the auto LIMIT checkbox is saved", async () => {
  setup();
  await openSection(SEC.editor);
  await userEvent.click(screen.getByRole("checkbox", { name: strings.settings.autoLimit }));
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, autoLimitDefault: true });
});

test("the system title bar checkbox is saved and says when it applies", async () => {
  setup();
  const box = screen.getByRole("checkbox", { name: strings.settings.systemTitleBar });
  expect(box).toHaveAccessibleDescription(strings.settings.systemTitleBarHint);
  await userEvent.click(box);
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, useSystemTitleBar: true });
});

test("settings_set_failure_reverts (#53): a failed save puts the fields back and says why", async () => {
  vi.mocked(ipc.settingsSet).mockRejectedValue({ kind: "io", message: "disk full" });
  setup();
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  // A checkbox, a radio and a number field: each shows the stored value again.
  const box = screen.getByRole("checkbox", { name: strings.settings.systemTitleBar });
  await userEvent.click(box);
  await vi.waitFor(() => expect(box).not.toBeChecked());
  expect(screen.getByRole("alert")).toHaveTextContent(strings.settings.saveFailed("disk full"));

  await openSection(SEC.fonts);
  const dark = screen.getByRole("radio", { name: strings.settings.themeDark });
  await userEvent.click(dark);
  await vi.waitFor(() => expect(dark).not.toBeChecked());
  expect(screen.getByRole("radio", { name: strings.settings.themeSystem })).toBeChecked();
  expect(document.documentElement.hasAttribute("data-theme")).toBe(false);

  await openSection(SEC.table);
  const page = screen.getByLabelText(strings.settings.pageSize);
  await userEvent.clear(page);
  await userEvent.type(page, "600{Enter}");
  await vi.waitFor(() => expect(page).toHaveValue(String(DEFAULT_SETTINGS.pageSize)));
  expect(screen.getByRole("alert")).toHaveTextContent(strings.settings.saveFailed("disk full"));

  // The next save that works clears the message.
  vi.mocked(ipc.settingsSet).mockImplementation(async (s) => s);
  await userEvent.clear(page);
  await userEvent.type(page, "600{Enter}");
  await vi.waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
  expect(page).toHaveValue("600");
});

test("the font family is saved on Enter or blur, not on each keystroke", async () => {
  setup();
  await openSection(SEC.fonts);
  const input = screen.getByLabelText(strings.settings.fontFamily);
  await userEvent.type(input, "JetBrains Mono, monospace");
  expect(ipc.settingsSet).not.toHaveBeenCalled();
  await userEvent.keyboard("{Enter}");
  expect(ipc.settingsSet).toHaveBeenCalledTimes(1);
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({
    ...DEFAULT_SETTINGS,
    editorFontFamily: "JetBrains Mono, monospace",
  });
  await userEvent.clear(input);
  await userEvent.type(input, '"Fira Code", monospace');
  expect(ipc.settingsSet).toHaveBeenCalledTimes(1);
  await userEvent.tab();
  expect(ipc.settingsSet).toHaveBeenCalledTimes(2);
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({
    ...DEFAULT_SETTINGS,
    editorFontFamily: '"Fira Code", monospace',
  });
});

test.each(["x; } .a { color: red", "url(x)", "a:b", '"Fira'])(
  "an invalid font family %s shows an error and is never sent",
  async (bad) => {
    setup();
    await openSection(SEC.fonts);
    const input = screen.getByLabelText(strings.settings.fontFamily);
    await userEvent.click(input);
    await userEvent.paste(bad);
    expect(input).toHaveAttribute("aria-invalid", "true");
    const msg = document.getElementById(input.getAttribute("aria-describedby") ?? "");
    expect(msg).toHaveTextContent(strings.settings.fontFamilyInvalid);
    await userEvent.keyboard("{Enter}");
    await userEvent.tab();
    expect(ipc.settingsSet).not.toHaveBeenCalled();
    // The text stays so it can be fixed.
    expect(input).toHaveValue(bad);
  },
);

test("clearing the font family saves the default", async () => {
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, editorFontFamily: "Fira Code" } });
  setup();
  await openSection(SEC.fonts);
  const input = screen.getByLabelText(strings.settings.fontFamily);
  await userEvent.clear(input);
  await userEvent.tab();
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, editorFontFamily: "" });
});

test("About shows the version, the license line and the repository as text", async () => {
  setup();
  expect(await screen.findByText(/1\.2\.3/)).toBeInTheDocument();
  expect(screen.getByText(strings.settings.license)).toBeInTheDocument();
  expect(screen.getByText(new RegExp(strings.settings.repositoryUrl))).toBeInTheDocument();
  expect(screen.queryByRole("link")).toBeNull();
});

/** The combination shown on the Keyboard row of `label`. */
const shortcutOf = (label: string) => screen.getByText(label).closest("li")?.querySelector("kbd")?.textContent;

test("lists every keymap action with the platform's modifier names", async () => {
  setup();
  await openSection(SEC.keymap);
  // Every action but those of a feature no engine of this build offers (hidden_actions_not_listed).
  for (const a of KEYMAP_ACTIONS) if (actionCapability(a.id) === null) expect(screen.getByText(a.label)).toBeInTheDocument();
  // jsdom is not macOS: Mod reads Ctrl.
  expect(shortcutOf(strings.keymap["editor.run"])).toBe("Ctrl+Enter");
  expect(shortcutOf(strings.keymap["editor.runAll"])).toBe("Ctrl+Shift+Enter");
  expect(shortcutOf(strings.keymap["settings.open"])).toBe("Ctrl+,");
  expect(shortcutOf(strings.keymap["query.new"])).toBe("Ctrl+T");
  expect(screen.getByRole("dialog").textContent).not.toMatch(/Mod/);
});

test("hidden_actions_not_listed: the Keymap section leaves out the actions of a feature no engine offers, until one does", async () => {
  const label = strings.keymap["processes.open"];
  const { unmount } = render(<SettingsDialog onClose={vi.fn()} />);
  await openSection(SEC.keymap);
  expect(screen.queryByText(label)).toBeNull();
  expect(screen.getByRole("dialog").textContent).not.toContain("Ctrl+.");
  unmount();
  // A connection that reports the capability (a later build) brings the action back.
  const ws = { id: "w1", dialect: "postgres", kind: "postgres", capabilities: { ...sqlCapabilities("postgres"), processes: true } };
  useWorkspaces.setState({ workspaces: [ws as unknown as Workspace] });
  await setupKeymap();
  expect(shortcutOf(label)).toBe("Ctrl+.");
});

test("hidden_action_keeps_its_key: its combination is refused to another action without naming the hidden action", async () => {
  await setupKeymap();
  await userEvent.click(changeButton(paletteLabel));
  await userEvent.keyboard("{Control>}.{/Control}");
  expect(screen.getByText(strings.settings.shortcutConflict(strings.settings.reservedKeysOwner))).toBeInTheDocument();
  expect(screen.getByRole("dialog").textContent).not.toContain(strings.keymap["processes.open"]);
  expect(ipc.settingsSet).not.toHaveBeenCalled();
});

test("the keyboard list shows a custom combination, and the default for an invalid entry", async () => {
  useSettings.setState({
    settings: { ...DEFAULT_SETTINGS, keymap: { "grid.commit": "Mod+Shift+S", "query.new": "Mod-N" } },
  });
  setup();
  await openSection(SEC.keymap);
  expect(shortcutOf(strings.keymap["grid.commit"])).toBe("Ctrl+Shift+S");
  expect(shortcutOf(strings.keymap["query.save"])).toBe("Ctrl+S");
  expect(shortcutOf(strings.keymap["query.new"])).toBe("Ctrl+T");
});

/** Every combination a row shows (its default and alternates, or the custom one). */
const shortcutsOf = (label: string) =>
  [...(screen.getByText(label).closest("li")?.querySelectorAll("kbd") ?? [])].map((k) => k.textContent);

test("shortcut_alternates_listed: a row shows every default combination; a custom one replaces them (#90)", async () => {
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "tab.previous": "Alt+P" } } });
  setup();
  await openSection(SEC.keymap);
  expect(shortcutsOf(strings.keymap["tab.next"])).toEqual(["Ctrl+Tab", "Ctrl+]", "Ctrl+PageDown"]);
  expect(shortcutsOf(strings.keymap["editor.format"])).toEqual(["Ctrl+I", "Ctrl+Shift+F"]);
  expect(shortcutsOf(strings.keymap["font.increase"])).toEqual(["Ctrl+=", "Ctrl+Shift+=", "Ctrl+Num +"]);
  expect(shortcutsOf(strings.keymap["tab.previous"])).toEqual(["Alt+P"]);
  // The labels name no key of their own: the list shows the keys (#90).
  for (const a of KEYMAP_ACTIONS) expect(a.label, a.id).not.toMatch(/Ctrl\+|⌘/);
});

test("saved_binding_collision_flagged: a custom binding equal to another action's new default is flagged, not rewritten", async () => {
  // Saved before #90, when Ctrl+Shift+P was free: it is now Preview's default (table tabs).
  useSettings.setState({
    settings: { ...DEFAULT_SETTINGS, keymap: { "grid.copyCells": "Mod+Shift+P" } },
    confirmed: DEFAULT_SETTINGS,
  });
  setup();
  await openSection(SEC.keymap);
  const row = screen.getByText(strings.keymap["grid.copyCells"]).closest("li") as HTMLElement;
  expect(row).toHaveTextContent(strings.settings.shortcutCollision(strings.keymap["grid.preview"]));
  expect(shortcutOf(strings.keymap["grid.copyCells"])).toBe("Ctrl+Shift+P");
  // A row without a collision says nothing; nothing is saved by just showing the list.
  const commit = screen.getByText(strings.keymap["grid.commit"]).closest("li") as HTMLElement;
  expect(commit.querySelector('[role="status"]')).toBeNull();
  expect(ipc.settingsSet).not.toHaveBeenCalled();
});

test("Escape closes, even when focus is outside the dialog", async () => {
  const { onClose } = setup();
  (document.activeElement as HTMLElement).blur();
  await userEvent.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledTimes(1);
});

test("the Close button closes", async () => {
  const { onClose } = setup();
  await userEvent.click(screen.getByRole("button", { name: strings.settings.close }));
  expect(onClose).toHaveBeenCalledTimes(1);
});

test("Tab cycles inside the dialog", async () => {
  setup();
  const dialog = screen.getByRole("dialog");
  for (let i = 0; i < 40; i++) {
    await userEvent.tab();
    expect(dialog).toContainElement(document.activeElement as HTMLElement);
  }
});

test("after a click on the background (focus on body), Tab and Shift+Tab come back to Close; Shift+Tab from Close wraps to the last field", async () => {
  render(
    <>
      <button type="button">behind</button>
      <SettingsDialog onClose={vi.fn()} />
      <button type="button">after</button>
    </>,
  );
  const close = screen.getByRole("button", { name: strings.settings.close });
  await userEvent.click(screen.getByRole("dialog"));
  (document.activeElement as HTMLElement).blur();
  await userEvent.tab();
  expect(close).toHaveFocus();
  (document.activeElement as HTMLElement).blur();
  await userEvent.tab({ shift: true });
  expect(close).toHaveFocus();
  // From Close, Shift+Tab wraps to the shown section's last stop; the unselected sections are no stops.
  await userEvent.tab({ shift: true });
  const panel = screen.getByRole("tabpanel");
  expect(panel).toContainElement(document.activeElement as HTMLElement);
  await userEvent.tab();
  expect(close).toHaveFocus();
  await userEvent.tab();
  expect(screen.getByRole("tab", { name: SEC.general })).toHaveFocus();
  await userEvent.tab();
  expect(panel).toContainElement(document.activeElement as HTMLElement);
});

/** The button of combination `i` of a row (0: its main one, then its alternates, #156). */
const changeButton = (label: string, i = 0) => {
  // The names of the row's buttons start with this ("…: <label> (" then the keys).
  const prefix = strings.settings.changeShortcutFor(label, "").slice(0, -1);
  return screen.getAllByRole("button", { name: (name) => name.startsWith(prefix) })[i];
};
const queryReset = (label: string) => screen.queryByRole("button", { name: strings.settings.resetShortcutFor(label) });
const paletteLabel = strings.keymap["palette.all"];

test("recording a combination saves it and the label updates", async () => {
  await setupKeymap();
  await userEvent.click(changeButton(paletteLabel));
  expect(screen.getByText(strings.settings.recording)).toBeInTheDocument();
  await userEvent.keyboard("{Control>}{Shift>}y{/Shift}{/Control}");
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...DEFAULT_SETTINGS, keymap: { "palette.all": "Mod+Shift+Y" } });
  expect(shortcutOf(paletteLabel)).toBe("Ctrl+Shift+Y");
  expect(screen.queryByText(strings.settings.recording)).toBeNull();
});

test("recording follows the layout's letter, and the physical key on a non-Latin layout", async () => {
  await setupKeymap();
  const key = (init: KeyboardEventInit) =>
    document.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }));
  // AZERTY: the key at QWERTY's Q types "a" (Ctrl+Shift+Z would be the editor's redo, #41).
  await userEvent.click(changeButton(paletteLabel));
  await act(async () => key({ code: "KeyQ", key: "A", ctrlKey: true, shiftKey: true }));
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, keymap: { "palette.all": "Mod+Shift+A" } });
  expect(shortcutOf(paletteLabel)).toBe("Ctrl+Shift+A");
  // Russian: the key at QWERTY's J types "о" and records as J.
  await userEvent.click(changeButton(paletteLabel));
  await act(async () => key({ code: "KeyJ", key: "о", ctrlKey: true, shiftKey: true }));
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, keymap: { "palette.all": "Mod+Shift+J" } });
  // Digits by position (AZERTY types "è" there without Shift).
  await userEvent.click(changeButton(paletteLabel));
  await act(async () => key({ code: "Digit7", key: "è", ctrlKey: true, shiftKey: true }));
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, keymap: { "palette.all": "Mod+Shift+7" } });
});

test("recording names punctuation as the layout types it, Shift included in the character (#105)", async () => {
  await setupKeymap();
  const key = (init: KeyboardEventInit) =>
    document.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }));
  // Dvorak: the key at QWERTY's Z types ";".
  await userEvent.click(changeButton(paletteLabel));
  await act(async () => key({ code: "KeyZ", key: ";", ctrlKey: true }));
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, keymap: { "palette.all": "Mod+;" } });
  expect(shortcutOf(paletteLabel)).toBe("Ctrl+;");
  // QWERTZ: Ctrl+Shift+7 types "/": that is Ctrl+/, the comment's key, refused.
  await userEvent.click(changeButton(paletteLabel));
  await act(async () => key({ code: "Digit7", key: "/", ctrlKey: true, shiftKey: true }));
  expect(screen.getByText(strings.settings.shortcutConflict(strings.keymap["editor.comment"]))).toBeInTheDocument();
  // QWERTZ: Ctrl + the "+" key is Ctrl+Shift+= (font size up, #132), refused.
  await act(async () => key({ code: "BracketRight", key: "+", ctrlKey: true }));
  expect(screen.getByText(strings.settings.shortcutConflict(strings.keymap["font.increase"]))).toBeInTheDocument();
  expect(ipc.settingsSet).toHaveBeenCalledTimes(1);
});

test("recording on a non-Latin layout names punctuation by US position, after a letter typed (#131)", async () => {
  await setupKeymap();
  const key = (init: KeyboardEventInit) =>
    document.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }));
  // Russian: a letter typed ("а", refused: no modifier), then Ctrl + the "/" keycap (it types
  // "."): Ctrl+/, the comment's key, refused.
  await userEvent.click(changeButton(paletteLabel));
  await act(async () => key({ code: "KeyF", key: "а" }));
  await act(async () => key({ code: "Slash", key: ".", ctrlKey: true }));
  expect(screen.getByText(strings.settings.shortcutConflict(strings.keymap["editor.comment"]))).toBeInTheDocument();
  expect(ipc.settingsSet).not.toHaveBeenCalled();
  // Hebrew: Ctrl + the Q keycap (it types "/") is Ctrl+Q.
  await act(async () => key({ code: "KeyA", key: "ש" }));
  await act(async () => key({ code: "KeyQ", key: "/", ctrlKey: true }));
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, keymap: { "palette.all": "Mod+Q" } });
});

test("a combination used by another action is refused with its label and saves nothing", async () => {
  await setupKeymap();
  await userEvent.click(changeButton(paletteLabel));
  await userEvent.keyboard("{Control>}k{/Control}");
  expect(screen.getByText(strings.settings.shortcutConflict(strings.keymap["database.open"]))).toBeInTheDocument();
  expect(ipc.settingsSet).not.toHaveBeenCalled();
  // Still recording (the button shows the prompt): its name keeps the combination it holds.
  expect(changeButton(paletteLabel)).toHaveAccessibleName(strings.settings.changeShortcutFor(paletteLabel, "Ctrl+P"));
  await userEvent.keyboard("{Escape}");
  expect(shortcutOf(paletteLabel)).toBe("Ctrl+P");
});

test("results_grid_keys_vs_query_tab (#141): a grid key the SQL results grid reads is refused on the SQL tab's keys, and back", async () => {
  // Ctrl+S commits a table tab; moved off it, the row details still may not take it: the
  // SQL tab's results grid reads the row details key, and Ctrl+S saves the query there.
  const moved = { "grid.commit": "Alt+S" };
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: moved }, confirmed: DEFAULT_SETTINGS });
  await setupKeymap();
  const details = strings.keymap["grid.rowDetails"];
  const save = strings.keymap["query.save"];
  await userEvent.click(changeButton(details));
  await userEvent.keyboard("{Control>}s{/Control}");
  expect(screen.getByText(strings.settings.shortcutConflict(save))).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  expect(shortcutOf(details)).toBe("Ctrl+Space");
  // Copy cells likewise.
  await userEvent.click(changeButton(strings.keymap["grid.copyCells"]));
  await userEvent.keyboard("{Control>}s{/Control}");
  expect(screen.getByText(strings.settings.shortcutConflict(save))).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  // And back: Save query may not take the row details' key.
  await userEvent.click(changeButton(save));
  await userEvent.keyboard("{Control>} {/Control}");
  expect(screen.getByText(strings.settings.shortcutConflict(details))).toBeInTheDocument();
  expect(changeButton(save)).toHaveAccessibleName(strings.settings.changeShortcutFor(save, "Ctrl+S"));
  expect(ipc.settingsSet).not.toHaveBeenCalled();
  // A key of table tabs only (Preview, Ctrl+Shift+P) is still free for Save query (Ctrl+D,
  // Duplicate rows, is the SQL editor's select next occurrence, #41).
  await userEvent.keyboard("{Control>}{Shift>}p{/Shift}{/Control}");
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...DEFAULT_SETTINGS, keymap: { ...moved, "query.save": "Mod+Shift+P" } });
  expect(shortcutOf(save)).toBe("Ctrl+Shift+P");
});

test("a saved grid key on the SQL tab's keys is flagged, not rewritten (#141)", async () => {
  const keymap = { "grid.commit": "Alt+S", "grid.rowDetails": "Mod+S" };
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap }, confirmed: DEFAULT_SETTINGS });
  await setupKeymap();
  const row = screen.getByText(strings.keymap["grid.rowDetails"]).closest("li") as HTMLElement;
  expect(row).toHaveTextContent(strings.settings.shortcutCollision(strings.keymap["query.save"]));
  expect(shortcutOf(strings.keymap["grid.rowDetails"])).toBe("Ctrl+S");
  expect(ipc.settingsSet).not.toHaveBeenCalled();
});

test("grid_keys_refused (#149): a key the focused grid keeps for itself is refused, unless the action reads it first", async () => {
  await setupKeymap();
  const save = strings.keymap["query.save"];
  const refused = strings.settings.shortcutConflict(strings.settings.gridKeysOwner);
  // Ctrl+A selects all in the grid, Ctrl+↑ goes to the first row, Ctrl+Escape clears.
  await userEvent.click(changeButton(save));
  await userEvent.keyboard("{Control>}a{/Control}");
  expect(screen.getByText(refused)).toBeInTheDocument();
  await userEvent.keyboard("{Control>}{ArrowUp}{/Control}");
  expect(screen.getByText(refused)).toBeInTheDocument();
  await userEvent.keyboard("{Control>}{Escape}{/Control}");
  expect(screen.getByText(refused)).toBeInTheDocument();
  expect(ipc.settingsSet).not.toHaveBeenCalled();
  await userEvent.keyboard("{Escape}");
  expect(shortcutOf(save)).toBe("Ctrl+S");
  // Back listens before the grid (capture phase): Alt+↑ is free for it.
  const back = strings.keymap["nav.back"];
  await userEvent.click(changeButton(back));
  await userEvent.keyboard("{Alt>}{ArrowUp}{/Alt}");
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...DEFAULT_SETTINGS, keymap: { "nav.back": "Alt+ArrowUp" } });
});

test("grid keys and alternates (#149, #156): a grid key saved as an alternate is flagged, and refused when recorded", async () => {
  useSettings.setState({
    settings: { ...DEFAULT_SETTINGS, keymap: { "tab.next": "Ctrl+Tab Mod+A Mod+PageDown" } },
    confirmed: DEFAULT_SETTINGS,
  });
  await setupKeymap();
  const label = strings.keymap["tab.next"];
  const row = screen.getByText(label).closest("li") as HTMLElement;
  expect(row).toHaveTextContent(strings.settings.shortcutCollision(strings.settings.gridKeysOwner));
  await userEvent.click(queryReset(label) as HTMLElement);
  expect(row).not.toHaveTextContent(strings.settings.shortcutCollision(strings.settings.gridKeysOwner));
  // Recording Ctrl+A in the second combination's place is refused with the same owner.
  await userEvent.click(changeButton(label, 1));
  await userEvent.keyboard("{Control>}a{/Control}");
  expect(screen.getByRole("alert")).toHaveTextContent(strings.settings.shortcutConflict(strings.settings.gridKeysOwner));
  expect(ipc.settingsSet).toHaveBeenCalledTimes(1); // the Reset only
});

test("a saved binding on a grid key is flagged, not rewritten (#149)", async () => {
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "query.save": "Mod+A" } }, confirmed: DEFAULT_SETTINGS });
  await setupKeymap();
  const row = screen.getByText(strings.keymap["query.save"]).closest("li") as HTMLElement;
  expect(row).toHaveTextContent(strings.settings.shortcutCollision(strings.settings.gridKeysOwner));
  expect(shortcutOf(strings.keymap["query.save"])).toBe("Ctrl+A");
  expect(ipc.settingsSet).not.toHaveBeenCalled();
  // Reset brings the default back, and the warning goes.
  await userEvent.click(queryReset(strings.keymap["query.save"])!);
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...DEFAULT_SETTINGS, keymap: {} });
  expect(shortcutOf(strings.keymap["query.save"])).toBe("Ctrl+S");
  expect(row).not.toHaveTextContent(strings.settings.shortcutCollision(strings.settings.gridKeysOwner));
});

test("editor_keys_refused (#41): Ctrl+F for an editor action is the editor's find; the clipboard keys for any action", async () => {
  await setupKeymap();
  const run = strings.keymap["editor.run"];
  const inEditor = strings.settings.shortcutConflict(strings.settings.editorKeysOwner);
  await userEvent.click(changeButton(run));
  await userEvent.keyboard("{Control>}f{/Control}");
  expect(screen.getByText(inEditor)).toBeInTheDocument();
  // Undo, select next occurrence: CodeMirror's too; for Save query as well (it acts there).
  await userEvent.keyboard("{Control>}z{/Control}");
  expect(screen.getByText(inEditor)).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  expect(shortcutOf(run)).toBe("Ctrl+Enter");
  const save = strings.keymap["query.save"];
  await userEvent.click(changeButton(save));
  await userEvent.keyboard("{Control>}d{/Control}");
  expect(screen.getByText(inEditor)).toBeInTheDocument();
  // Copy, cut and paste are nobody's, whatever the scope.
  await userEvent.keyboard("{Control>}c{/Control}");
  expect(screen.getByText(strings.settings.shortcutConflict(strings.settings.clipboardKeysOwner))).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  await userEvent.click(changeButton(strings.keymap["filters.add"]));
  await userEvent.keyboard("{Control>}v{/Control}");
  expect(screen.getByText(strings.settings.shortcutConflict(strings.settings.clipboardKeysOwner))).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  expect(ipc.settingsSet).not.toHaveBeenCalled();
  // A table tab action never acts in the editor: Ctrl+Shift+L (select all matches there) is
  // free for Preview.
  await userEvent.click(changeButton(strings.keymap["grid.preview"]));
  await userEvent.keyboard("{Control>}{Shift>}l{/Shift}{/Control}");
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...DEFAULT_SETTINGS, keymap: { "grid.preview": "Mod+Shift+L" } });
});

test("a saved binding on an editor key is flagged, not rewritten (#41)", async () => {
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "editor.format": "Mod+F" } }, confirmed: DEFAULT_SETTINGS });
  await setupKeymap();
  const format = strings.keymap["editor.format"];
  const row = screen.getByText(format).closest("li") as HTMLElement;
  expect(row).toHaveTextContent(strings.settings.shortcutCollision(strings.settings.editorKeysOwner));
  expect(shortcutOf(format)).toBe("Ctrl+F");
  expect(ipc.settingsSet).not.toHaveBeenCalled();
  await userEvent.click(queryReset(format)!);
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...DEFAULT_SETTINGS, keymap: {} });
  expect(row).not.toHaveTextContent(strings.settings.shortcutCollision(strings.settings.editorKeysOwner));
});

test("every combination is checked (#41, #156): a saved alternate on an editor key is flagged on its button, not rewritten", async () => {
  const editorKey = strings.settings.shortcutCollision(strings.settings.editorKeysOwner);
  // Ctrl+Shift+G (find previous) as Format's alternate; Ctrl+G (find next) as Next tab's second.
  const keymap = { "editor.format": "Mod+I Mod+Shift+G", "tab.next": "Ctrl+Tab Mod+G Mod+PageDown" };
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap }, confirmed: DEFAULT_SETTINGS });
  await setupKeymap();
  for (const [id, at] of [["editor.format", 1], ["tab.next", 1]] as const) {
    const label = strings.keymap[id];
    const row = screen.getByText(label).closest("li") as HTMLElement;
    expect(row, id).toHaveTextContent(editorKey);
    const note = within(row).getByText(editorKey);
    // The colliding combination's button points at the note; the others do not.
    expect(changeButton(label, at)).toHaveAttribute("aria-describedby", note.id);
    expect(changeButton(label, 0)).not.toHaveAttribute("aria-describedby");
  }
  expect(ipc.settingsSet).not.toHaveBeenCalled();
  const next = strings.keymap["tab.next"];
  await userEvent.click(queryReset(next)!);
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...DEFAULT_SETTINGS, keymap: { "editor.format": "Mod+I Mod+Shift+G" } });
  expect(screen.getByText(next).closest("li")).not.toHaveTextContent(editorKey);
  // An action's key comes first: Ctrl+D as Next tab's alternate is Duplicate rows'.
  act(() => useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "tab.next": "Ctrl+Tab Mod+D" } } }));
  expect(screen.getByText(next).closest("li")).toHaveTextContent(
    strings.settings.shortcutCollision(strings.keymap["grid.duplicateRows"]),
  );
});

test("every button refuses the built-in keys (#41, #156): Next tab's alternates may not take Ctrl+Z or Ctrl+V", async () => {
  await setupKeymap();
  const next = strings.keymap["tab.next"];
  await userEvent.click(changeButton(next, 1));
  await userEvent.keyboard("{Control>}z{/Control}");
  expect(screen.getByText(strings.settings.shortcutConflict(strings.settings.editorKeysOwner))).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  await userEvent.click(changeButton(next, 2));
  await userEvent.keyboard("{Control>}v{/Control}");
  expect(screen.getByText(strings.settings.shortcutConflict(strings.settings.clipboardKeysOwner))).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  expect(ipc.settingsSet).not.toHaveBeenCalled();
});

test("a combination the grammar rejects shows an inline error and saves nothing", async () => {
  await setupKeymap();
  await userEvent.click(changeButton(paletteLabel));
  await userEvent.keyboard("k");
  expect(screen.getByText(strings.settings.shortcutInvalid)).toBeInTheDocument();
  expect(ipc.settingsSet).not.toHaveBeenCalled();
});

test("Escape cancels recording without closing the dialog", async () => {
  const { onClose } = await setupKeymap();
  await userEvent.click(changeButton(paletteLabel));
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByText(strings.settings.recording)).toBeNull();
  expect(onClose).not.toHaveBeenCalled();
  expect(ipc.settingsSet).not.toHaveBeenCalled();
  await userEvent.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledTimes(1);
});

test("modifier-only presses are ignored while recording", async () => {
  await setupKeymap();
  await userEvent.click(changeButton(paletteLabel));
  await userEvent.keyboard("{Control>}{Shift>}{Alt>}");
  expect(screen.getByText(strings.settings.recording)).toBeInTheDocument();
  expect(screen.queryByText(strings.settings.shortcutInvalid)).toBeNull();
  expect(ipc.settingsSet).not.toHaveBeenCalled();
  await userEvent.keyboard("{/Alt}{/Shift}{/Control}");
});

test("Reset appears only for an overridden action and removes the override", async () => {
  useSettings.setState({
    settings: { ...DEFAULT_SETTINGS, keymap: { "palette.all": "Mod+Shift+K", "grid.commit": "Mod+Shift+S" } },
    confirmed: DEFAULT_SETTINGS,
  });
  await setupKeymap();
  expect(queryReset(strings.keymap["query.new"])).toBeNull();
  await userEvent.click(queryReset(paletteLabel) as HTMLElement);
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...DEFAULT_SETTINGS, keymap: { "grid.commit": "Mod+Shift+S" } });
  expect(shortcutOf(paletteLabel)).toBe("Ctrl+P");
});

test("Reset is refused when the default is now used by another action (rebind, take, reset)", async () => {
  const newQuery = strings.keymap["query.new"];
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "query.new": "Mod+N" } }, confirmed: DEFAULT_SETTINGS });
  await setupKeymap();
  // Mod+T is free once New query moved to Mod+N: the palette takes it.
  await userEvent.click(changeButton(paletteLabel));
  await userEvent.keyboard("{Control>}t{/Control}");
  expect(ipc.settingsSet).toHaveBeenCalledTimes(1);
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, keymap: { "query.new": "Mod+N", "palette.all": "Mod+T" } });
  // Resetting New query would bring Mod+T back for two global actions.
  await userEvent.click(queryReset(newQuery) as HTMLElement);
  expect(screen.getByRole("alert")).toHaveTextContent(strings.settings.shortcutConflict(paletteLabel));
  expect(ipc.settingsSet).toHaveBeenCalledTimes(1);
  expect(shortcutOf(newQuery)).toBe("Ctrl+N");
  expect(shortcutOf(paletteLabel)).toBe("Ctrl+T");
});

test("Reset is refused when an alternate default is now used by another action", async () => {
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  const previous = strings.keymap["workspace.previous"];
  // 1. Previous connection rebound: Mod+Shift+[ and Mod+Shift+PageUp are free.
  useSettings.setState({
    settings: { ...DEFAULT_SETTINGS, keymap: { "workspace.previous": "Alt+P" } },
    confirmed: DEFAULT_SETTINGS,
  });
  await setupKeymap();
  // 2. The palette takes the alternate.
  await userEvent.click(changeButton(paletteLabel));
  await userEvent.keyboard("{Control>}{Shift>}[PageUp]{/Shift}{/Control}");
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({
    ...DEFAULT_SETTINGS,
    keymap: { "workspace.previous": "Alt+P", "palette.all": "Mod+Shift+PageUp" },
  });
  // 3. Resetting would bind Mod+Shift+PageUp twice: refused like any conflict.
  await userEvent.click(queryReset(previous) as HTMLElement);
  expect(screen.getByRole("alert")).toHaveTextContent(strings.settings.shortcutConflict(paletteLabel));
  expect(ipc.settingsSet).toHaveBeenCalledTimes(1);
  expect(shortcutOf(previous)).toBe("Alt+P");
});

test("Reset is refused when the default would conflict on the other platform", async () => {
  // On Linux Meta+T is free next to Mod+T, but on macOS Meta+T is Mod+T.
  const newQuery = strings.keymap["query.new"];
  useSettings.setState({
    settings: { ...DEFAULT_SETTINGS, keymap: { "query.new": "Mod+N", "palette.all": "Meta+T" } },
    confirmed: DEFAULT_SETTINGS,
  });
  await setupKeymap();
  await userEvent.click(queryReset(newQuery) as HTMLElement);
  expect(screen.getByRole("alert")).toHaveTextContent(strings.settings.shortcutConflict(paletteLabel));
  expect(ipc.settingsSet).not.toHaveBeenCalled();
});

test("a combination that conflicts on the other platform is refused (Meta+T is Mod+T on macOS)", async () => {
  await setupKeymap();
  await userEvent.click(changeButton(paletteLabel));
  await userEvent.keyboard("{Meta>}t{/Meta}");
  expect(screen.getByText(strings.settings.shortcutConflict(strings.keymap["query.new"]))).toBeInTheDocument();
  expect(ipc.settingsSet).not.toHaveBeenCalled();
});

test("Shift alone is not a modifier: Shift+K is refused as invalid", async () => {
  await setupKeymap();
  await userEvent.click(changeButton(paletteLabel));
  await userEvent.keyboard("{Shift>}k{/Shift}");
  expect(screen.getByText(strings.settings.shortcutInvalid)).toBeInTheDocument();
  expect(ipc.settingsSet).not.toHaveBeenCalled();
});

test("recording the default combination removes the override instead of storing it", async () => {
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "palette.all": "Mod+Shift+K" } }, confirmed: DEFAULT_SETTINGS });
  await setupKeymap();
  await userEvent.click(changeButton(paletteLabel));
  await userEvent.keyboard("{Control>}p{/Control}");
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...DEFAULT_SETTINGS, keymap: {} });
});

test("Tab without modifiers cancels recording; Ctrl+Tab style combinations are candidates", async () => {
  await setupKeymap();
  await userEvent.click(changeButton(paletteLabel));
  await userEvent.keyboard("{Tab}");
  expect(screen.queryByText(strings.settings.recording)).toBeNull();
  await userEvent.click(changeButton(paletteLabel));
  await userEvent.keyboard("{Alt>}{Tab}{/Alt}");
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...DEFAULT_SETTINGS, keymap: { "palette.all": "Alt+Tab" } });
});

test("recording the default combination in another spelling stores no override (Ctrl+Tab for tab.next)", async () => {
  await setupKeymap();
  const label = strings.keymap["tab.next"];
  await userEvent.click(changeButton(label));
  await userEvent.keyboard("{Control>}{Tab}{/Control}");
  expect(queryReset(label)).toBeNull();
  expect(ipc.settingsSet).not.toHaveBeenCalled();
});

test("an override spelled differently from the default is removed when its default is recorded", async () => {
  // The whole list, spelled otherwise: Mod+Tab is Ctrl+Tab off macOS.
  useSettings.setState({
    settings: { ...DEFAULT_SETTINGS, keymap: { "tab.next": "Mod+Tab Mod+] Mod+PageDown" } },
    confirmed: DEFAULT_SETTINGS,
  });
  await setupKeymap();
  expect(queryReset(strings.keymap["tab.next"])).toBeNull();
});

test("on macOS Meta records as Mod and Ctrl stays Ctrl", async () => {
  platform.mac = true;
  await setupKeymap();
  await userEvent.click(changeButton(paletteLabel));
  await userEvent.keyboard("{Meta>}{Shift>}y{/Shift}{/Meta}");
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, keymap: { "palette.all": "Mod+Shift+Y" } });
  await userEvent.click(changeButton(strings.keymap["tab.close"]));
  await userEvent.keyboard("{Control>}j{/Control}");
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({
    ...DEFAULT_SETTINGS,
    keymap: { "palette.all": "Mod+Shift+Y", "tab.close": "Ctrl+J" },
  });
});

test("single_alternate_rebind: one combination of a row is recorded on its own, the others kept (#156)", async () => {
  await setupKeymap();
  const label = strings.keymap["tab.next"];
  // Each combination is its own button, named with the keys it shows.
  expect(changeButton(label, 1)).toHaveAccessibleName(strings.settings.changeShortcutFor(label, "Ctrl+]"));
  await userEvent.click(changeButton(label, 1));
  expect(changeButton(label, 1)).toHaveTextContent(strings.settings.recording);
  await userEvent.keyboard("{Control>}j{/Control}");
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, keymap: { "tab.next": "Ctrl+Tab Mod+J Mod+PageDown" } });
  expect(shortcutsOf(label)).toEqual(["Ctrl+Tab", "Ctrl+J", "Ctrl+PageDown"]);
  // Then the main one: the edited alternate stays.
  await userEvent.click(changeButton(label, 0));
  await userEvent.keyboard("{Alt>}n{/Alt}");
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, keymap: { "tab.next": "Alt+N Mod+J Mod+PageDown" } });
  expect(shortcutsOf(label)).toEqual(["Alt+N", "Ctrl+J", "Ctrl+PageDown"]);
  // Reset brings every default back.
  await userEvent.click(queryReset(label) as HTMLElement);
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, keymap: {} });
  expect(shortcutsOf(label)).toEqual(["Ctrl+Tab", "Ctrl+]", "Ctrl+PageDown"]);
});

const removeButton = (label: string, keys: string) =>
  screen.queryByRole("button", { name: strings.settings.removeShortcutFor(label, keys) });

test("remove_combination: each combination of an action can be removed on its own (#432)", async () => {
  await setupKeymap();
  const label = strings.keymap["tab.next"];
  // Named with the action and the combination; keyboard reachable (a real button).
  expect(removeButton(label, "Ctrl+]")).toBeInTheDocument();
  await userEvent.click(removeButton(label, "Ctrl+]") as HTMLElement);
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, keymap: { "tab.next": "Ctrl+Tab Mod+PageDown" } });
  expect(shortcutsOf(label)).toEqual(["Ctrl+Tab", "Ctrl+PageDown"]);
  // The focus lands on a combination still there.
  await vi.waitFor(() => expect(changeButton(label, 1)).toHaveFocus());
  // Remove the main one with the keyboard: the other becomes the only one, and has no remove control.
  (removeButton(label, "Ctrl+Tab") as HTMLElement).focus();
  await userEvent.keyboard("{Enter}");
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, keymap: { "tab.next": "Mod+PageDown" } });
  expect(shortcutsOf(label)).toEqual(["Ctrl+PageDown"]);
  // The last one can go too: the entry is empty (not deleted, which would mean the defaults).
  await userEvent.click(removeButton(label, "Ctrl+PageDown") as HTMLElement);
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, keymap: { "tab.next": "" } });
  expect(screen.getByRole("button", { name: strings.settings.setShortcutFor(label) })).toHaveTextContent(strings.settings.noShortcut);
  await vi.waitFor(() => expect(screen.getByRole("button", { name: strings.settings.setShortcutFor(label) })).toHaveFocus());
  // A combination can be recorded on it again.
  await userEvent.click(screen.getByRole("button", { name: strings.settings.setShortcutFor(label) }));
  await userEvent.keyboard("{Alt>}m{/Alt}");
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, keymap: { "tab.next": "Alt+M" } });
  await userEvent.click(removeButton(label, "Alt+M") as HTMLElement);
  // Reset brings every default back.
  await userEvent.click(queryReset(label) as HTMLElement);
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, keymap: {} });
  expect(shortcutsOf(label)).toEqual(["Ctrl+Tab", "Ctrl+]", "Ctrl+PageDown"]);
});

test("single_alternate_rebind: a combination the action already has is refused (#156)", async () => {
  await setupKeymap();
  const label = strings.keymap["editor.format"];
  await userEvent.click(changeButton(label, 1));
  await userEvent.keyboard("{Control>}i{/Control}");
  expect(screen.getByRole("alert")).toHaveTextContent(strings.settings.shortcutConflict(label));
  expect(ipc.settingsSet).not.toHaveBeenCalled();
});

test("single_alternate_rebind: recording an alternate's own default back removes the entry (#156)", async () => {
  useSettings.setState({
    settings: { ...DEFAULT_SETTINGS, keymap: { "editor.format": "Mod+I Mod+Shift+G" } },
    confirmed: DEFAULT_SETTINGS,
  });
  await setupKeymap();
  const label = strings.keymap["editor.format"];
  expect(queryReset(label)).not.toBeNull();
  await userEvent.click(changeButton(label, 1));
  await userEvent.keyboard("{Control>}{Shift>}f{/Shift}{/Control}");
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, keymap: {} });
  expect(queryReset(label)).toBeNull();
});

function Probe({ onFire }: { onFire: () => void }) {
  useAction("query.new", onFire, { allowInModal: true });
  return null;
}

test("a global shortcut does not fire while recording, and fires again after cancel and after unmount", async () => {
  const onFire = vi.fn();
  const onClose = vi.fn();
  const { rerender } = render(
    <>
      <Probe onFire={onFire} />
      <SettingsDialog onClose={onClose} />
    </>,
  );
  await openSection(SEC.keymap);
  await userEvent.click(changeButton(paletteLabel));
  await userEvent.keyboard("{Control>}t{/Control}"); // query.new's own combination, recorded for palette.all
  expect(onFire).not.toHaveBeenCalled();
  await userEvent.keyboard("{Escape}");
  await userEvent.keyboard("{Control>}t{/Control}");
  expect(onFire).toHaveBeenCalledTimes(1);
  await userEvent.click(changeButton(paletteLabel));
  rerender(<Probe onFire={onFire} />);
  await userEvent.keyboard("{Control>}t{/Control}");
  expect(onFire).toHaveBeenCalledTimes(2);
});

test("closing the dialog gives the focus back to the element that opened it", async () => {
  const opener = document.createElement("button");
  document.body.append(opener);
  opener.focus();
  const { unmount } = render(<SettingsDialog onClose={vi.fn()} />);
  expect(opener).not.toHaveFocus();
  unmount();
  expect(opener).toHaveFocus();
  opener.remove();
});

test("text_field_key_note (#377): a binding text fields edit with is saved, and the row says it acts outside them only", async () => {
  await setupKeymap();
  const rowDetails = strings.keymap["grid.rowDetails"];
  const row = screen.getByText(rowDetails).closest("li") as HTMLElement;
  expect(within(row).queryByRole("status")).toBeNull();
  await userEvent.click(changeButton(rowDetails));
  await userEvent.keyboard("{Control>}a{/Control}");
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...DEFAULT_SETTINGS, keymap: { "grid.rowDetails": "Mod+A" } });
  expect(within(row).getByRole("status")).toHaveTextContent(strings.settings.textFieldKeyNote("Ctrl+A"));
  // A combination no field edits with: no note.
  await userEvent.click(changeButton(rowDetails));
  await userEvent.keyboard("{Control>}{Shift>}y{/Shift}{/Control}");
  expect(within(row).queryByRole("status")).toBeNull();
});

test("text_field_key_note (#377): macOS's Emacs Ctrl+B gets the note there, not elsewhere", async () => {
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "grid.addRow": "Ctrl+B" } }, confirmed: DEFAULT_SETTINGS });
  platform.mac = true;
  const { unmount } = render(<SettingsDialog onClose={() => {}} />);
  await openSection(SEC.keymap);
  const label = strings.keymap["grid.addRow"];
  let row = screen.getByText(label).closest("li") as HTMLElement;
  expect(within(row).getByRole("status")).toHaveTextContent(strings.settings.textFieldKeyNote(formatShortcut("Ctrl+B", true)));
  unmount();
  platform.mac = false;
  await setupKeymap();
  row = screen.getByText(label).closest("li") as HTMLElement;
  expect(within(row).queryByRole("status")).toBeNull();
});

test("text_field_key_note (#377): no note for the filter bar's keys, which the bar reads in its own fields", async () => {
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "filters.add": "Mod+ArrowLeft" } }, confirmed: DEFAULT_SETTINGS });
  await setupKeymap();
  const row = screen.getByText(strings.keymap["filters.add"]).closest("li") as HTMLElement;
  expect(within(row).queryByRole("status")).toBeNull();
});

test("text_field_key_note (#377): every text-field combination of a row is named, and an AltGr one says it depends on the layout", async () => {
  useSettings.setState({
    settings: { ...DEFAULT_SETTINGS, keymap: { "grid.addRow": "Mod+A Mod+Z Ctrl+Alt+E" } },
    confirmed: DEFAULT_SETTINGS,
  });
  await setupKeymap();
  const row = screen.getByText(strings.keymap["grid.addRow"]).closest("li") as HTMLElement;
  const notes = within(row).getAllByRole("status");
  // Ctrl+A is also the grid's select all: both notes show.
  expect(notes.map((n) => n.textContent)).toEqual([
    strings.settings.shortcutCollision(strings.settings.gridKeysOwner),
    strings.settings.textFieldKeyNote("Ctrl+A, Ctrl+Z"),
    strings.settings.textFieldKeyLayoutNote("Ctrl+Alt+E"),
  ]);
  // Each combination's button is described by its notes.
  const buttons = within(row).getAllByRole("button", { name: /Change shortcut/ });
  expect(buttons[0].getAttribute("aria-describedby")).toBe(`${notes[0].id} ${notes[1].id}`);
  expect(buttons[1].getAttribute("aria-describedby")).toBe(notes[1].id);
  expect(buttons[2].getAttribute("aria-describedby")).toBe(notes[2].id);
});

test("settings_updates_group_reflects_and_sets_policy: auto is checked, ask and off are not; a change saves the policy", async () => {
  const { __resetUpdatesForTests, useUpdates } = await import("../../stores/updates");
  __resetUpdatesForTests();
  const U = strings.updates;
  vi.mocked(ipc.updateStatus).mockResolvedValue({ policy: "ask", lastCheck: null, askNow: true, currentVersion: "1.2.3" });
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, updateCheck: "ask" } });
  setup();
  const group = screen.getByRole("region", { name: U.group });
  const box = within(group).getByRole("checkbox", { name: U.autoCheck });
  expect(box).not.toBeChecked();
  expect(box).toHaveAccessibleDescription(U.autoCheckHint);
  expect(await within(group).findByText(U.neverChecked)).toBeInTheDocument();
  // The question of the second launch is answered by the setting too.
  useUpdates.setState({ question: true });
  await userEvent.click(box);
  expect(box).toBeChecked();
  expect(vi.mocked(ipc.settingsSet).mock.calls.slice(-1)[0]?.[0].updateCheck).toBe("auto");
  expect(useUpdates.getState().question).toBe(false);
  await userEvent.click(box);
  expect(box).not.toBeChecked();
  expect(vi.mocked(ipc.settingsSet).mock.calls.slice(-1)[0]?.[0].updateCheck).toBe("off");
  act(() => useSettings.setState({ settings: { ...DEFAULT_SETTINGS, updateCheck: "auto" } }));
  expect(box).toBeChecked();
  act(() => useSettings.setState({ settings: { ...DEFAULT_SETTINGS, updateCheck: "off" } }));
  expect(box).not.toBeChecked();
});

test("check_now_shows_up_to_date: Check Now reads the manifest, says the version is the latest and when it checked", async () => {
  const { __resetUpdatesForTests, useUpdates } = await import("../../stores/updates");
  __resetUpdatesForTests();
  const U = strings.updates;
  vi.mocked(ipc.updateStatus).mockResolvedValue({ policy: "off", lastCheck: null, askNow: false, currentVersion: "1.2.3" });
  let answer!: (v: null) => void;
  vi.mocked(ipc.updateCheck).mockReturnValue(new Promise((r) => (answer = r)));
  setup();
  const group = screen.getByRole("region", { name: U.group });
  await userEvent.click(within(group).getByRole("button", { name: U.checkNow }));
  expect(ipc.updateCheck).toHaveBeenCalledWith(true);
  expect(await within(group).findByText(U.checking)).toBeInTheDocument();
  vi.mocked(ipc.updateStatus).mockResolvedValue({ policy: "off", lastCheck: 1_700_000_000_000, askNow: false, currentVersion: "1.2.3" });
  await act(async () => answer(null));
  expect(await within(group).findByRole("status")).toHaveTextContent(U.upToDate("1.2.3"));
  expect(await within(group).findByText(/^Last checked: (?!Never)/)).toBeInTheDocument();
  // Up to date: no dialog over the settings.
  expect(useUpdates.getState().dialog).toBeNull();

  vi.mocked(ipc.updateCheck).mockRejectedValue({ kind: "connection", message: "offline" });
  await userEvent.click(within(group).getByRole("button", { name: U.checkNow }));
  expect(await within(group).findByRole("alert")).toHaveTextContent(U.checkFailed("offline"));
});

test("opened on Backup Tools: that section is shown and its heading has the focus", async () => {
  vi.mocked(ipc.backupTools).mockResolvedValue({ folders: [], tools: [] } as unknown as BackupToolsState);
  render(<SettingsDialog onClose={vi.fn()} initialSection="backupTools" />);
  expect(screen.getByRole("tab", { name: SEC.backupTools })).toHaveAttribute("aria-selected", "true");
  expect(screen.getByRole("tabpanel")).toHaveAccessibleName(SEC.backupTools);
  expect(screen.getByRole("heading", { name: strings.backupTools.toolsTitle })).toHaveFocus();
  expect(await screen.findByText(strings.backupTools.emptyTitle)).toBeInTheDocument();
});
