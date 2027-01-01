// @vitest-environment jsdom
// The sidebar system-health strip: the compact readout and its polling.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";

import { SidebarSystemHealth, SystemHealthStrip } from "../SystemHealthStrip";
import { SystemHealthEnabledContext } from "../../lib/systemHealth";
import { type SystemHealth, fetchSystemHealth } from "../../lib/api";

vi.mock("../../lib/api", () => ({ fetchSystemHealth: vi.fn() }));

const mockFetch = vi.mocked(fetchSystemHealth);

beforeEach(() => {
  vi.useFakeTimers();
  mockFetch.mockReset();
});

function health(overrides: Partial<SystemHealth> = {}): SystemHealth {
  return {
    status: "ok",
    cpu_fraction: 0.42,
    memory_used_bytes: 8 * 1024 ** 3,
    memory_total_bytes: 32 * 1024 ** 3,
    load_average: [1.5, 1.25, 0.5],
    swap_used_bytes: 0,
    swap_total_bytes: 0,
    agent_count: 2,
    proc_count: 7,
    agents: [],
    ...overrides,
  };
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

function Strip({ health: value }: { health: SystemHealth }) {
  return <SystemHealthStrip health={value} expanded={false} onToggle={() => {}} />;
}

describe("SystemHealthStrip", () => {
  it("reports CPU, memory and counts, bands memory by status, and hides the detail until opened", () => {
    render(<Strip health={health()} />);

    expect(screen.getByText("CPU 42%")).toBeTruthy();
    expect(screen.getByText("Mem 25%")).toBeTruthy();
    expect(screen.getByText("2 agents · 7 procs")).toBeTruthy();
    expect(screen.queryByTestId("system-health-detail")).toBeNull();
    cleanup();

    const cases: Array<[SystemHealth["status"], string]> = [
      ["ok", "text-status-running"],
      ["warn", "text-status-warning-text"],
      ["critical", "text-status-error"],
    ];
    for (const [status, expected] of cases) {
      const { unmount } = render(<Strip health={health({ status })} />);
      expect(screen.getByText(/^Mem /).classList.contains(expected)).toBe(true);
      unmount();
    }

    // Unknown figures read as ? rather than zero.
    render(<Strip health={health({ cpu_fraction: null, memory_total_bytes: 0 })} />);
    expect(screen.getByText("CPU ?")).toBeTruthy();
    expect(screen.getByText("Mem ?")).toBeTruthy();
  });

  it("does not stack requests when a sample outlives the gap", async () => {
    // A slow daemon must not leave a queue of samples behind it: the next
    // request is scheduled from when the last one settles, not on a clock.
    vi.useFakeTimers();
    const mockFetch = vi.mocked(fetchSystemHealth);
    let settle: (value: SystemHealth) => void = () => {};
    mockFetch.mockImplementation(() => new Promise<SystemHealth>((resolve) => (settle = resolve)));

    render(
      <SystemHealthEnabledContext.Provider value={true}>
        <SidebarSystemHealth />
      </SystemHealthEnabledContext.Provider>,
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(mockFetch.mock.calls.length).toBe(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(60000);
    });
    expect(mockFetch.mock.calls.length).toBe(1);

    await act(async () => {
      settle(health());
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(mockFetch.mock.calls.length).toBe(1);
  });

  it("does not start a second request when the detail opens mid-sample", async () => {
    // Opening the drill-down restarts the poll at a faster rate; if that
    // restart fired straight away, the host would be sampling twice at once.
    let settle: (value: SystemHealth) => void = () => {};
    mockFetch.mockResolvedValueOnce(health());

    render(
      <SystemHealthEnabledContext.Provider value={true}>
        <SidebarSystemHealth />
      </SystemHealthEnabledContext.Provider>,
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.getByTitle("System health")).toBeTruthy();

    // Second sample is left pending, so a request is in flight when the
    // disclosure opens.
    mockFetch.mockImplementation(() => new Promise<SystemHealth>((resolve) => (settle = resolve)));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(15000);
    });
    const callsWithOneInFlight = mockFetch.mock.calls.length;

    await act(async () => {
      fireEvent.click(screen.getByTitle("System health"));
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(mockFetch.mock.calls.length).toBe(callsWithOneInFlight);

    // Once the pending sample lands the faster loop resumes, and takes over
    // with exactly one request rather than the two it would have had in
    // flight.
    await act(async () => {
      settle(health());
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(mockFetch.mock.calls.length).toBe(callsWithOneInFlight + 1);
    await act(async () => {
      settle(health());
    });
  });

  it("stops polling while the tab is hidden and refreshes on return", async () => {
    mockFetch.mockResolvedValue(health());

    render(
      <SystemHealthEnabledContext.Provider value={true}>
        <SidebarSystemHealth />
      </SystemHealthEnabledContext.Provider>,
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
    await act(async () => {
      document.dispatchEvent(new Event("visibilitychange"));
      await vi.advanceTimersByTimeAsync(0);
    });

    const callsWhileHidden = mockFetch.mock.calls.length;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(16000);
    });
    expect(mockFetch.mock.calls.length).toBe(callsWhileHidden);

    // Returning to the foreground reads once immediately: a reading from a
    // minute ago is worse than no reading when you have just looked back.
    hidden.mockReturnValue(false);
    await act(async () => {
      document.dispatchEvent(new Event("visibilitychange"));
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(mockFetch.mock.calls.length).toBeGreaterThan(callsWhileHidden);
    hidden.mockRestore();
  });
});
