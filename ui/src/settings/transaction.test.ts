import { expect, it, vi } from "vitest";
import type { Config, Saved, SettingsPayload } from "../lib/types";
import { settingsTransaction } from "./transaction";

function payload(revision: number, words: string[] = []): SettingsPayload {
  return {
    revision, recovery: null, keys: {}, accessibility: false, version: "1", platform: "linux",
    logPath: null, hotkeyProblems: [], keyLabels: {},
    config: {
      words, providers: [], active_provider: null, presets: [], offered_presets: [], default_preset: "", quick_fix_preset: "",
      style_notes: "", dialect: "", hotkeys: { review: "", quick_fix: "" },
      auto_popup: false, auto_min_chars: 12, auto_max_chars: 2000, select_sentence: true,
      keep_formatting: true, excluded_apps: [], offered_exclusions: [], show_timing: true,
      always_show_tips: false, diagnostic_log: false, offered_launch_at_login: false, onboarded: true,
    },
  };
}

function result(revision: number | null): Saved {
  return { revision, recovery: null, problems: [] };
}

async function setup() {
  let form: Config;
  const get = vi.fn<(reread: boolean) => Promise<SettingsPayload>>().mockResolvedValueOnce(payload(1));
  const save = vi.fn<(config: Config, revision: number) => Promise<Saved>>();
  const saved = vi.fn();
  const tx = settingsTransaction({ get, save }, {
    snapshot: () => structuredClone(form),
    loaded(fresh, blocked) { if (!blocked) form = fresh.config; },
    saved,
  });
  await tx.reload();
  function edit(changes: Partial<Config>) {
    Object.assign(form, changes);
    tx.changed();
  }
  return { get, save, saved, tx, edit };
}

it("keeps a later edit through a queued focus reload after an older save succeeds", async () => {
  const { get, save, saved, tx, edit } = await setup();
  let finish!: (value: Saved) => void;
  const pending = new Promise<Saved>((resolve) => { finish = resolve; });
  save.mockReturnValueOnce(pending).mockResolvedValueOnce(result(4));
  edit({ style_notes: "first" });
  const first = tx.save();
  await Promise.resolve();
  expect(save).toHaveBeenCalledWith(expect.objectContaining({ style_notes: "first" }), 1);
  get.mockResolvedValueOnce(payload(3, ["QuillPoint"]));
  const focus = tx.reload();
  edit({ style_notes: "second" });
  expect(get).toHaveBeenCalledTimes(1);
  finish(result(2));
  await Promise.all([first, focus]);
  expect(saved).toHaveBeenCalledWith(result(2), false);
  await tx.save();
  expect(save).toHaveBeenLastCalledWith(expect.objectContaining({ style_notes: "second", words: ["QuillPoint"] }), 3);
  expect(saved).toHaveBeenLastCalledWith(result(4), true);
});

it("merges edits made during a stale revision reload with the panel's dictionary update", async () => {
  const { get, save, tx, edit } = await setup();
  let finish!: (value: SettingsPayload) => void;
  const loading = new Promise<SettingsPayload>((resolve) => { finish = resolve; });
  let started!: () => void;
  const reading = new Promise<void>((resolve) => { started = resolve; });
  get.mockImplementationOnce(() => { started(); return loading; });
  save.mockResolvedValueOnce(result(null)).mockResolvedValueOnce(result(3));
  edit({ words: ["Rhyan"] });
  const done = tx.save();
  await reading;
  edit({ style_notes: "keep" });
  finish(payload(2, ["Brynlee"]));
  expect(await done).toBe(true);
  expect(save).toHaveBeenLastCalledWith(expect.objectContaining({ words: ["Brynlee", "Rhyan"], style_notes: "keep" }), 2);
});

it("retains words across a failed read and a partial repair, then merges them once", async () => {
  const { get, save, tx, edit } = await setup();
  edit({ words: ["Rhyan"] });
  get.mockRejectedValueOnce(new Error("busy"));
  await expect(tx.save(true)).rejects.toThrow("busy");
  get.mockResolvedValueOnce({
    ...payload(2),
    recovery: {
      issues: ["words"], writable: true, path: "settings.json", exclusionsSafe: true,
      destinationSafe: true, unavailableProviderIds: [], providerIdsComplete: true,
    },
  });
  await tx.save(true);
  expect(save).not.toHaveBeenCalled();
  get.mockResolvedValueOnce(payload(3, ["Kyndal"]));
  save.mockResolvedValueOnce(result(4));
  await tx.save(true);
  await tx.save();
  expect(get).toHaveBeenLastCalledWith(true);
  expect(save).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ words: ["Kyndal", "Rhyan"] }), 3);
});
