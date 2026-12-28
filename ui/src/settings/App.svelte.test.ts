import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import App from "./App.svelte";
import { api } from "./ipc";

// Settings first mounts Get Started, which measures its banner.
globalThis.ResizeObserver ??= class {
  observe() {}
  unobserve() {}
  disconnect() {}
};

// The licences page loads the notices file, over a megabyte, when it opens. The first load in a test
// run also has Vite transform it, which can take seconds on a busy CI runner, longer than a findBy
// query waits. Loading it here, under the hook's own timeout, leaves the tests timing only the page.
beforeAll(async () => {
  await import("./third-party-notices.json");
});

it("opens the bundled third-party licences from About and shows the Apache licence for Harper", async () => {
  render(App);
  await fireEvent.click(await screen.findByRole("button", { name: "About" }));
  await fireEvent.click(screen.getByRole("button", { name: "Third-party licences" }));
  expect(screen.getByRole("heading", { name: "Third-party licences" })).toBeTruthy();

  const harper = await screen.findByRole("button", { name: /^harper-core [\d.]+ Apache-2\.0$/ });
  expect(harper.getAttribute("aria-expanded")).toBe("false");
  expect(document.querySelector("pre")).toBeNull();
  await fireEvent.click(harper);
  expect(document.querySelector("pre")?.textContent).toContain("TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION");
  expect(screen.getByText("This package ships without a licence file.")).toBeTruthy();
  expect(screen.getByText("Standard SPDX text.")).toBeTruthy();

  await fireEvent.click(screen.getByRole("button", { name: "Back to About" }));
  expect(screen.getByRole("heading", { name: "About SuperEditr" })).toBeTruthy();
});

afterEach(() => {
  vi.restoreAllMocks();
});

it("unsubscribes even when Settings closes before registration completes", async () => {
  const stop = vi.fn();
  let finish!: () => void;
  const pending = new Promise<() => void>((resolve) => { finish = () => resolve(stop); });
  const registrations = vi.spyOn(api, "on").mockReturnValue(pending);
  const app = render(App);
  expect(registrations.mock.calls.map(([name]) => name)).toEqual(
    expect.arrayContaining(["settings:section", "settings:reload"]),
  );
  app.unmount();
  finish();
  await pending;
  expect(stop).toHaveBeenCalledTimes(registrations.mock.calls.length);
});

it.each([
  ["Get Started", "No AI set up"],
  ["Styles", "Styles other than Proofread need an AI."],
])("opens Models from the no-AI notice on %s", async (page, notice) => {
  vi.spyOn(api, "builtinAi").mockResolvedValue({ supported: false, available: false, message: null });
  render(App);
  await fireEvent.click(await screen.findByRole("button", { name: page }));
  expect(await screen.findByText(notice, { exact: false })).toBeTruthy();
  await fireEvent.click(screen.getByRole("button", { name: "Set up AI" }));
  expect(await screen.findByRole("heading", { name: "Models" })).toBeTruthy();
  expect(screen.getByRole("button", { name: "Scan" })).toBeTruthy();
});

it.each([
  ["macos", "button", /⌃⌥E or F6/],
  ["windows", "button", /Ctrl\+Shift\+F2/],
  ["linux", "combobox", /free on Omarchy/],
])("names each shortcut control and describes it on %s", async (platform, role, reviewHint) => {
  vi.spyOn(api, "get").mockResolvedValue({ ...await api.get(), platform });
  render(App);
  await fireEvent.click(await screen.findByRole("button", { name: "Shortcuts" }));
  expect(screen.getByRole(role, { name: /^Review selection\b/, description: reviewHint })).toBeTruthy();
  expect(screen.getByRole(role, { name: /^Quick fix\b/, description: /Applies your Quick fix style/ })).toBeTruthy();
  expect(screen.getByRole("checkbox", { name: "With nothing selected, use the sentence before the cursor", description: /Automatic suggestions never do this/ })).toBeTruthy();
  expect(screen.getByRole("checkbox", { name: "Always show key tips in the suggestion panel", description: /first few reviews/ })).toBeTruthy();
});

