// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { renderHook, act, cleanup } from "@testing-library/react";

vi.mock("../../lib/api", () => ({ fetchSessions: vi.fn() }));
vi.mock("../../lib/repoAppearanceStore", () => ({ refreshRepoAppearances: () => Promise.resolve() }));

import { useSessions } from "../useSessions";
import { fetchSessions, type SessionsEnvelope, type RuntimeCursor } from "../../lib/api";
import { isServerDown, setServerDown } from "../../lib/connectionState";
import { RESUME_HIDDEN_MIN_MS } from "../domEvents";

const GAP = 3000;
const DEADLINE = 15000;
const cursor = (revision: bigint, epoch = "boot"): RuntimeCursor => ({ epoch, revision });
const envelope = (ids: string[], revision = 10n, epoch = "boot"): SessionsEnvelope => ({
  sessions: ids.map((id) => ({ id, color: null })) as SessionsEnvelope["sessions"],
  workspace_ordering: ids,
  cursor: cursor(revision, epoch),
});
const ids = (result: { current: { sessions: { id: string }[] } }) => result.current.sessions.map((s) => s.id);
async function settle(ms = 0) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.mocked(fetchSessions).mockReset();
  setServerDown(false);
});
afterEach(() => {
  cleanup();
  Reflect.deleteProperty(document, "visibilityState");
  vi.clearAllTimers();
  vi.useRealTimers();
  setServerDown(false);
});

