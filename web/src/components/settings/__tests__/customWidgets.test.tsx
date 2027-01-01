// @vitest-environment jsdom

import { beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { SettingsFieldDescriptor } from "../../../lib/types";
import {
  DefaultToolWidget,
  LoggingTargetsWidget,
  QuickLaunchWidget,
  SmartRenameAgentWidget,
  SmartRenameModelWidget,
  ThemeNameWidget,
  WebThemeWidget,
  type CustomWidgetProps,
} from "../customWidgets";

const ROW = { labelId: "row-label", controlId: "row-control" };

const fetchThemes = vi.fn(() =>
  Promise.resolve([
    { name: "dark", label: "Dark" },
    { name: "light", label: "Light" },
  ]),
);
const fetchResolvedTheme = vi.fn((_name: string): Promise<unknown> => Promise.resolve(null));
const agent = (name: string, installed: boolean, oneshot_capable: boolean) => ({
  name,
  kind: "builtin" as const,
  binary: name,
  host_only: false,
  installed,
  install_hint: "",
  oneshot_capable,
  acp_capable: true,
  acp_installed: true,
  acp_args: [],
});
const fetchAgents = vi.fn(() =>
  Promise.resolve([
    agent("claude", true, true),
    agent("codex", true, true),
    agent("gemini", false, true),
    agent("cursor", true, false),
  ]),
);

vi.mock("../../../lib/api", () => ({
  fetchThemes: () => fetchThemes(),
  fetchAgents: () => fetchAgents(),
  fetchResolvedTheme: (name: string) => fetchResolvedTheme(name),
}));
const repaint = vi.hoisted(() => vi.fn());
const painted = vi.hoisted(() => ({ theme: null as { name: string } | null }));
// Fork: the ThemeNameWidget tests below read the same mock under its own name.
const dispatchThemePickerChanged = repaint;
vi.mock("../../../hooks/useResolvedTheme", () => ({
  dispatchThemePickerChanged: repaint,
  useCurrentTheme: () => painted.theme,
}));

beforeEach(() => {
  vi.clearAllMocks();
  fetchThemes.mockImplementation(() => Promise.resolve(["zinc", "light"].map((name) => ({ name, label: name }))));
  fetchResolvedTheme.mockImplementation(() => Promise.resolve(null));
  painted.theme = { name: "zinc" };
});

function mount(Widget: (p: CustomWidgetProps) => React.ReactElement, label: string, value: unknown) {
  const save = vi.fn(() => Promise.resolve(true));
  const descriptor = {
    section: "x",
    field: "f",
    category: "X",
    label,
    description: "",
    widget: { kind: "custom", id: "f" },
    web_write: { policy: "allow" },
    profile_overridable: true,
    validation: { rule: "none" },
    advanced: false,
  } as SettingsFieldDescriptor;
  // The row draws the label the widget's control is named by.
  const view = (v: unknown) => (
    <>
      <span id={ROW.labelId}>{label}</span>
      <Widget descriptor={descriptor} row={ROW} value={v} save={save} />
    </>
  );
  const utils = render(view(value));
  const rerender = (next: unknown) => utils.rerender(view(next));
  return { save, rerender, container: utils.container };
}

const control = (label: string, tag: "select" | "input") =>
  Array.from(document.querySelectorAll("label"))
    .find((l) => l.textContent === label)
    ?.parentElement?.querySelector(tag) as HTMLSelectElement & HTMLInputElement;

function commitText(input: HTMLInputElement, value: string) {
  fireEvent.focus(input);
  fireEvent.change(input, { target: { value } });
  fireEvent.blur(input);
}

it("LoggingTargetsWidget clears one area without losing unrelated overrides", () => {
  const initial = { "runtime.ws": "warn", "plugin:external": "error" };
  const { save, rerender } = mount(LoggingTargetsWidget, "Targets", initial);
  fireEvent.change(control("server.lifecycle", "select"), { target: { value: "debug" } });
  expect(save).toHaveBeenLastCalledWith({ ...initial, "server.lifecycle": "debug" });
  rerender({ ...initial, "server.lifecycle": "debug" });
  fireEvent.change(control("migrations.v043", "select"), { target: { value: "info" } });
  expect(save).toHaveBeenLastCalledWith({ ...initial, "server.lifecycle": "debug", "migrations.v043": "info" });
  rerender({ ...initial, "server.lifecycle": "debug", "migrations.v043": "info" });
  fireEvent.change(control("migrations.v043", "select"), { target: { value: "" } });
  expect(save).toHaveBeenLastCalledWith({ ...initial, "server.lifecycle": "debug" });
});

it("LoggingTargetsWidget exposes the session lifecycle area and saves only that override", () => {
  const initial = { "plugin.host": "warn" };
  const { save } = mount(LoggingTargetsWidget, "Targets", initial);
  fireEvent.change(control("session.status_change", "select"), { target: { value: "info" } });
  expect(save).toHaveBeenLastCalledWith({ ...initial, "session.status_change": "info" });
});

it("QuickLaunchWidget displays host-only presets without offering web edits", () => {
  const preset = { "5": { profile: "work-headroom-ledger", tool: "pi", ledger_profile: "work-claude" } };
  const { save, container } = mount(QuickLaunchWidget, "Quick Launch Presets", preset);
  expect(container.querySelector("pre")?.textContent).toContain('"ledger_profile": "work-claude"');
  expect(container.querySelector("input, textarea, button")).toBeNull();
  expect(save).not.toHaveBeenCalled();
});

it("LoggingTargetsWidget exposes the v073 and v076 migration targets and saves them", () => {
  const { save } = mount(LoggingTargetsWidget, "Targets", {});
  fireEvent.change(control("migrations.v073", "select"), { target: { value: "debug" } });
  expect(save).toHaveBeenLastCalledWith({ "migrations.v073": "debug" });
  fireEvent.change(control("migrations.v076", "select"), { target: { value: "info" } });
  expect(save).toHaveBeenLastCalledWith({ "migrations.v076": "info" });
});

describe("ThemeNameWidget", () => {
  // Fork: these tests pick between Dark and Light, with nothing painted yet.
  beforeEach(() => {
    fetchThemes.mockImplementation(() =>
      Promise.resolve([
        { name: "dark", label: "Dark" },
        { name: "light", label: "Light" },
      ]),
    );
    painted.theme = null;
  });

  it("repaints only for a pick whose save succeeds", async () => {
    const { save } = mount(ThemeNameWidget, "Theme", "");
    save.mockResolvedValueOnce(false);
    // Swatches show labels and save names.
    fireEvent.click(await screen.findByRole("radio", { name: "Light" }));
    fireEvent.click(screen.getByRole("radio", { name: "Dark" }));
    expect(save.mock.calls).toEqual([["light"], ["dark"]]);
    // Both saves settle in pick order, so the rejected pick has had its turn once the accepted one repaints.
    // Fork: upstream v1.32 repaints by re-reading the saved theme, so the call carries no name.
    await waitFor(() => expect(dispatchThemePickerChanged).toHaveBeenCalledOnce());
    expect(dispatchThemePickerChanged.mock.calls).toEqual([[]]);
  });

  it("shows a palette changed under the same name (a plugin update) after leaving Theme and coming back", async () => {
    const palette = (background: string) => ({
      web: { cssVars: { "--color-surface-900": background, "--color-brand-500": "#ff8800" } },
    });
    const bg = () =>
      document.querySelector<HTMLElement>('[data-theme-swatch="dark"]')?.style.getPropertyValue("--swatch-bg");
    fetchResolvedTheme.mockImplementation(() => Promise.resolve(palette("#111111")));
    mount(ThemeNameWidget, "Theme", "");
    await waitFor(() => expect(bg()).toBe("#111111"));
    cleanup();

    fetchResolvedTheme.mockImplementation(() => Promise.resolve(palette("#222222")));
    mount(ThemeNameWidget, "Theme", "");
    await waitFor(() => expect(bg()).toBe("#222222"));
    expect(fetchResolvedTheme.mock.calls.filter(([n]) => n === "dark")).toHaveLength(2);
  });
});

it("SmartRenameAgentWidget lists installed one-shot agents plus Same as session", async () => {
  const { save } = mount(SmartRenameAgentWidget, "Agent", "");
  await screen.findByText("codex");
  const select = screen.getByRole("combobox", { name: "Agent" }) as HTMLSelectElement;
  expect(Array.from(select.options).map((o) => o.value)).toEqual(["", "claude", "codex"]);
  fireEvent.change(select, { target: { value: "codex" } });
  expect(save).toHaveBeenCalledWith("codex");
  fireEvent.change(select, { target: { value: "" } });
  expect(save).toHaveBeenCalledWith("");
});

it("SmartRenameModelWidget rows cover installed one-shot agents; edits set or remove only that key", async () => {
  const { save } = mount(SmartRenameModelWidget, "Model", { codex: "gpt-5" });
  await waitFor(() => expect(control("codex", "input")).toBeTruthy());
  expect(control("gemini", "input")).toBeFalsy();
  expect(control("cursor", "input")).toBeFalsy();
  commitText(control("claude", "input"), "haiku");
  expect(save).toHaveBeenCalledWith({ codex: "gpt-5", claude: "haiku" });
  commitText(control("codex", "input"), "");
  expect(save).toHaveBeenLastCalledWith({});
});

it("DefaultToolWidget clears to null when emptied", () => {
  const { save, container } = mount(DefaultToolWidget, "Default agent", "claude");
  commitText(container.querySelector<HTMLInputElement>('input[type="text"]')!, "");
  expect(save).toHaveBeenCalledWith(null);
});

it("a web theme starts from the painted one, is picked under its switch, and turns off by clearing", async () => {
  const { save, rerender, container } = mount(WebThemeWidget, "Use a different theme on the web", "");
  const page = within(container);
  const toggle = () => page.getByRole("switch", { name: "Use a different theme on the web" });
  expect(page.queryByRole("radiogroup")).toBeNull();
  fireEvent.click(toggle());
  expect(save).toHaveBeenLastCalledWith("zinc");
  rerender("zinc");
  expect(page.getByRole("radiogroup", { name: "Web theme" })).toBeTruthy();
  fireEvent.click(await page.findByRole("radio", { name: "light" }));
  expect(save).toHaveBeenLastCalledWith("light");
  rerender("light");
  fireEvent.click(toggle());
  expect(save).toHaveBeenLastCalledWith("");
  await waitFor(() => expect(repaint).toHaveBeenCalledTimes(3));
});

it("an unset terminal theme shows the default as checked, not the web's own theme", async () => {
  painted.theme = { name: "light" };
  mount(ThemeNameWidget, "Theme", "");
  expect((await screen.findByRole("radio", { name: "zinc" })).getAttribute("aria-checked")).toBe("true");
  expect(screen.getByRole("radio", { name: "light" }).getAttribute("aria-checked")).toBe("false");
});

it("the web theme's switch waits for the painted theme it starts from, but can always be turned off", () => {
  painted.theme = null;
  const { save, rerender } = mount(WebThemeWidget, "Use a different theme on the web", "");
  fireEvent.click(screen.getByRole("switch"));
  expect(save).not.toHaveBeenCalled();
  rerender("light");
  fireEvent.click(screen.getByRole("switch"));
  expect(save).toHaveBeenLastCalledWith("");
});