it("associates General, Dictionary and Styles controls with their captions", async () => {
  render(App);
  await fireEvent.click(await screen.findByRole("button", { name: "General" }));
  expect(screen.getByRole("checkbox", { name: "Suggest as soon as I select text", description: /shortcut only/ })).toBeTruthy();
  expect(screen.getByRole("spinbutton", { name: "Minimum selection", description: /characters Shorter selections/ })).toBeTruthy();
  expect(screen.getByRole("spinbutton", { name: "Maximum selection", description: /characters Longer selections/ })).toBeTruthy();
  expect(screen.getByRole("checkbox", { name: "Keep formatting when applying fixes", description: /Undo takes one step per fix/ })).toBeTruthy();
  expect(screen.getByRole("checkbox", { name: "Show response times" })).toBeTruthy();
  expect(screen.getByRole("checkbox", { name: "Open at login", description: /menu bar/ })).toBeTruthy();
  expect(screen.getByRole("checkbox", { name: "Keep a diagnostic log", description: /Turning it off deletes the log/ })).toBeTruthy();

  await fireEvent.click(screen.getByRole("button", { name: "Dictionary" }));
  expect(screen.getByRole("textbox", { name: "Words to keep" })).toBeTruthy();
  expect(screen.getByRole("combobox", { name: "English spelling", description: /rule-based checker and your AI/ })).toBeTruthy();

  await fireEvent.click(screen.getByRole("button", { name: "Styles" }));
  expect(screen.getByRole("textbox", { name: "Standing instructions", description: /Applied to every style/ })).toBeTruthy();
  expect(screen.getByRole("combobox", { name: "Default style", description: /suggestion panel normally opens with/ })).toBeTruthy();
  expect(screen.getByRole("combobox", { name: "Quick fix style", description: /without showing the changes first/ })).toBeTruthy();
  expect(screen.getByRole("textbox", { name: "Name" })).toBeTruthy();
  expect(screen.getByRole("textbox", { name: "Instruction" })).toBeTruthy();
  expect(screen.getByRole("button", { name: /^Shortcut\b/, description: /Runs this style on the selection/ })).toBeTruthy();
});

it("keeps Quick fix on its own style, and asks for one rather than pick a rewrite", async () => {
  const payload = await api.get();
  const presets = payload.config.presets.filter((p) => ["proofread", "polish", "shorter"].includes(p.id));
  payload.config = { ...payload.config, presets, default_preset: "proofread", quick_fix_preset: "polish" };
  vi.spyOn(api, "get").mockResolvedValue(payload);
  render(App);
  await fireEvent.click(await screen.findByRole("button", { name: "Styles" }));
  const quickFix = screen.getByRole<HTMLSelectElement>("combobox", { name: "Quick fix style" });
  expect(quickFix.value).toBe("polish");
  await fireEvent.change(screen.getByRole("combobox", { name: "Default style" }), { target: { value: "shorter" } });
  expect(quickFix.value).toBe("polish");

  const remove = async (name: RegExp) => {
    await fireEvent.click(screen.getByRole("button", { name }));
    await fireEvent.click(screen.getByRole("button", { name: "Delete style" }));
  };
  await remove(/^2\s*Polish$/);
  expect(quickFix.value).toBe("proofread");
  await remove(/^1\s*Proofread$/);
  expect(quickFix.selectedOptions[0].textContent).toBe("Choose a style");
});

it.each([
  ["macos", true],
  ["linux", true],
  ["windows", true],
])("offers automatic suggestions in General where the system reports selections (%s)", async (platform, offered) => {
  vi.spyOn(api, "get").mockResolvedValue({ ...await api.get(), platform });
  render(App);
  await fireEvent.click(await screen.findByRole("button", { name: "General" }));
  expect(screen.queryByRole("checkbox", { name: "Suggest as soon as I select text" }) !== null).toBe(offered);
  expect(screen.queryByRole("spinbutton", { name: "Minimum selection" }) !== null).toBe(offered);
});

it.each([
  ["linux", true],
  ["windows", true],
])("Get Started asks when suggestions show where they can show on their own (%s)", async (platform, offered) => {
  vi.spyOn(api, "get").mockResolvedValue({ ...await api.get(), platform, accessibility: true });
  render(App);
  await screen.findByRole("heading", { level: 1 });
  expect(screen.queryByRole("radio", { name: /When I select text/ }) !== null).toBe(offered);
  expect(screen.queryByRole("radio", { name: /Only when I press/ }) !== null).toBe(offered);
});

