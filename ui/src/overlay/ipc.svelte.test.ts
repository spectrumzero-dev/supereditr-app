import "../lib/tests/animation";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import reviewJson from "../../../tests/contracts/overlay-review.json?raw";
import type { EventPayloads } from "../lib/ipc-names";
import Overlay from "./Overlay.svelte";

type Listener = (event: { payload: unknown }) => void;
const tauri = vi.hoisted(() => {
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  return { listen: vi.fn(), invoke: vi.fn(async (_command: string, _args: unknown) => {}) };
});
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));

globalThis.ResizeObserver ??= class {
  observe() {}
  unobserve() {}
  disconnect() {}
};

const fixture: {
  session: EventPayloads["overlay:session"];
  partial: EventPayloads["overlay:engine"];
  done: EventPayloads["overlay:engine"];
  apply: { id: number; text: string; anyway: boolean };
} = JSON.parse(reviewJson);

afterEach(() => { vi.clearAllMocks(); });

it("replays a Rust review through the adapter and applies the current run only once", async () => {
  const listeners = new Map<string, Listener>();
  tauri.listen.mockImplementation(async (event: string, handler: Listener) => {
    listeners.set(event, handler);
    return () => listeners.delete(event);
  });
  const send = <E extends keyof EventPayloads>(event: E, payload: EventPayloads[E]) =>
    act(() => listeners.get(event)!({ payload }));
  const panel = render(Overlay);
  await waitFor(() => expect(listeners.has("overlay:session")).toBe(true));
  await send("overlay:session", fixture.session);
  await fireEvent.keyDown(window, { key: "r" });
  await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("run_preset", {
    id: fixture.session.id, run: 1, presetId: "proofread", steer: null, fresh: true,
  }));
  await send("overlay:engine", fixture.partial);
  await send("overlay:engine", { ...fixture.done, run: 0 });
  await send("overlay:engine", { ...fixture.done, presetId: "shorter" });
  expect(screen.getByRole("img", { name: "Working" })).toBeTruthy();
  await send("overlay:engine", fixture.done);
  expect(screen.queryByText(/from earlier/)).toBeNull();
  await send("overlay:engine", { ...fixture.done, remembered: true });
  expect(screen.getByText(/from earlier/)).toBeTruthy();

  await send("overlay:command", "apply");
  await send("overlay:command", "apply");
  const writes = () => tauri.invoke.mock.calls.filter(([command]) => command === "apply_text");
  await waitFor(() => expect(writes()).toEqual([["apply_text", fixture.apply]]));
  await send("overlay:replace-anyway", fixture.session.id);
  await send("overlay:command", "apply");
  await waitFor(() => expect(writes()).toEqual([
    ["apply_text", fixture.apply], ["apply_text", { ...fixture.apply, anyway: true }],
  ]));
  panel.unmount();
  expect(listeners.size).toBe(0);
});

it("disposes registrations that finish after unmount", async () => {
  const stop = vi.fn();
  let finish!: () => void;
  const pending = new Promise<() => void>((resolve) => { finish = () => resolve(stop); });
  tauri.listen.mockReturnValue(pending);
  const panel = render(Overlay);
  await waitFor(() => expect(tauri.listen).toHaveBeenCalled());
  panel.unmount();
  finish();
  await waitFor(() => expect(stop).toHaveBeenCalledTimes(tauri.listen.mock.calls.length));
});
