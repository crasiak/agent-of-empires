// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";

import { SidebarGroupHeader } from "../sidebar/SidebarGroupHeader";
import { SidebarCompactContext } from "../../lib/sidebarCompact";
import type { SidebarGroup } from "../../lib/sidebarGroups";
import { MARK_MEANING, meaningText } from "../../lib/sidebarMarks";
import { PluginUiProvider } from "../../lib/pluginUiContext";
import type { PluginUiEntry } from "../../lib/api";
import type { SessionStatus, Workspace } from "../../lib/types";
import { appEscape, makeSession, makeWorkspace } from "./fixtures";

const { entriesRef } = vi.hoisted(() => ({ entriesRef: { current: [] as PluginUiEntry[] } }));
vi.mock("../../hooks/usePluginUiState", () => ({
  usePluginUiState: () => ({ entries: entriesRef.current, revisions: {}, isRefreshing: false, poke: () => {} }),
}));

const ARCHIVED = { archived_at: "2025-01-02T00:00:00Z" };

function workspace(id: string, statuses: SessionStatus[], sunk?: "archived"): Workspace {
  return makeWorkspace(
    id,
    statuses.map((status, i) => makeSession({ id: `${id}-s${i}`, title: id, status, ...(sunk && ARCHIVED) })),
  );
}
const idle = (n: number) => Array<SessionStatus>(n).fill("Idle");
const unread = (id: string) =>
  makeWorkspace(id, [makeSession({ id: `${id}-s0`, title: id, status: "Idle", unread: true })]);
const views = (...wss: Workspace[]) => wss.map((w) => ({ key: w.id, workspace: w }));

function group(over: Partial<SidebarGroup> = {}): SidebarGroup {
  return {
    id: "g1",
    kind: "repo",
    displayName: "my-project",
    defaultDisplayName: "my-project",
    alias: null,
    color: null,
    remoteOwnerKey: null,
    workspaces: views(workspace("w1", idle(3))),
    status: "idle",
    collapsed: false,
    capabilities: { appearance: true, create: "repo" },
    repoPath: "/p",
    registeredProjects: [],
    pinned: false,
    pinnedEmpty: false,
    ...over,
  };
}

const dragHandle = () => ({
  setActivatorNodeRef: () => {},
  attributes: {},
  listeners: {},
});

function renderHeader(props: Partial<Parameters<typeof SidebarGroupHeader>[0]> = {}) {
  const onClick = vi.fn();
  const onNewSession = vi.fn();
  const ui = (p: typeof props) => (
    <SidebarGroupHeader
      group={group()}
      hasActiveChild={false}
      onClick={onClick}
      onNewSession={onNewSession}
      onUpdateAppearance={() => {}}
      offline={false}
      rowsId="sidebar-rows-test"
      {...p}
    />
  );
  const { rerender } = render(ui(props));
  return { onClick, onNewSession, rerender: (p: typeof props) => rerender(ui(p)) };
}