it("names the model setup fields for the provider and check result on screen", async () => {
  const payload = await api.get();
  const [claude] = payload.config.providers;
  const ollama = { id: "ollama", kind: "ollama", label: "Ollama", base_url: "http://localhost:11434", model: "gemma3:4b" } as const;
  payload.config = {
    ...payload.config,
    providers: [claude, { ...claude, id: "other-claude" }, ollama],
    active_provider: claude.id,
    onboarded: true,
  };
  vi.spyOn(api, "get").mockResolvedValue(payload);
  vi.spyOn(api, "checkProvider").mockImplementation(async (id) => ({
    ready: true, problem: null, code: null, models: id === ollama.id ? [ollama.model] : [],
  }));
  vi.spyOn(api, "activateProvider").mockResolvedValue({ ready: true, problem: null, code: null, models: [ollama.model] });
  render(App);

  expect(await screen.findByRole("combobox", { name: "Account" })).toBeTruthy();
  expect(screen.getByLabelText("API key")).toBeInstanceOf(HTMLInputElement);
  expect(screen.getByRole("textbox", { name: "Model" })).toBeTruthy();
  await fireEvent.click(screen.getByRole("radio", { name: "Ollama", description: /runs on/ }));
  expect(await screen.findByRole("combobox", { name: "Model" })).toBeTruthy();
  expect(screen.getByRole("textbox", { name: "Server URL" })).toBeTruthy();
  expect(screen.getByRole("textbox", { name: "Download a model", description: /Small models/ })).toBeTruthy();
});

it("keeps a failed edit and saves it with Retry after merging a change made outside Settings", async () => {
  const original = await api.get();
  const fresh = {
    ...original,
    config: { ...original.config, onboarded: true, words: ["Rhyan"], excluded_apps: ["com.example.QuillPoint"] },
    revision: 1,
  };
  const get = vi.spyOn(api, "get").mockResolvedValue(fresh);
  const save = vi.spyOn(api, "save")
    .mockRejectedValueOnce("The settings file changed on disk.")
    .mockResolvedValueOnce({ revision: 3, problems: [], recovery: null });

  render(App);
  await screen.findByRole("heading", { name: "Models" });
  await fireEvent.click(await screen.findByRole("button", { name: "Dictionary" }));
  await fireEvent.input(screen.getByPlaceholderText(/Rhyan/), { target: { value: "Brynlee" } });
  await fireEvent.click(screen.getByRole("button", { name: "Add" }));
  expect((await screen.findByRole("alert")).textContent).toContain("Couldn’t save your changes.");
  expect(screen.getByRole("button", { name: "Remove Brynlee" })).toBeTruthy();

  get.mockResolvedValue({
    ...fresh,
    revision: 2,
    config: { ...fresh.config, words: ["Rhyan", "Kyndal"], excluded_apps: [...fresh.config.excluded_apps, "com.example.Rhyan"] },
  });
  await fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  await screen.findByText("Saved");
  expect(get).toHaveBeenLastCalledWith(true);
  expect(save).toHaveBeenLastCalledWith(expect.objectContaining({
    words: ["Rhyan", "Kyndal", "Brynlee"],
    excluded_apps: ["com.example.QuillPoint", "com.example.Rhyan"],
  }), 2);
  await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
});

it("offers to reload an unreadable settings file and restores controls when it is repaired", async () => {
  const original = await api.get();
  const recovery = {
    path: "/example/settings.json",
    issues: ["Settings must contain a valid JSON object."],
    writable: false,
    exclusionsSafe: false,
    destinationSafe: false,
    unavailableProviderIds: [],
    providerIdsComplete: false,
  };
  const get = vi.spyOn(api, "get").mockResolvedValue({ ...original, recovery });
  const save = vi.spyOn(api, "save");
  render(App);
  expect((await screen.findByRole("status")).textContent).toContain("SuperEditr couldn’t load your settings");
  await fireEvent.click(screen.getByRole("button", { name: "Dictionary" }));
  expect(screen.queryByRole("heading", { name: "Dictionary" })).toBeNull();

  get.mockResolvedValue({ ...original, recovery: null });
  await fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByRole("heading", { name: "Dictionary" })).toBeTruthy();
  expect(save).not.toHaveBeenCalled();
});

