// @vitest-environment jsdom

import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import { WorkspaceSidebar } from "../WorkspaceSidebar";
import { makeSession, makeWorkspace, sidebarProps } from "./fixtures";
import { buildNestedSidebarGroups, buildSessionGroups } from "../../lib/sidebarGroups";
import { compareWorkspacesByCustomOrder } from "../../lib/sidebarSort";
import type { RepoGroup, Workspace } from "../../lib/types";
import type { SidebarGroupBy } from "../../lib/sidebarView";
import type { PluginUiEntry } from "../../lib/api";
import { SessionColorsContext } from "../../lib/sessionColors";
import { HideEmptyGroupsContext } from "../../lib/hideEmptyGroups";
import { SessionActionProvider } from "../sidebar/SessionActionProvider";

// Fork: session and project highlight filters and hidden empty headers on the shared sidebar.

const pluginEntries = vi.hoisted(() => ({ current: [] as PluginUiEntry[] }));
vi.mock("../../lib/pluginUiContext", () => ({
  usePluginUiEntries: () => pluginEntries.current,
  usePluginAttention: () => new Set<string>(),
  usePluginPages: () => [],
}));

const noop = () => {};
const ws = (id: string, color: string | null = null, group = "team") =>
  makeWorkspace(id, [makeSession({ id, title: id, color, group_path: group })], { branch: `feat/${id}` });

function repo(id: string, color: RepoGroup["color"], workspaces: Workspace[] = [], pinned = false): RepoGroup {
  return {
    id,
    repoPath: id,
    displayName: id,
    defaultDisplayName: id,
    alias: null,
    color,
    remoteOwner: "Acme",
    remoteOwnerKey: "Acme@example.com",
    workspaces,
    status: "idle",
    collapsed: false,
    registeredProjects: workspaces.length ? [] : [{ name: id, path: id, scope: "global", pinned }],
  };
}

const repos = () => [
  repo("/repo/one", "sky", [ws("red-one", "red"), ws("green-one", "green"), ws("plain-one")]),
  repo("/repo/two", "rose", [ws("red-two", "red"), ws("purple-two", "purple")]),
  repo("__scratch__", null, [ws("plain-scratch")]),
];

function Sidebar({
  repoGroups = repos(),
  savedProjects = [],
  groupBy = "project",
  collapsed = false,
  colorsEnabled = true,
  hideEmptyGroups = true,
  readOnly = false,
}: {
  repoGroups?: RepoGroup[];
  savedProjects?: RepoGroup[];
  groupBy?: SidebarGroupBy;
  collapsed?: boolean;
  colorsEnabled?: boolean;
  hideEmptyGroups?: boolean;
  readOnly?: boolean;
}) {
  const workspaces = repoGroups.flatMap((r) => r.workspaces);
  const compareWorkspace = compareWorkspacesByCustomOrder(workspaces.map((w) => w.id));
  const opts = { idleDecayWindowMs: 60_000, compareWorkspace };
  return (
    <HideEmptyGroupsContext.Provider value={hideEmptyGroups}>
      <SessionColorsContext.Provider value={colorsEnabled}>
        <SessionActionProvider
          sessions={workspaces.flatMap((w) => w.sessions)}
          runtimeEpoch="boot"
          observedById={{}}
          onSessionMutation={noop}
        >
          <WorkspaceSidebar
            {...sidebarProps(workspaces, {
              groupBy,
              groups: buildSessionGroups(workspaces, { ...opts, isCollapsed: () => collapsed }),
              nestedGroups: buildNestedSidebarGroups(repoGroups, {
                ...opts,
                isSubgroupCollapsed: () => collapsed,
              }).map((ng) => ({ ...ng, repo: { ...ng.repo, collapsed } })),
              repoGroups,
              savedProjects,
              readOnly,
            })}
          />
        </SessionActionProvider>
      </SessionColorsContext.Provider>
    </HideEmptyGroupsContext.Provider>
  );
}

const click = (name: string | RegExp) => fireEvent.click(screen.getByRole("button", { name }));
const NAMES = [
  "plain-scratch",
  "purple-two",
  "green-one",
  "plain-one",
  "red-one",
  "red-two",
  "plain",
  "amber",
  "green",
  "purple",
  "teal",
  "multi",
  "violet",
  "slate",
  "rose",
  "sky",
  "red",
];
// The row's text leads with its title; the longest known name it starts with is the row.
const rows = () =>
  screen
    .queryAllByTestId("sidebar-session-row")
    .map((r) => (r.textContent ?? "").replace(/^[^a-z]*/, ""))
    .map((t) => NAMES.find((n) => t.startsWith(n)) ?? t);
