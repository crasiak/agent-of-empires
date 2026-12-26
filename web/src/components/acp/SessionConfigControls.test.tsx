// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";

import {
  ConfigOptionSwitchFailedNotice,
  SessionConfigControls,
  type ModelDefaultTarget,
} from "./SessionConfigControls";
import type { AcpState, ConfigOptionDescriptor } from "../../lib/acpTypes";
import { toastBus, type ToastApi } from "../../lib/toastBus";

const defaults = vi.hoisted(() => ({ loadSessionModelDefault: vi.fn(), saveAgentModelDefault: vi.fn() }));
vi.mock("../../lib/agentModelDefault", () => defaults);
const NAMES: Record<string, string> = { claude: "Claude Code", codex: "Codex", cursor: "Cursor" };
vi.mock("../../lib/agentDisplayName", () => ({
  useAgentDisplayNames: () => (agent: string) => NAMES[agent] ?? agent,
}));

afterEach(() => {
  cleanup();
});

const option = (id: string, name: string, category: string, names: string[]): ConfigOptionDescriptor => ({
  id,
  name,
  category,
  current_value: names[0]!.toLowerCase().replace(/ /g, "_"),
  options: names.map((n) => ({ value: n.toLowerCase().replace(/ /g, "_"), name: n })),
});
const MODEL: ConfigOptionDescriptor = {
  ...option("model", "Model", "model", ["x"]),
  current_value: "claude-opus-4-7",
  options: [
    { value: "claude-opus-4-7", name: "Claude Opus 4.7" },
    { value: "claude-sonnet-4-6", name: "Claude Sonnet 4.6" },
  ],
};

function mount(
  configOptions: ConfigOptionDescriptor[],
  pendingConfigOption: AcpState["pendingConfigOption"] = null,
  onSetConfigOption = vi.fn(),
  provider?: { current?: string | null; pending?: string | null; onSet?: () => void },
) {
  const utils = render(
    <SessionConfigControls
      configOptions={configOptions}
      pendingConfigOption={pendingConfigOption}
      onSetConfigOption={onSetConfigOption}
      provider={provider?.current ?? null}
      providerPending={provider?.pending ?? null}
      onSetProvider={provider?.onSet}
    />,
  );
  return { ...utils, onSetConfigOption };
}

const toggle = (id: string, name: string, current: "on" | "off"): ConfigOptionDescriptor => ({
  ...option(id, name, "model_config", ["On", "Off"]),
  current_value: current,
});
const FAST = toggle("fast", "Fast mode", "off");
const ULTRACODE = toggle("ultracode", "Ultracode", "on");

const byId = (id: string) => screen.queryByTestId(`config-option-${id}`);