const text = (id: string) => screen.queryByTestId(id)?.textContent;

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("SidebarGroupHeader", () => {
  // (case, workspaces, red error pill, count of the rest, its colour, its tooltip): one count for what needs you,
  // in the waiting colour while a Session waits and in unread otherwise; errors keep their own pill.
  it.each([
    ["unread only", views(unread("u")), undefined, "1", "unread", "1 needs you"],
    [
      "one waiting among unread",
      views(unread("u"), workspace("a", ["Waiting", "Running"])),
      undefined,
      "2",
      "waiting",
      "2 need you · 1 waiting",
    ],
    ["only waiting", views(workspace("a", ["Waiting", "Waiting"])), undefined, "2", "waiting", "2 waiting for you"],
    [
      "an error and a waiting",
      views(workspace("a", ["Waiting", "Error"]), workspace("b", ["Error"])),
      "2",
      "1",
      "waiting",
      "1 waiting for you",
    ],
    ["one error", views(workspace("b", ["Error"])), "1", undefined, undefined, undefined],
    // Archived Sessions count toward neither.
    [
      "waiting plus an archived error",
      views(workspace("a", ["Waiting"]), workspace("arch", ["Error"], "archived")),
      undefined,
      "1",
      "waiting",
      "1 waiting for you",
    ],
    [
      "archived waiting",
      views(workspace("arch", ["Waiting", "Waiting"], "archived")),
      undefined,
      undefined,
      undefined,
      undefined,
    ],
    ["nothing needing attention", views(workspace("w1", idle(3))), undefined, undefined, undefined, undefined],
  ])("counts for %s", (_n, workspaces, errors, count, tone, tip) => {
    renderHeader({ group: group({ workspaces }) });
    expect(text("sidebar-group-error-badge")).toBe(errors);
    const pill = screen.queryByTestId("sidebar-group-needs-you-badge");
    expect(pill?.querySelector("[data-count]")?.textContent).toBe(count);
    expect(pill?.className.match(/text-status-(waiting|unread)/)?.[1]).toBe(tone);
    // Waiting also shows its status glyph, so it differs by more than colour.
    expect(!!pill?.querySelector("[data-testid=sidebar-group-waiting-mark]")).toBe(tone === "waiting");
    expect(pill?.querySelector(".sr-only")?.textContent).toBe(tip);
    if (!pill) return;
    // Inside the header's button, so a collapsed group still shows it and names it.
    expect(pill.closest("button")?.getAttribute("aria-expanded")).not.toBeNull();
    fireEvent.mouseEnter(pill.parentElement!);
    expect(screen.getByRole("tooltip").textContent).toBe(tip);
  });

  it("keeps the Waiting glyph in the compact rail, where the counts drop their dots", () => {
    render(
      <SidebarCompactContext.Provider value>
        <SidebarGroupHeader
          group={group({ workspaces: views(workspace("a", ["Waiting"])) })}
          hasActiveChild={false}
          onClick={() => {}}
          onNewSession={() => {}}
          offline={false}
          rowsId="sidebar-rows-test"
        />
      </SidebarCompactContext.Provider>,
    );
    const pill = screen.getByTestId("sidebar-group-needs-you-badge");
    expect([
      !!pill.querySelector("[data-testid=sidebar-group-waiting-mark]"),
      !!pill.querySelector(".rounded-full"),
    ]).toEqual([true, false]);
  });

  it("animates the Waiting glyph in the count, as rows do", () => {
    vi.useFakeTimers();
    vi.stubGlobal("matchMedia", (media: string) => ({
      matches: false,
      media,
      addEventListener() {},
      removeEventListener() {},
    }));
    try {
      renderHeader({ group: group({ workspaces: views(workspace("a", ["Waiting"])) }) });
      const mark = screen.getByTestId("sidebar-group-waiting-mark");
      const seen = new Set<string | null>();
      for (let i = 0; i < 20; i++) {
        seen.add(mark.textContent);
        act(() => void vi.advanceTimersByTime(100));
      }
      expect(seen.size).toBeGreaterThan(1);
    } finally {
      vi.useRealTimers();
      vi.unstubAllGlobals();
    }
  });

  it("a filter hides a waiting Session from both pills", () => {
    const workspaces = views(workspace("a", ["Waiting"]), workspace("b", ["Error"]));
    renderHeader({ group: group({ workspaces }), rows: workspaces.slice(1) });
    // Fork: upstream v1.32 split the pills into an error pill and one needs-you count.
    expect(text("sidebar-group-error-badge"), "a filter hides a waiting Session from both pills").toBe("1");
    expect(screen.queryByTestId("sidebar-group-needs-you-badge")).toBeNull();
  });

  it.each([
    ["danger", "1"],
    ["warn", "1"],
    ["info", undefined],
    ["neutral", undefined],
  ])("attention badge for a %s plugin row-column on an idle session is %s (#4446)", (tone, badge) => {
    entriesRef.current = [
      { plugin_id: "gh", slot: "row-column", id: "pr", session_id: "w1-s0", payload: { text: "PR", tone } },
    ];
    try {
      render(
        <PluginUiProvider>
          <SidebarGroupHeader
            group={group({ workspaces: views(workspace("w1", idle(2))) })}
            hasActiveChild={false}
            onClick={() => {}}
            onNewSession={() => {}}
            onUpdateAppearance={() => {}}
            offline={false}
            rowsId="sidebar-rows-test"
          />
        </PluginUiProvider>,
      );
      // Fork: upstream v1.32 counts a plugin's attention in the needs-you pill, not the error pill.
      const pill = screen.queryByTestId("sidebar-group-needs-you-badge");
      expect(pill?.querySelector("[data-count]")?.textContent).toBe(badge);
    } finally {
      entriesRef.current = [];
    }
  });

  it("shows the owner avatar only for GitHub remotes, and the folder otherwise or once the image fails", () => {
    const folder = () => screen.getByTestId("sidebar-group-icon").querySelector("svg.lucide-folder");
    // (remoteOwnerKey, avatar src); no src means no image, so no request.
    const cases: Array<[string | null, string | null]> = [
      ["octocat@github.com", "https://github.com/octocat.png?size=32"],
      ["acme@gitlab.com", null],
      [null, null],
    ];
    for (const [key, src] of cases) {
      renderHeader({ group: group({ remoteOwnerKey: key }) });
      const img = screen.queryByRole("img");
      expect(img?.getAttribute("src") ?? null, String(key)).toBe(src);
      if (img) {
        expect(img.getAttribute("alt")).toBe("octocat");
        expect(folder()).toBeNull();
        fireEvent.error(img);
        expect(screen.queryByRole("img")).toBeNull();
      }
      expect(folder(), String(key)).not.toBeNull();
      cleanup();
    }
  });

  it("is one disclosure button that controls its rows and names its menu shortcut", () => {
    const { rerender } = renderHeader();
    const header = screen.getByTestId("sidebar-group-header");
    const button = header.querySelector("button[aria-expanded]")!;
    expect(header.hasAttribute("tabindex")).toBe(false);
    expect(header.getAttribute("aria-haspopup")).toBeNull();
    expect(button.getAttribute("aria-expanded")).toBe("true");
    expect(button.getAttribute("aria-controls")).toBe("sidebar-rows-test");
    expect(button.getAttribute("aria-keyshortcuts")).toBe("Shift+F10");
    rerender({ group: group({ collapsed: true }) });
    expect(button.getAttribute("aria-expanded")).toBe("false");
  });

  it("returns focus to the header after a menu action that keeps it, but not after Rename or settings", () => {
    // (menu item, props, focus back on the header button)
    const cases: [string, Partial<Parameters<typeof SidebarGroupHeader>[0]>, boolean][] = [
      ["sidebar-group-context-menu-pin", { onPin: vi.fn() }, true],
      ["sidebar-group-context-menu-archive-all", { onArchiveAll: vi.fn() }, true],
      ["Clear alias", { group: group({ alias: "nick" }) }, true],
      ["sidebar-group-context-menu-rename", {}, false],
      ["sidebar-group-context-menu-settings", { onEditProject: vi.fn(), group: group({ id: "__scratch__" }) }, false],
    ];
    for (const [item, props, toHeader] of cases) {
      renderHeader(props);
      const button = screen.getByTestId("sidebar-group-header").querySelector<HTMLElement>("button[aria-expanded]")!;
      button.focus();
      fireEvent.keyDown(button, { key: "F10", shiftKey: true });
      const action = screen.queryByTestId(item) ?? screen.getByText(item);
      // Keyboard activation of a menu button is a click on the focused item.
      action.focus();
      fireEvent.click(action);
      expect(document.activeElement === button, item).toBe(toHeader);
      cleanup();
    }
  });

  it("returns focus to the header when a rename ends with Enter or Escape", async () => {
    for (const key of ["Enter", "Escape"]) {
      renderHeader();
      fireEvent.contextMenu(screen.getByTestId("sidebar-group-header"));
      fireEvent.click(screen.getByTestId("sidebar-group-context-menu-rename"));
      const input = screen.getByTestId("sidebar-group-rename-input");
      input.focus();
      fireEvent.keyDown(input, { key });
      await new Promise((resolve) => requestAnimationFrame(resolve));
      const button = screen.getByTestId("sidebar-group-header").querySelector("button[aria-expanded]");
      expect(document.activeElement, key).toBe(button);
      cleanup();
    }
  });

  it("marks a header that is a registered Project, and a pinned one more strongly", () => {
    const project = { name: "my-project", path: "/p", scope: "global" as const };
    // (group, marker shown, its accessible name, its tooltip)
    const cases: [Partial<SidebarGroup>, string | null, string | null, string | null][] = [
      [{}, null, null, null],
      [{ registeredProjects: [project] }, "sidebar-group-project-marker", "Project", meaningText(MARK_MEANING.project)],
      [
        { registeredProjects: [{ ...project, pinned: true }], pinned: true },
        "sidebar-group-pinned-marker",
        "Pinned project",
        meaningText(MARK_MEANING.pinnedProject),
      ],
    ];
    for (const [over, testId, name, tip] of cases) {
      renderHeader({ group: group(over) });
      const markers = ["sidebar-group-project-marker", "sidebar-group-pinned-marker"].filter((id) =>
        screen.queryByTestId(id),
      );
      expect(markers, JSON.stringify(over)).toEqual(testId ? [testId] : []);
      if (name) {
        // A Tooltip, shared with the legend, explains the mark; no `title` duplicates it.
        const mark = screen.getByRole("img", { name });
        expect(mark.hasAttribute("title")).toBe(false);
        fireEvent.mouseEnter(mark.parentElement!);
        expect(screen.getByRole("tooltip").textContent).toBe(tip);
      }
      cleanup();
    }
  });

  it("marks the header draggable only with a drag handle", () => {
    const { rerender } = renderHeader({ dragHandle: dragHandle() });
    expect(screen.getByTestId("sidebar-group-header").getAttribute("data-draggable")).toBe("true");
    rerender({});
    expect(screen.getByTestId("sidebar-group-header").getAttribute("data-draggable")).toBeNull();
  });

  it("keeps Escape in its open menu to the menu", () => {
    const onEscape = appEscape();
    renderHeader({ onPin: vi.fn() });
    fireEvent.contextMenu(screen.getByTestId("sidebar-group-header"));
    fireEvent.keyDown(screen.getByTestId("sidebar-group-context-menu-pin"), { key: "Escape" });
    expect(screen.queryByTestId("sidebar-group-context-menu")).toBeNull();
    expect(onEscape).not.toHaveBeenCalled();
  });

  it("offers 'Edit settings' for the synthetic Scratch group despite capabilities.create being 'generic'", () => {
    const onEditProjectSettings = vi.fn();
    renderHeader({
      group: group({ id: "__scratch__", capabilities: { appearance: true, create: "generic" } }),
      onEditProject: onEditProjectSettings,
    });

    fireEvent.contextMenu(screen.getByTestId("sidebar-group-header"));
    fireEvent.click(screen.getByTestId("sidebar-group-context-menu-settings"));
    expect(onEditProjectSettings).toHaveBeenCalledWith(expect.objectContaining({ id: "__scratch__" }));
  });

  it("hides 'Edit settings' for an ordinary unregistered repo group ('generic' create, no repoPath match)", () => {
    renderHeader({
      group: group({ id: "other", capabilities: { appearance: true, create: "generic" } }),
      onEditProject: vi.fn(),
    });

    fireEvent.contextMenu(screen.getByTestId("sidebar-group-header"));
    expect(screen.queryByTestId("sidebar-group-context-menu-settings")).toBeNull();
  });

  // iOS Safari raises no contextmenu on a hold.
  it("opens its menu on a hold without folding the Group, and folds it again on the next key press", () => {
    vi.useFakeTimers();
    const onClick = vi.fn();
    const onToggleHidden = vi.fn();
    renderHeader({ group: group({ kind: "sessionGroup", groupPath: "old" }), onClick, onToggleHidden });
    const button = screen.getByTestId("sidebar-group-header").querySelector<HTMLElement>("button[aria-expanded]")!;
    fireEvent.touchStart(button, { touches: [{ clientX: 10, clientY: 10 }] });
    act(() => vi.advanceTimersByTime(500));
    fireEvent.touchEnd(button);
    fireEvent.click(button);
    fireEvent.click(screen.getByTestId("sidebar-group-context-menu-hide"));
    expect(onClick).not.toHaveBeenCalled();
    expect(onToggleHidden).toHaveBeenCalledOnce();

    fireEvent.keyDown(button, { key: "Enter" });
    fireEvent.click(button);
    expect(onClick).toHaveBeenCalledOnce();
  });
});