describe("useSessions polling", () => {
  it("aborts every deadline, marks offline, and starts exactly one successor", async () => {
    const signals: AbortSignal[] = [];
    let active = 0;
    let peak = 0;
    vi.mocked(fetchSessions).mockImplementation(
      (signal) =>
        new Promise((resolve) => {
          signals.push(signal!);
          peak = Math.max(peak, ++active);
          signal!.addEventListener(
            "abort",
            () => {
              active--;
              resolve(null);
            },
            { once: true },
          );
        }),
    );
    const { result, unmount } = renderHook(() => useSessions());
    for (let i = 0; i < 3; i++) {
      await settle(DEADLINE);
      expect(signals[i]!.aborted).toBe(true);
      expect(active).toBe(0);
      expect(result.current.loaded).toBe(true);
      expect(result.current.error).toBe(true);
      expect(isServerDown()).toBe(true);
      await settle(GAP);
      expect(signals).toHaveLength(i + 2);
    }
    expect(peak).toBe(1);
    unmount();
    expect(signals.at(-1)!.aborted).toBe(true);
    await settle(DEADLINE + GAP);
    expect(signals).toHaveLength(4);
  });

  it("retains rows and ordering on timeout, recovers, and rejects the FIRST expired transport's late answer", async () => {
    const stale = Promise.withResolvers<SessionsEnvelope>();
    vi.mocked(fetchSessions)
      .mockResolvedValueOnce(envelope(["initial"]))
      .mockImplementationOnce(() => stale.promise)
      .mockResolvedValue(envelope(["fresh"], 12n));
    const { result } = renderHook(() => useSessions());
    await settle();
    await settle(GAP + DEADLINE);
    expect(ids(result)).toEqual(["initial"]);
    expect(result.current.workspaceOrdering).toEqual(["initial"]);
    expect(result.current.error).toBe(true);
    expect(vi.mocked(fetchSessions).mock.calls[1]![0]!.aborted).toBe(true);
    await settle(GAP);
    expect(ids(result)).toEqual(["fresh"]);
    expect(result.current.error).toBe(false);
    expect(isServerDown()).toBe(false);
    await act(async () => stale.resolve(envelope(["stale"], 99n)));
    expect(ids(result)).toEqual(["fresh"]);
  });

  it("retry drops a hanging read and reads now, and the dropped read's deadline and late answer never land", async () => {
    const hung = Promise.withResolvers<SessionsEnvelope | null>();
    vi.mocked(fetchSessions)
      .mockResolvedValueOnce(envelope(["initial"], 1n))
      .mockImplementationOnce(() => hung.promise)
      .mockResolvedValueOnce(envelope(["fresh"], 3n))
      .mockImplementation(() => new Promise(() => {}));
    const { result } = renderHook(() => useSessions());
    await settle();
    await settle(GAP);
    expect(fetchSessions).toHaveBeenCalledTimes(2);

    // Try again redials first, and the redial's resync queues a refresh behind the hanging read.
    act(() => {
      result.current.refresh();
      result.current.retry();
    });
    expect(fetchSessions).toHaveBeenCalledTimes(3);
    expect(vi.mocked(fetchSessions).mock.calls[1]![0]!.aborted).toBe(true);
    await settle();
    expect(ids(result)).toEqual(["fresh"]);
    // The queued refresh went with the dropped read: the next read is the poll's.
    expect(fetchSessions).toHaveBeenCalledTimes(3);
    await settle(GAP - 1);
    expect(fetchSessions).toHaveBeenCalledTimes(3);
    await act(async () => hung.resolve(envelope(["stale"], 9n)));
    expect(ids(result)).toEqual(["fresh"]);

    // Past the dropped read's deadline, before the next poll's own.
    await settle(DEADLINE + 1 - (GAP - 1));
    expect(result.current.error).toBe(false);
    expect(isServerDown()).toBe(false);
  });

  it.each(["visibilitychange", "pageshow"])(
    "a page returning from a long hide (%s) drops a hanging read and reads now, before any banner shows",
    async (wake) => {
      vi.mocked(fetchSessions)
        .mockResolvedValueOnce(envelope(["initial"], 1n))
        .mockImplementationOnce(() => new Promise(() => {}))
        .mockResolvedValue(envelope(["fresh"], 3n));
      const { result } = renderHook(() => useSessions());
      await settle();
      await settle(GAP);
      expect(fetchSessions).toHaveBeenCalledTimes(2);
      expect(isServerDown()).toBe(false);

      act(() => {
        Object.defineProperty(document, "visibilityState", { configurable: true, value: "hidden" });
        document.dispatchEvent(new Event("visibilitychange"));
        Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
      });
      await settle(RESUME_HIDDEN_MIN_MS);
      act(() => {
        if (wake === "visibilitychange") document.dispatchEvent(new Event("visibilitychange"));
        else window.dispatchEvent(new Event("pageshow"));
      });
      expect(fetchSessions).toHaveBeenCalledTimes(3);
      expect(vi.mocked(fetchSessions).mock.calls[1]![0]!.aborted).toBe(true);
      await settle();
      expect(ids(result)).toEqual(["fresh"]);
      expect(isServerDown()).toBe(false);
    },
  );

  it("a page returning from a short hide leaves a hanging read in flight", async () => {
    vi.mocked(fetchSessions)
      .mockResolvedValueOnce(envelope(["initial"], 1n))
      .mockImplementationOnce(() => new Promise(() => {}));
    renderHook(() => useSessions());
    await settle();
    await settle(GAP);
    expect(fetchSessions).toHaveBeenCalledTimes(2);

    act(() => {
      Object.defineProperty(document, "visibilityState", { configurable: true, value: "hidden" });
      document.dispatchEvent(new Event("visibilitychange"));
      Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
    });
    await settle(RESUME_HIDDEN_MIN_MS - 1);
    act(() => document.dispatchEvent(new Event("visibilitychange")));
    window.dispatchEvent(new Event("pageshow"));
    expect(fetchSessions).toHaveBeenCalledTimes(2);
    expect(vi.mocked(fetchSessions).mock.calls[1]![0]!.aborted).toBe(false);
  });

  it("a returning network drops a hanging read and reads now, before any banner shows", async () => {
    vi.mocked(fetchSessions)
      .mockResolvedValueOnce(envelope(["initial"], 1n))
      .mockImplementationOnce(() => new Promise(() => {}))
      .mockResolvedValueOnce(envelope(["fresh"], 3n))
      .mockImplementation(() => new Promise(() => {}));
    const { result } = renderHook(() => useSessions());
    await settle();
    await settle(GAP);
    expect(fetchSessions).toHaveBeenCalledTimes(2);
    expect(isServerDown()).toBe(false);

    act(() => window.dispatchEvent(new Event("offline")));
    expect(fetchSessions).toHaveBeenCalledTimes(2);
    act(() => window.dispatchEvent(new Event("online")));
    expect(fetchSessions).toHaveBeenCalledTimes(3);
    expect(vi.mocked(fetchSessions).mock.calls[1]![0]!.aborted).toBe(true);
    await settle();
    expect(ids(result)).toEqual(["fresh"]);
    expect(isServerDown()).toBe(false);
  });
});