describe("SessionConfigControls", () => {
  it("renders only on/off model_config options as switches that send the opposite value", () => {
    const notOnOff = option("tier", "Tier", "model_config", ["Standard", "Priority"]);
    const wrongCategory = { ...toggle("beta", "Beta", "off"), category: "future_category" };
    const { onSetConfigOption } = mount([MODEL, FAST, ULTRACODE, notOnOff, wrongCategory]);

    expect(screen.getAllByRole("switch").map((el) => el.getAttribute("aria-label"))).toEqual([
      "Fast mode",
      "Ultracode",
    ]);
    expect(screen.getByRole("switch", { name: "Fast mode" }).getAttribute("aria-checked")).toBe("false");
    expect(screen.getByRole("switch", { name: "Ultracode" }).getAttribute("aria-checked")).toBe("true");

    fireEvent.click(screen.getByRole("switch", { name: "Fast mode" }));
    fireEvent.click(screen.getByRole("switch", { name: "Ultracode" }));
    expect(onSetConfigOption.mock.calls).toEqual([
      ["fast", "on"],
      ["ultracode", "off"],
    ]);
  });

  it("filters by model name and provider/model id, sends the advertised value, and resets on reopen", () => {
    const models: ConfigOptionDescriptor = {
      ...MODEL,
      options: [
        ...MODEL.options,
        { value: "stepcode-openai/gpt-6.1-sol-sys-paygo", name: "GPT 6.1 Sol" },
        { value: "stepcode/deepseek-v4-flash-wandb", name: "DeepSeek V4 Flash" },
      ],
    };
    const { onSetConfigOption } = mount([models]);
    fireEvent.click(byId("model")!);
    const search = screen.getByRole("textbox", { name: "Search models" });
    for (const [query, values] of [
      ["sOnNeT", ["claude-sonnet-4-6"]],
      ["  STEPCODE-OPENAI   sol  ", ["stepcode-openai/gpt-6.1-sol-sys-paygo"]],
      ["deepseek-v4", ["stepcode/deepseek-v4-flash-wandb"]],
      ["no-such-model", []],
      ["   ", models.options.map((opt) => opt.value)],
    ] as const) {
      fireEvent.change(search, { target: { value: query } });
      const items = screen.queryAllByRole("menuitem");
      expect(items.map((item) => item.getAttribute("data-testid"))).toEqual(
        values.map((value) => `config-option-model-value-${value}`),
      );
      expect(screen.queryByRole("status") !== null).toBe(values.length === 0);
      expect(onSetConfigOption).not.toHaveBeenCalled();
    }
    fireEvent.change(search, { target: { value: "stepcode-openai" } });
    fireEvent.click(byId("model-value-stepcode-openai/gpt-6.1-sol-sys-paygo")!);
    expect(onSetConfigOption).toHaveBeenCalledExactlyOnceWith("model", "stepcode-openai/gpt-6.1-sol-sys-paygo");
    expect(byId("model")!.textContent).toContain("Claude Opus 4.7");
    fireEvent.click(byId("model")!);
    expect((screen.getByRole("textbox", { name: "Search models" }) as HTMLInputElement).value).toBe("");
    expect(screen.getAllByRole("menuitem")).toHaveLength(models.options.length);
  });

  // Selecting unmounts whatever held focus, so keyboard paths hand it back to the chip (#4894).
  it("returns focus to the chip after keyboard selection and leaves pointer clicks alone", () => {
    const { onSetConfigOption } = mount([MODEL]);
    const chip = byId("model")!;
    fireEvent.click(chip);
    const search = screen.getByRole("textbox", { name: "Search models" });
    fireEvent.change(search, { target: { value: "sonnet" } });
    fireEvent.keyDown(search, { key: "Enter" });
    expect(onSetConfigOption).toHaveBeenCalledExactlyOnceWith("model", "claude-sonnet-4-6");
    expect(document.activeElement).toBe(chip);
    // A pointer click reports its click count; focus keeps following the browser's own rules.
    fireEvent.click(chip);
    const sonnet = byId("model-value-claude-sonnet-4-6") as HTMLButtonElement;
    sonnet.focus();
    fireEvent.click(sonnet, { detail: 1 });
    expect(document.activeElement).not.toBe(chip);
  });

  it("keeps the picker open when Escape cancels an IME composition", () => {
    mount([MODEL]);
    const chip = byId("model")!;
    fireEvent.click(chip);
    const search = screen.getByRole("textbox", { name: "Search models" });
    fireEvent.keyDown(search, { key: "Escape", isComposing: true });
    expect(chip.getAttribute("aria-expanded")).toBe("true");
    fireEvent.keyDown(search, { key: "Escape" });
    expect(chip.getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(chip);
  });

  // Safari ends the composition first, so the committing key arrives as keyCode 229 with isComposing false.
  it("ignores a composition-committing key that only reports keyCode 229", () => {
    const { onSetConfigOption } = mount([MODEL]);
    const chip = byId("model")!;
    fireEvent.click(chip);
    const search = screen.getByRole("textbox", { name: "Search models" });
    fireEvent.change(search, { target: { value: "sonnet" } });
    fireEvent.keyDown(search, { key: "Enter", keyCode: 229 });
    expect(onSetConfigOption).not.toHaveBeenCalled();
    expect(chip.getAttribute("aria-expanded")).toBe("true");
    // The real Enter that follows still selects.
    fireEvent.keyDown(search, { key: "Enter" });
    expect(onSetConfigOption).toHaveBeenCalledExactlyOnceWith("model", "claude-sonnet-4-6");
  });

  it("distinguishes an advertised model list with no options from a search with no matches", () => {
    mount([{ ...MODEL, options: [] }]);
    fireEvent.click(byId("model")!);
    expect(screen.getByRole("status").textContent).toBe("No models available.");
    fireEvent.change(screen.getByRole("textbox", { name: "Search models" }), { target: { value: "opus" } });
    expect(screen.getByRole("status").textContent).toBe("No models match your search.");
  });

  // Up when a floor's worth of room exists above, else the roomier side, clamped to what is visible (#3747).
  it.each([
    ["ample room above", 400, 420, 800, undefined, 0, "up", 288],
    ["cramped above, ample below", 50, 60, 800, undefined, 0, "down", 288],
    ["prefers up once the floor clears, even with more room below", 200, 220, 800, undefined, 0, "up", 192],
    ["cramped both ways, above larger", 50, 60, 100, undefined, 0, "up", 42],
    ["cramped both ways, below larger", 20, 30, 100, undefined, 0, "down", 62],
    ["exact tie resolves to up", 58, 68, 126, undefined, 0, "up", 50],
    // A zoom offset shifts the visible top, leaving too little room above.
    ["visualViewport offset flips the direction", 250, 270, 1000, 800, 200, "down", 288],
  ])("menu layout: %s", (_label, top, bottom, innerHeight, vvHeight, vvOffsetTop, direction, maxHeight) => {
    const restore = [
      ["innerHeight", Object.getOwnPropertyDescriptor(window, "innerHeight")],
      ["visualViewport", Object.getOwnPropertyDescriptor(window, "visualViewport")],
    ] as const;
    const rectSpy = vi.spyOn(Element.prototype, "getBoundingClientRect");
    try {
      Object.defineProperty(window, "innerHeight", { value: innerHeight, configurable: true, writable: true });
      Object.defineProperty(window, "visualViewport", {
        value:
          vvHeight == null
            ? undefined
            : { height: vvHeight, offsetTop: vvOffsetTop, addEventListener: vi.fn(), removeEventListener: vi.fn() },
        configurable: true,
        writable: true,
      });
      rectSpy.mockReturnValue({
        top,
        bottom,
        left: 0,
        right: 0,
        width: 0,
        height: bottom - top,
        x: 0,
        y: top,
        toJSON: () => ({}),
      } as DOMRect);
      mount([MODEL]);
      fireEvent.click(byId("model")!);
      const menu = document.getElementById("config-option-menu-model")!;
      expect(menu.className).toContain("fixed");
      expect(menu.style.left).toBe("0px");
      expect(menu.style.top).toBe(direction === "down" ? `${bottom + 4}px` : "");
      expect(menu.style.bottom).toBe(direction === "up" ? `${innerHeight - top + 4}px` : "");
      expect(menu.style.maxHeight).toBe(`${maxHeight}px`);
    } finally {
      rectSpy.mockRestore();
      for (const [key, descriptor] of restore) {
        if (descriptor) Object.defineProperty(window, key, descriptor);
        else delete (window as unknown as Record<string, unknown>)[key];
      }
    }
  });
});

describe("ConfigOptionSwitchFailedNotice", () => {
  it("renders nothing without a failure; otherwise names the option, shows the reason, and dismisses", () => {
    const onDismiss = vi.fn();
    const props = { configOptions: [MODEL], onDismiss };
    const { container, rerender } = render(<ConfigOptionSwitchFailedNotice failure={null} {...props} />);
    expect(container.firstChild).toBeNull();
    rerender(
      <ConfigOptionSwitchFailedNotice
        failure={{
          configId: "model",
          value: "claude-sonnet-4-6",
          reason: "rate limited",
          at: new Date().toISOString(),
        }}
        {...props}
      />,
    );
    const text = screen.getByTestId("config-option-switch-failed-notice").textContent;
    for (const s of ["Model", "Claude Sonnet 4.6", "rate limited"]) expect(text).toContain(s);
    fireEvent.click(screen.getByRole("button", { name: "Dismiss notice" }));
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });
});

describe("provider picker", () => {
  it("keeps the picker closed until its pending request settles", () => {
    const onSet = vi.fn();
    const props = {
      configOptions: [],
      pendingConfigOption: null,
      onSetConfigOption: vi.fn(),
      provider: "api",
      onSetProvider: onSet,
    };
    const { rerender } = render(<SessionConfigControls {...props} providerPending="bedrock" />);
    expect(screen.getByTestId("config-option-aoe-provider").hasAttribute("disabled")).toBe(true);
    fireEvent.click(screen.getByTestId("config-option-aoe-provider"));
    expect(screen.queryByRole("menu")).toBeNull();
    expect(onSet).not.toHaveBeenCalled();
    rerender(<SessionConfigControls {...props} />);
    fireEvent.click(screen.getByTestId("config-option-aoe-provider"));
    fireEvent.click(screen.getByTestId("config-option-aoe-provider-value-vertex"));
    expect(onSet).toHaveBeenCalledWith("vertex");
  });
});

describe("model default", () => {
  const open = vi.fn();
  const target: ModelDefaultTarget = { sessionId: "s1", agent: "claude", open };
  const LABEL = "Default for new Claude Code Sessions in Structured view";
  const toasts = { infoAction: vi.fn(), error: vi.fn(), action: vi.fn() };
  let resolveLoad: (value: unknown) => void = () => {};

  async function mountWithDefault(loaded: unknown, extra: Partial<Parameters<typeof SessionConfigControls>[0]> = {}) {
    defaults.loadSessionModelDefault.mockReturnValue(new Promise((r) => (resolveLoad = r)));
    toastBus.handler = toasts as unknown as ToastApi;
    const view = render(
      <SessionConfigControls
        configOptions={[MODEL]}
        pendingConfigOption={null}
        onSetConfigOption={vi.fn()}
        modelDefault={target}
        {...extra}
      />,
    );
    fireEvent.click(byId("model")!);
    // The route's profile and key for a `claude` Session, unless the case gives its own.
    const reply = loaded && typeof loaded === "object" ? { profile: "work", agent_key: "claude", ...loaded } : loaded;
    await act(async () => resolveLoad(reply));
    return view;
  }
  const item = () => screen.queryByRole("menuitemcheckbox", { name: LABEL });

  afterEach(() => {
    vi.clearAllMocks();
    toastBus.handler = null;
  });

  it.each([
    ["rejected", "Failed to save, please try again"],
    ["uncertain", "Could not confirm the save, please check the value"],
  ])("shows the save error and no confirmation when the save is %s", async (outcome, message) => {
    defaults.saveAgentModelDefault.mockResolvedValue(outcome);
    await mountWithDefault({ model: null, pinned: false });
    fireEvent.click(item()!);
    await waitFor(() => expect(toasts.error).toHaveBeenCalledWith(message));
    expect(toasts.infoAction).not.toHaveBeenCalled();
  });

  it("reloads for a new Agent while the menu is open, and saves for that Agent", async () => {
    const view = await mountWithDefault({ model: "claude-sonnet-4-6", pinned: false });
    defaults.loadSessionModelDefault.mockReturnValue(new Promise((r) => (resolveLoad = r)));
    view.rerender(
      <SessionConfigControls
        configOptions={[MODEL]}
        pendingConfigOption={null}
        onSetConfigOption={vi.fn()}
        modelDefault={{ ...target, agent: "codex" }}
      />,
    );
    const codex = screen.getByRole("menuitemcheckbox", { name: "Default for new Codex Sessions in Structured view" });
    // Claude's loaded default must not carry over to Codex.
    expect(codex.getAttribute("aria-disabled")).toBe("true");
    expect(defaults.loadSessionModelDefault).toHaveBeenCalledTimes(2);
    defaults.saveAgentModelDefault.mockResolvedValue("committed");
    await act(async () => resolveLoad({ profile: "work", agent_key: "codex", model: "gpt-5", pinned: false }));
    await act(async () => fireEvent.click(codex));
    expect(defaults.saveAgentModelDefault).toHaveBeenCalledWith("work", "codex", "claude-opus-4-7");
  });

  // `corp-cursor` is detected as Cursor, so its spawn reads Cursor's default; the Daemon names that key.
  it("saves under the profile and Agent the Daemon names for the Session, and names that Agent", async () => {
    defaults.saveAgentModelDefault.mockResolvedValue("committed");
    await mountWithDefault(
      { profile: "team", agent_key: "cursor", model: null, pinned: false },
      { modelDefault: { ...target, agent: "corp-cursor" } },
    );
    const cursor = screen.getByRole("menuitemcheckbox", { name: "Default for new Cursor Sessions in Structured view" });
    fireEvent.click(cursor);
    expect(defaults.saveAgentModelDefault).toHaveBeenCalledWith("team", "cursor", "claude-opus-4-7");
    await waitFor(() =>
      expect(toasts.infoAction).toHaveBeenCalledWith(
        "Claude Opus 4.7 is now the default for new Cursor Sessions in Structured view",
        "Agent defaults ›",
        open,
      ),
    );
  });

  it("is reached with the arrow keys", async () => {
    await mountWithDefault({ model: null, pinned: false });
    // Up from the current model wraps to the last item, the default row, and Down wraps back.
    fireEvent.keyDown(screen.getByRole("menu"), { key: "ArrowUp" });
    expect(document.activeElement).toBe(item());
    fireEvent.keyDown(screen.getByRole("menu"), { key: "ArrowDown" });
    expect(document.activeElement).toBe(screen.getByRole("menuitem", { name: /Claude Opus 4.7/ }));
  });
});