const query = (value: string) => fireEvent.change(screen.getByTestId("sidebar-filter-input"), { target: { value } });
const openFilter = () => {
  fireEvent.click(screen.getByTestId("sidebar-view-toggle"));
  fireEvent.click(screen.getByTestId("sidebar-filter-toggle"));
};

beforeEach(() => {
  localStorage.clear();
  pluginEntries.current = [];
});

describe("empty group visibility", () => {
  it("hides an empty pinned header by default and restores it when the setting changes", () => {
    const repoGroups = [repo("pinned-empty", "sky", [], true)];
    const view = render(<Sidebar repoGroups={repoGroups} />);
    expect(screen.queryAllByTestId("sidebar-group-header")).toHaveLength(0);
    view.rerender(<Sidebar repoGroups={repoGroups} hideEmptyGroups={false} />);
    expect(screen.getByText("pinned-empty")).toBeTruthy();
    view.rerender(<Sidebar repoGroups={repoGroups} />);
    expect(screen.queryAllByTestId("sidebar-group-header")).toHaveLength(0);
    expect(rows()).toEqual([]);
  });
});

describe("sidebar highlight filters", () => {
  it.each(["project", "group"] as const)(
    "%s combines highlight selectors with text and excludes empty groups",
    (groupBy) => {
      render(<Sidebar groupBy={groupBy} />);
      openFilter();
      click(/^Filter sessions by Red/);
      expect(rows().sort()).toEqual(["red-one", "red-two"]);
      click("Filter projects by Sky");
      expect(rows()).toEqual(["red-one"]);
      click(/^Filter sessions by Green/);
      expect(rows().sort()).toEqual(["green-one", "red-one"]);
      query("green");
      expect(rows()).toEqual(["green-one"]);
      // Matching a parent header must not bypass the color predicates.
      query(groupBy === "project" ? "one" : "team");
      expect(rows().sort()).toEqual(["green-one", "red-one"]);
      click("Filter projects by Sky");
      click("Filter projects by Violet");
      expect(rows()).toEqual([]);
      expect(screen.getByTestId("sidebar-filter-empty")).toBeTruthy();
    },
  );

  it("matches each session palette color, unhighlighted rows, and toggles back to all", () => {
    const colors = ["red", "amber", "green", "purple", "teal"];
    render(<Sidebar repoGroups={[repo("/repo", null, [...colors.map((c) => ws(c, c)), ws("plain")])]} />);
    openFilter();
    for (const color of colors) {
      const name = new RegExp(`^Filter sessions by ${color}`, "i");
      click(name);
      expect(rows()).toEqual([color]);
      expect(screen.getByRole("button", { name }).getAttribute("aria-pressed")).toBe("true");
      click(name);
      expect(rows()).toHaveLength(6);
    }
    click("Filter sessions with no highlight");
    expect(rows()).toEqual(["plain"]);
    click(/^Filter sessions by Amber/);
    expect(rows().sort()).toEqual(["amber", "plain"]);
    click("All sessions highlights");
    expect(rows()).toHaveLength(6);
  });

  it("matches project colors, including synthetic groups", () => {
    const colors = ["amber", "teal", "sky", "violet", "rose", "slate"] as const;
    render(
      <Sidebar repoGroups={[...colors.map((c) => repo(c, c, [ws(c)])), repo("__multi_repo__", null, [ws("multi")])]} />,
    );
    openFilter();
    for (const color of colors) {
      click(new RegExp(`^Filter projects by ${color}$`, "i"));
      expect(rows()).toEqual([color]);
      click("All projects highlights");
    }
    click("Filter projects with no highlight");
    expect(rows()).toEqual(["multi"]);
  });

  it("retains a matching pinned-empty project and filters saved projects", () => {
    render(
      <Sidebar
        hideEmptyGroups={false}
        repoGroups={[...repos(), repo("pinned-sky", "sky", [], true), repo("pinned-rose", "rose", [], true)]}
        savedProjects={[repo("saved-sky", "sky"), repo("saved-rose", "rose")]}
      />,
    );
    openFilter();
    click("Filter projects by Sky");
    expect(screen.getByText("pinned-sky")).toBeTruthy();
    expect(screen.queryByText("pinned-rose")).toBeNull();
    click("Filter sessions with no highlight");
    expect(screen.queryByText("pinned-sky")).toBeNull();
    expect(rows()).toEqual(["plain-one"]);
  });

  it("pauses session highlight filters when their display setting is off", () => {
    const view = render(<Sidebar readOnly />);
    openFilter();
    click(/^Filter sessions by Red/);
    click("Filter projects by Sky");
    expect(rows()).toEqual(["red-one"]);
    view.rerender(<Sidebar readOnly colorsEnabled={false} />);
    expect(rows().sort()).toEqual(["green-one", "plain-one", "red-one"]);
    view.rerender(<Sidebar readOnly />);
    expect(rows()).toEqual(["red-one"]);
  });
});