describe("connectivity independently of canonical admission", () => {
  it.each(["boot", "previous"])(
    "clears offline on a valid stale %s response without regressing state",
    async (staleEpoch) => {
      vi.mocked(fetchSessions)
        .mockResolvedValueOnce(envelope(["A", "B"], 10n, "previous"))
        .mockResolvedValue(envelope(["A", "B"]));
      const { result } = renderHook(() => useSessions());
      await settle();
      await settle(GAP);
      act(() =>
        result.current.applySessionMutation({
          session: { ...result.current.sessions[1]!, color: "green" },
          cursor: cursor(12n),
        }),
      );
      vi.mocked(fetchSessions).mockResolvedValueOnce(null);
      await settle(GAP);
      expect(result.current.error).toBe(true);
      expect(isServerDown()).toBe(true);
      vi.mocked(fetchSessions).mockResolvedValueOnce(
        envelope(["B", "A"], staleEpoch === "boot" ? 11n : 99n, staleEpoch),
      );
      await settle(GAP);
      expect(result.current.error).toBe(false);
      expect(isServerDown()).toBe(false);
      expect(ids(result)).toEqual(["A", "B"]);
      expect(result.current.workspaceOrdering).toEqual(["A", "B"]);
      expect(result.current.observedById).toEqual({ A: cursor(10n), B: cursor(12n) });
      expect(result.current.sessions[1]!.color).toBe("green");
    },
  );
});

