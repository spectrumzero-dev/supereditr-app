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
const checkShortcut = vi.fn(async (_accelerator: string, _slot: string): Promise<string | null> => null);
vi.mock("./ipc", () => ({
  api: {
    pauseShortcuts: (paused: boolean) => pauseShortcuts(paused),
    checkShortcut: (accelerator: string, slot: string) => checkShortcut(accelerator, slot),
  },
}));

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

  it("cancels with Esc while the shortcuts are being freed, and never starts recording", async () => {
    render(ShortcutInput, props);
    await fireEvent.click(screen.getByRole("button"));
    await fireEvent.keyDown(window, { key: "Escape" });
    expect(pauseShortcuts).toHaveBeenLastCalledWith(false);
    finishPause([]);
    await tick();
    await tick();
    expect(screen.queryByText("Type shortcut…")).toBeNull();
  });

  it("saves a shortcut for the slot it was recorded for, even when another is shown by then", async () => {
    let answer!: (conflict: string | null) => void;
    checkShortcut.mockImplementationOnce(() => new Promise((resolve) => (answer = resolve)));
    const onchange = vi.fn();
    const { rerender } = render(ShortcutInput, { ...props, slot: "preset:formal", onchange });
    await fireEvent.click(screen.getByRole("button"));
    finishPause([]);
    await screen.findByText("Type shortcut…");
    await fireEvent.keyDown(window, { key: "e", code: "KeyE", ctrlKey: true, altKey: true });
    await vi.waitFor(() => expect(checkShortcut).toHaveBeenLastCalledWith("Control+Alt+E", "preset:formal"));
    await rerender({ slot: "preset:casual" });
    answer(null);
    await vi.waitFor(() => expect(onchange.mock.calls).toEqual([["Control+Alt+E", "preset:formal"]]));
  });

  it("keeps the shortcut recorded last, whatever order the checks answer in", async () => {
    const answers: ((conflict: string | null) => void)[] = [];
    checkShortcut.mockImplementation(() => new Promise((resolve) => answers.push(resolve)));
    const onchange = vi.fn();
    render(ShortcutInput, { ...props, onchange });
    for (const [key, code] of [
      ["e", "KeyE"],
      ["j", "KeyJ"],
    ]) {
      const asked = answers.length;
      await fireEvent.click(screen.getByRole("button"));
      finishPause([]);
      await screen.findByText("Type shortcut…");
      await fireEvent.keyDown(window, { key, code, ctrlKey: true, altKey: true });
      await vi.waitFor(() => expect(answers.length).toBe(asked + 1));
    }
    answers[1](null);
    answers[0](null);
    await tick();
    await tick();
    expect(onchange.mock.calls).toEqual([["Control+Alt+J", "review"]]);
    checkShortcut.mockImplementation(async () => null);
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