it("keeps a model edit pending until the affected profile can be recovered", async () => {
  const original = await api.get();
  const profile = original.config.providers[0];
  const other = { ...profile, id: "quillpoint", label: "QuillPoint" };
  const restored = { ...other, label: "Brynlee", model: "recovered-model" };
  const fresh = {
    ...original,
    config: { ...original.config, onboarded: true, active_provider: profile.id, providers: [profile, other] },
    revision: 1,
  };
  const get = vi.spyOn(api, "get").mockResolvedValue(fresh);
  const save = vi.spyOn(api, "save")
    .mockRejectedValueOnce("The settings file changed on disk.")
    .mockResolvedValueOnce({ revision: 4, problems: [], recovery: null });
  render(App);

  const model = await screen.findByRole("textbox");
  await fireEvent.input(model, { target: { value: "new-model" } });
  await fireEvent.change(model);
  expect((await screen.findByRole("alert")).textContent).toContain("Couldn’t save your changes.");

  get.mockImplementation(async () => ({
    ...fresh,
    revision: 2,
    config: { ...fresh.config, providers: [restored] },
    recovery: {
      path: "/example/settings.json", issues: ["providers", "active_provider"],
      writable: true, exclusionsSafe: true, destinationSafe: false,
      unavailableProviderIds: [profile.id], providerIdsComplete: true,
    },
  }));
  await fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByText(/Your changes are still pending/)).toBeTruthy();
  expect(save).toHaveBeenCalledTimes(1);
  expect(screen.queryByRole("button", { name: "Remove" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Save" })).toBeNull();

  get.mockResolvedValue({
    ...fresh, revision: 3,
    config: { ...fresh.config, providers: [{ ...profile, label: "QuillPoint" }, restored] },
  });
  await fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  await screen.findByText("Saved");
  expect(save).toHaveBeenLastCalledWith(expect.objectContaining({
    providers: [{ ...profile, label: "QuillPoint", model: "new-model" }, restored],
  }), 3);
});

it("keeps a pending dictionary spelling while saving healthy settings and restores it after repair", async () => {
  const original = await api.get();
  const fresh = { ...original, revision: 1, config: { ...original.config, words: ["Rhyan"], diagnostic_log: true } };
  const recovery = {
    path: "/example/settings.json", issues: ["words"], writable: true,
    exclusionsSafe: true, destinationSafe: true, unavailableProviderIds: [], providerIdsComplete: true,
  };
  const get = vi.spyOn(api, "get").mockImplementation(async () => ({ ...fresh }));
  const save = vi.spyOn(api, "save")
    .mockRejectedValueOnce("The settings file changed on disk.")
    .mockResolvedValueOnce({ revision: 3, problems: [], recovery })
    .mockResolvedValueOnce({ revision: 5, problems: [], recovery: null });
  render(App);
  await fireEvent.click(await screen.findByRole("button", { name: "Dictionary" }));
  await fireEvent.click(await screen.findByRole("button", { name: "Remove Rhyan" }));
  await fireEvent.input(screen.getByPlaceholderText(/Rhyan/), { target: { value: "rhyan" } });
  await fireEvent.click(screen.getByRole("button", { name: "Add" }));
  expect((await screen.findByRole("alert")).textContent).toContain("Couldn’t save your changes.");

  get.mockResolvedValue({ ...fresh, revision: 2, recovery });
  await fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByText(/Your changes are still pending/)).toBeTruthy();
  expect(screen.getByRole<HTMLButtonElement>("button", { name: "Remove Rhyan" }).disabled).toBe(true);
  expect(screen.getByRole<HTMLInputElement>("textbox", { name: "Words to keep" }).disabled).toBe(true);
  expect(save).toHaveBeenCalledTimes(1);

  await fireEvent.click(screen.getByRole("button", { name: "General" }));
  await fireEvent.click(await screen.findByRole("checkbox", { name: "Keep a diagnostic log" }));
  await waitFor(() => expect(save).toHaveBeenLastCalledWith(expect.objectContaining({
    words: ["Rhyan"], diagnostic_log: false,
  }), 2));
  expect(screen.getByText(/Your changes are still pending/)).toBeTruthy();

  get.mockResolvedValue({
    ...fresh, revision: 4, config: { ...fresh.config, words: ["Rhyan", "Brynlee"], diagnostic_log: false },
  });
  await fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(save).toHaveBeenLastCalledWith(expect.objectContaining({
    words: ["rhyan", "Brynlee"], diagnostic_log: false,
  }), 4));
});

it("shows Retry when adding or removing a profile fails", async () => {
  const original = await api.get();
  const profile = original.config.providers[0];
  const fresh = { ...original, config: { ...original.config, onboarded: true, active_provider: profile.id } };
  const get = vi.spyOn(api, "get").mockResolvedValue(fresh);
  const add = vi.spyOn(api, "addProvider").mockRejectedValue("The settings file changed on disk.");
  const remove = vi.spyOn(api, "removeProvider").mockRejectedValue("The settings file changed on disk.");
  render(App);

  await fireEvent.click(await screen.findByRole("radio", { name: /Ollama/ }));
  expect((await screen.findByRole("alert")).textContent).toContain("Couldn’t add the AI.");
  expect(add).toHaveBeenCalledWith("ollama");
  await fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
  expect(get).toHaveBeenLastCalledWith(true);

  await fireEvent.click(screen.getByRole("button", { name: "Remove" }));
  expect((await screen.findByRole("alert")).textContent).toContain("Couldn’t remove the AI.");
  expect(remove).toHaveBeenCalledWith(profile.id);
  expect(screen.getByRole("button", { name: "Remove" })).toBeTruthy();
});

