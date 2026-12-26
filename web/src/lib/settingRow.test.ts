import { describe, expect, it } from "vitest";

import { descriptor } from "../components/settings/__tests__/fixtures";
import { restartForAll, settingTags } from "./settingRow";

describe("restartForAll", () => {
  const f = (field: string, extra = {}) => descriptor({ section: "s", field, label: field, ...extra });
  it.each([
    ["half the open rows need it", [f("a", { restart: true }), f("b")], false],
    ["most open rows need it", [f("a", { restart: true }), f("b", { restart: true }), f("c")], true],
    ["folded rows are left out", [f("a", { restart: true }), f("b", { advanced: true })], true],
    ["no open rows", [f("b", { restart: true, tui_only: true })], false],
  ])("%s", (_, fields, want) => {
    expect(restartForAll(fields)).toBe(want);
  });
});

describe("settingTags", () => {
  it.each([
    ["a plain row", descriptor({ section: "session", field: "f", label: "L" }), []],
    ["restart", descriptor({ section: "logging", field: "output", label: "L", restart: true }), ["Needs restart"]],
    [
      "web_only",
      descriptor({ section: "session", field: "show_session_colors", label: "L", web_only: true }),
      ["Web dashboard only"],
    ],
    ["tui_only", descriptor({ section: "session", field: "f", label: "L", tui_only: true }), ["Terminal app only"]],
    ["section acp", descriptor({ section: "acp", field: "f", label: "L" }), ["Structured view only"]],
    [
      "section systemd: the page shows only on Linux, so its rows carry no tag",
      descriptor({ section: "systemd", field: "f", label: "L" }),
      [],
    ],
    ["a section only named like acp", descriptor({ section: "plugin:acp", field: "f", label: "L" }), []],
    [
      "several, in display order",
      descriptor({ section: "systemd", field: "f", label: "L", restart: true, tui_only: true }),
      ["Needs restart", "Terminal app only"],
    ],
    [
      "false flags",
      descriptor({ section: "session", field: "f", label: "L", restart: false, web_only: false, tui_only: false }),
      [],
    ],
  ])("%s", (_, d, tags) => {
    expect(settingTags(d)).toEqual(tags);
  });
});

it("says Applies now on a row under a Needs restart heading that applies at once", () => {
  expect(settingTags(descriptor({ section: "web", field: "f", label: "L" }), true)).toEqual(["Applies now"]);
});
