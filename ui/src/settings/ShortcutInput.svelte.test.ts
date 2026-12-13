import { fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { beforeEach, describe, expect, it, vi } from "vitest";
import ShortcutInput from "./ShortcutInput.svelte";

// The app frees SuperEditr's shortcuts when asked; the test decides when that finishes.
let finishPause: (problems: string[]) => void = () => {};
const pauseShortcuts = vi.fn(
  (paused: boolean) =>
    new Promise<string[]>((resolve) => {
      if (paused) finishPause = resolve;
      else resolve([]);
    }),
);
vi.mock("./ipc", () => ({ api: { pauseShortcuts: (paused: boolean) => pauseShortcuts(paused), checkShortcut: async () => null } }));

const props = { value: "Ctrl+Alt+K", slot: "review", labelledby: "label", describedby: "description", onchange: () => {} };

describe("ShortcutInput", () => {
  beforeEach(() => pauseShortcuts.mockClear());

  it("starts recording only once the shortcuts are free", async () => {
    render(ShortcutInput, props);
    await fireEvent.click(screen.getByRole("button"));
    expect(pauseShortcuts).toHaveBeenCalledWith(true);
    expect(screen.queryByText("Type shortcut…")).toBeNull();
    finishPause([]);
    expect(await screen.findByText("Type shortcut…")).toBeTruthy();
  });

  it("says why when the shortcuts couldn’t be freed, and turns them back on", async () => {
    render(ShortcutInput, props);
    await fireEvent.click(screen.getByRole("button"));
    finishPause(["Hyprland refused to unbind Ctrl+Alt+K."]);
    expect(await screen.findByRole("alert")).toHaveProperty("textContent", "Hyprland refused to unbind Ctrl+Alt+K.");
    await tick();
    expect(screen.queryByText("Type shortcut…")).toBeNull();
    expect(pauseShortcuts).toHaveBeenLastCalledWith(false);
  });
});