it("reloads a changed settings file before retrying a credential save", async () => {
  const original = await api.get();
  const profile = original.config.providers[0];
  const fresh = { ...original, recovery: null, config: { ...original.config, onboarded: true, active_provider: profile.id } };
  const get = vi.spyOn(api, "get").mockResolvedValue(fresh);
  const setKey = vi.spyOn(api, "setKey")
    .mockRejectedValueOnce("The settings file changed on disk.")
    .mockResolvedValueOnce(undefined);
  const activate = vi.spyOn(api, "activateProvider").mockResolvedValue({ ready: true, problem: null, models: [], code: null });
  render(App);

  async function enterAndSaveKey() {
    await fireEvent.input(await screen.findByLabelText("API key"), { target: { value: "fixture-key" } });
    await fireEvent.click(screen.getByRole("button", { name: "Save" }));
  }

  await enterAndSaveKey();
  expect((await screen.findByRole("alert")).textContent).toContain("Couldn’t save the API key.");
  expect(activate).not.toHaveBeenCalled();
  await fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
  expect(get).toHaveBeenLastCalledWith(true);
  expect(setKey).toHaveBeenCalledExactlyOnceWith(profile.id, "fixture-key");

  await enterAndSaveKey();
  await waitFor(() => expect(activate).toHaveBeenCalledExactlyOnceWith(profile.id));
  expect(setKey).toHaveBeenCalledTimes(2);
});

it("reloads a changed settings file before retrying Stop using", async () => {
  const original = await api.get();
  const profile = original.config.providers[0];
  let fresh: typeof original = {
    ...original, recovery: null, config: { ...original.config, onboarded: true, active_provider: profile.id },
  };
  const get = vi.spyOn(api, "get").mockImplementation(async () => fresh);
  const builtin = vi.spyOn(api, "useBuiltinProvider")
    .mockRejectedValueOnce("The settings file changed on disk.")
    .mockImplementationOnce(async () => {
      fresh = { ...fresh, config: { ...fresh.config, active_provider: null } };
    });
  render(App);

  await fireEvent.click(await screen.findByRole("button", { name: "Stop using" }));
  expect((await screen.findByRole("alert")).textContent).toContain("Couldn’t switch to the built-in AI.");
  await fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
  expect(get).toHaveBeenLastCalledWith(true);
  expect(builtin).toHaveBeenCalledTimes(1);

  await fireEvent.click(await screen.findByRole("button", { name: "Stop using" }));
  await waitFor(() => expect(screen.queryByRole("button", { name: "Stop using" })).toBeNull());
  expect(builtin).toHaveBeenCalledTimes(2);
});

async function openLicences() {
  render(App);
  await fireEvent.click(await screen.findByRole("button", { name: "About" }));
  await fireEvent.click(screen.getByRole("button", { name: "Third-party licences" }));
  await screen.findByRole("list");
}

it("opens each third-party package's source from its expanded row", async () => {
  const open = vi.spyOn(window, "open").mockImplementation(() => null);
  await openLicences();
  await fireEvent.click(screen.getByRole("button", { name: /^cssparser [\d.]+ MPL-2\.0$/ }));
  const source = screen.getByRole("button", { name: /^https:\/\/crates\.io\/crates\/cssparser\/[\d.]+$/ });
  await fireEvent.click(source);
  expect(open).toHaveBeenCalledWith(source.textContent, "_blank");

  await fireEvent.click(screen.getByRole("button", { name: /^esm-env [\d.]+ MIT$/ }));
  expect(screen.getByRole("button", { name: /^https:\/\/www\.npmjs\.com\/package\/esm-env\/v\/[\d.]+$/ })).toBeTruthy();
});

it("lists the Rust standard library", async () => {
  await openLicences();
  await fireEvent.click(screen.getByRole("button", { name: /^Rust standard library [\d.]+ MIT OR Apache-2\.0$/ }));
  expect(screen.getByRole("button", { name: /^https:\/\/github\.com\/rust-lang\/rust\/tree\/[\d.]+\/library$/ })).toBeTruthy();
});

it("lists the WebView2 loader with the shipped crate version", async () => {
  await openLicences();
  await fireEvent.click(screen.getByRole("button", {
    name: /^WebView2 loader \(Windows\) \(shipped with webview2-com-sys [\d.]+\) BSD-3-Clause$/,
  }));
  expect(screen.getByRole("button", { name: "https://www.nuget.org/packages/Microsoft.Web.WebView2" })).toBeTruthy();
});