describe("canonical session receipts", () => {
  it("installs A11 after B12, fences stale GET/order, and publishes per-id rows and observations atomically", async () => {
    vi.mocked(fetchSessions).mockResolvedValue(envelope(["A", "B"]));
    const trace: { color: string | null | undefined; revision: bigint | undefined }[] = [];
    const { result } = renderHook(() => {
      const state = useSessions();
      trace.push({
        color: state.sessions.find((row) => row.id === "A")?.color,
        revision: state.observedById.A?.revision,
      });
      return state;
    });
    await settle();
    const mutation = (id: string, revision: bigint, color: string | null) => ({
      session: { ...result.current.sessions.find((row) => row.id === id)!, color },
      cursor: cursor(revision),
    });
    act(() => result.current.applySessionMutation(mutation("B", 12n, "green")));
    expect(result.current.observedById.A).toEqual(cursor(10n));
    act(() => result.current.applySessionMutation(mutation("A", 11n, "red")));
    expect(result.current.sessions.map((row) => row.color)).toEqual(["red", "green"]);
    expect(result.current.observedById).toEqual({ A: cursor(11n), B: cursor(12n) });
    vi.mocked(fetchSessions).mockResolvedValueOnce(envelope(["B", "A"], 11n));
    await settle(GAP);
    expect(ids(result)).toEqual(["A", "B"]);
    expect(result.current.workspaceOrdering).toEqual(["A", "B"]);
    expect(result.current.sessions.map((row) => row.color)).toEqual(["red", "green"]);
    vi.mocked(fetchSessions).mockResolvedValueOnce(envelope(["B", "A"], 12n));
    await settle(GAP);
    expect(ids(result)).toEqual(["B", "A"]);
    expect(result.current.observedById).toEqual({ A: cursor(12n), B: cursor(12n) });
    expect(trace.some((row) => row.revision === 11n && row.color !== "red")).toBe(false);
  });

  it("synchronously fences same-batch GETs but compares mutation ACKs only to their own row", async () => {
    const poll = Promise.withResolvers<SessionsEnvelope>();
    vi.mocked(fetchSessions)
      .mockResolvedValueOnce(envelope(["A", "B"]))
      .mockImplementationOnce(() => poll.promise);
    const { result } = renderHook(() => useSessions());
    await settle();
    await settle(GAP);
    await act(async () => {
      result.current.applySessionMutation({
        session: { ...result.current.sessions[1]!, color: "green" },
        cursor: cursor(12n),
      });
      result.current.applySessionMutation({
        session: { ...result.current.sessions[0]!, color: "red" },
        cursor: cursor(11n),
      });
      poll.resolve(envelope(["B", "A"], 11n));
    });
    expect(ids(result)).toEqual(["A", "B"]);
    expect(result.current.sessions.map((row) => row.color)).toEqual(["red", "green"]);
    expect(result.current.observedById).toEqual({ A: cursor(11n), B: cursor(12n) });
    act(() => {
      result.current.applySessionMutation({
        session: { ...result.current.sessions[0]!, color: "amber" },
        cursor: cursor(13n),
      });
      result.current.applySessionMutation({
        session: { ...result.current.sessions[0]!, color: null },
        cursor: cursor(11n),
      });
    });
    expect(result.current.sessions[0]!.color).toBe("amber");
    expect(result.current.observedById.A).toEqual(cursor(13n));
  });

  it("keeps polled queue and subagent hints through mutations until the next canonical poll", async () => {
    const polled = envelope(["A"]);
    polled.sessions[0]!.queue_reason = "compacting";
    polled.sessions[0]!.subagents = [{ id: "c1", title: "Child", state: "running" }];
    polled.sessions[0]!.subagents_total = 3;
    vi.mocked(fetchSessions).mockResolvedValueOnce(polled);
    const { result } = renderHook(() => useSessions());
    await settle();
    const { queue_reason: _q, subagents: _s, subagents_total: _t, ...bare } = result.current.sessions[0]!;
    act(() => result.current.applySession({ ...bare, color: "green" }));
    act(() => result.current.applySessionMutation({ session: { ...bare, color: "red" }, cursor: cursor(11n) }));
    expect(result.current.sessions[0]).toMatchObject({ color: "red", queue_reason: "compacting", subagents_total: 3 });
    expect(result.current.sessions[0]!.subagents).toEqual(polled.sessions[0]!.subagents);
    vi.mocked(fetchSessions).mockResolvedValueOnce(envelope(["A"], 12n));
    await settle(GAP);
    expect(result.current.sessions[0]!.queue_reason).toBeUndefined();
    expect(result.current.sessions[0]!.subagents).toBeUndefined();
    expect(result.current.sessions[0]!.subagents_total).toBeUndefined();
  });

  it("restarts epochs explicitly, drops abandoned responses, and removes observations for deleted ids", async () => {
    vi.mocked(fetchSessions).mockResolvedValueOnce(envelope(["A", "B"], 100n, "old"));
    const { result } = renderHook(() => useSessions());
    await settle();
    const oldA = result.current.sessions[0]!;
    vi.mocked(fetchSessions).mockResolvedValueOnce(envelope(["A"], 1n, "new"));
    await settle(GAP);
    act(() => result.current.applySessionMutation({ session: { ...oldA, color: "red" }, cursor: cursor(999n, "old") }));
    vi.mocked(fetchSessions).mockResolvedValueOnce(envelope(["B"], 1000n, "old"));
    await settle(GAP);
    expect(ids(result)).toEqual(["A"]);
    expect(result.current.runtimeEpoch).toBe("new");
    expect(result.current.observedById).toEqual({ A: cursor(1n, "new") });
    vi.mocked(fetchSessions).mockResolvedValueOnce(envelope(["A"], 2n, "new"));
    await settle(GAP);
    expect(result.current.observedById.A).toEqual(cursor(2n, "new"));
    act(() => result.current.applySession({ ...result.current.sessions[0]!, color: "green" }));
    expect(result.current.observedById.A).toBeUndefined();
  });
});
