import { fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { LinuxSetup as Report } from "../lib/types";
import { api } from "./ipc";
import LinuxSetup from "./LinuxSetup.svelte";

const report = (ok: boolean): Report => ({
  desktop: "Omarchy 4.0.6 on Hyprland 0.56.2",
  omarchy: true,
  checks: [{ name: "Web pages and Electron apps", ok, detail: ok ? "The flag is there." : "The flag is missing." }],
  changes: [{ path: "~/.config/chromium-flags.conf", what: "Add the flag.", needed: !ok }],
  restart: [],
});

beforeEach(() => vi.useFakeTimers({ shouldAdvanceTime: true }));
afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it("doesn't go back to the state from before a run when an older refresh answers after it", async () => {
  const load = vi.spyOn(api, "linuxSetup").mockResolvedValue(report(false));
  vi.spyOn(api, "setUpOmarchy").mockResolvedValue(["Added the flag"]);
  render(LinuxSetup);
  await fireEvent.click(await screen.findByRole("button", { name: "Set up Omarchy…" }));
  // The page's own refresh starts, and is slow to answer.
  let answer!: (value: Report) => void;
  load.mockReturnValueOnce(new Promise((resolve) => (answer = resolve)));
  await vi.advanceTimersByTimeAsync(4000);
  expect(load).toHaveBeenCalledTimes(2);
  load.mockResolvedValue(report(true));
  await fireEvent.click(screen.getByRole("button", { name: "Make these changes" }));
  expect(await screen.findByText("The flag is there.")).toBeTruthy();
  answer(report(false));
  await vi.advanceTimersByTimeAsync(10);
  expect(screen.queryByText("The flag is missing.")).toBeNull();
});

it("shows answers that take longer than the time between refreshes", async () => {
  const answers: ((value: Report) => void)[] = [];
  vi.spyOn(api, "linuxSetup").mockImplementation(() => new Promise((resolve) => answers.push(resolve)));
  render(LinuxSetup);
  await vi.advanceTimersByTimeAsync(4000);
  expect(answers).toHaveLength(2);
  answers[0](report(true));
  expect(await screen.findByText("The flag is there.")).toBeTruthy();
});
