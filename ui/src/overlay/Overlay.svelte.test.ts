import "../lib/tests/animation";
import { act, fireEvent, render, screen } from "@testing-library/svelte";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { DiffView, EngineEvent, SessionPayload } from "../lib/types";
import { ipc } from "./ipc";
import Overlay from "./Overlay.svelte";
import { setPlatform } from "../lib/platform";

type Handlers = Parameters<typeof ipc.listen>[0];

// The panel talks to the app only through `ipc`; the test stands in for the app.
const app = vi.hoisted(() => ({ handlers: null as Handlers | null }));
vi.mock("./ipc", () => ({
  ipc: {
    runPreset: vi.fn(),
    apply: vi.fn(async () => undefined),
    checkProtectedTokens: vi.fn(async () => [] as string[]),
    dismiss: vi.fn(),
    copy: vi.fn(async () => true),
    resize: vi.fn(),
    focus: vi.fn(),
    typing: vi.fn(async () => undefined),
    openSettings: vi.fn(),
    addWord: vi.fn(async () => true),
    hideTips: vi.fn(async () => undefined),
    listen: (handlers: Handlers) => {
      app.handlers = handlers;
      return () => (app.handlers = null);
    },
  },
}));

// jsdom has no ResizeObserver; the panel uses one only to report its height.
globalThis.ResizeObserver ??= class {
  observe() {}
  unobserve() {}
  disconnect() {}
};

const session: SessionPayload = {
  id: 7,
  text: "Rhyan met brynlee at QuillPoint.",
  appName: "Mail",
  canApply: true,
  auto: false,
  presetId: "proofread",
  presets: [
    { id: "proofread", name: "Proofread" },
    { id: "shorter", name: "Shorter" },
  ],
  showTiming: false,
  alwaysShowTips: false,
  reviewShortcut: "Command+E Command+E",
  provider: "claude-haiku-5-5",
};
const fixes: DiffView = {
  segments: [
    { type: "equal", text: "Rhyan met " },
    { type: "change", id: 0, old: "brynlee", new: "Brynlee", kind: "capitalization", oldStart: 10 },
    { type: "equal", text: " at QuillPoint." },
  ],
  pending: "",
  changeCount: 1,
};
const done = (view: DiffView): Extract<EngineEvent, { type: "done" }> => ({
  type: "done",
  view,
  text: "",
  source: "claude-haiku-5-5",
  firstTokenMs: 300,
  totalMs: 600,
  changedTokens: [],
  gradeBefore: null,
  gradeAfter: null,
  backupFor: null,
  kept: [],
  keptTerms: [],
  learnable: [],
});

async function openReview(next = session) {
  render(Overlay);
  await act();
  await act(() => app.handlers!.session(next));
}
const engine = (presetId: string, run: number, event: EngineEvent) => act(() => app.handlers!.engine(session.id, presetId, run, event, false));
const replaceKey = () => screen.queryByRole("button", { name: /^Replace/ });
const spinner = () => screen.queryByRole("img", { name: "Working" });

describe("the review panel", () => {
  beforeEach(() => vi.clearAllMocks());

  /** Whether the card is seen: it is laid out but transparent until its window fits it. */
  const seen = () => getComputedStyle(document.querySelector(".card")!).opacity !== "0";

  it("shows the card only once the window fits it", async () => {
    let fitted!: () => void;
    vi.mocked(ipc.resize).mockReturnValueOnce(new Promise((resolve) => (fitted = () => resolve(undefined))));
    await openReview();
    await vi.waitFor(() => expect(ipc.resize).toHaveBeenCalled());
    expect(seen()).toBe(false);
    await act(() => fitted());
    expect(seen()).toBe(true);
  });

  it("shows the card anyway when the window can't be fitted or never answers", async () => {
    vi.mocked(ipc.resize).mockRejectedValueOnce(new Error());
    await openReview();
    await vi.waitFor(() => expect(seen()).toBe(true));

    vi.mocked(ipc.resize).mockReturnValueOnce(new Promise(() => {}));
    await act(() => app.handlers!.session({ ...session, id: 8 }));
    expect(seen()).toBe(false);
    await vi.waitFor(() => expect(seen()).toBe(true));
  });

  it("keeps a newer card hidden when an earlier one's window is ready", async () => {
    let first!: () => void;
    vi.mocked(ipc.resize)
      .mockReturnValueOnce(new Promise((resolve) => (first = () => resolve(undefined))))
      .mockReturnValueOnce(new Promise(() => {}));
    await openReview();
    await vi.waitFor(() => expect(ipc.resize).toHaveBeenCalledTimes(1));
    await act(() => app.handlers!.session({ ...session, id: 8 }));
    await act(() => first());
    expect(seen()).toBe(false);
  });

  it("shows a spinner, and no replace button to press, while the engine is answering", async () => {
    await openReview();
    await engine("proofread", 0, { type: "partial", view: fixes, firstTokenMs: 300, source: "claude-haiku-5-5" });
    expect(spinner()).not.toBeNull();
    expect(screen.getByText("Checking…")).toBeTruthy();
    expect(replaceKey()).toBeNull();

    await engine("proofread", 0, done(fixes));
    expect(spinner()).toBeNull();
    expect(replaceKey()).not.toBeNull();
    expect(screen.getByText("1 change")).toBeTruthy();
  });

  it("keeps the status and the replace button above the text, and the styles below it, in every state", async () => {
    const order = () => [...document.querySelectorAll(".card > header, .card > .body, .card > footer")].map((e) => e.localName);
    await openReview();
    expect(order()).toEqual(["header", "div", "footer"]);
    expect(document.querySelector("header")!.contains(spinner())).toBe(true);
    await engine("proofread", 0, done(fixes));
    await fireEvent.keyDown(window, { key: "Tab" });
    expect(order()).toEqual(["header", "div", "footer"]);
    expect(document.querySelector("header")!.contains(replaceKey())).toBe(true);
    expect(screen.getByText("1 of 1")).toBeTruthy();
    expect(screen.getByRole("navigation", { name: "Styles" })).toBeTruthy();
  });

  it("keeps a change rejected while the answer was arriving rejected once it's in", async () => {
    const partly: DiffView = { ...fixes, pending: " at QuillPoint." };
    await openReview();
    await engine("proofread", 0, { type: "partial", view: partly, firstTokenMs: 300, source: "claude-haiku-5-5" });
    await fireEvent.click(screen.getByRole("button", { name: /Brynlee/ }));
    // The finished answer numbers its changes afresh: the same change is now the second.
    // A retry starts again with a preview that hasn't reached it yet.
    await engine("proofread", 0, { type: "partial", view: { segments: [], pending: session.text, changeCount: 0 }, firstTokenMs: 300, source: "claude-haiku-5-5" });
    const whole: DiffView = {
      segments: [
        { type: "change", id: 0, old: "Rhyan", new: "Rhyan,", kind: "punctuation", oldStart: 0 },
        { type: "equal", text: " met " },
        { type: "change", id: 1, old: "brynlee", new: "Brynlee", kind: "capitalization", oldStart: 10 },
        { type: "equal", text: " at QuillPoint." },
      ],
      pending: "",
      changeCount: 2,
    };
    // Nothing can be replaced until the text as chosen has been checked for protected words.
    let checked!: (changed: string[]) => void;
    vi.mocked(ipc.checkProtectedTokens).mockReturnValueOnce(new Promise((resolve) => (checked = resolve)));
    await engine("proofread", 0, done(whole));
    expect(replaceKey()).toBeNull();
    await fireEvent.keyDown(window, { key: "Enter" });
    expect(ipc.apply).not.toHaveBeenCalled();
    checked([]);
    await vi.waitFor(() => expect(replaceKey()).not.toBeNull());
    await fireEvent.click(replaceKey()!);
    expect(vi.mocked(ipc.apply).mock.calls[0]).toEqual([7, "Rhyan, met brynlee at QuillPoint.", false]);
  });

  it("shows a refusal without offering to apply or copy the selection", async () => {
    await openReview();
    const message = "This text has what looks like a GitHub token, so SuperEditr didn’t check it or send it anywhere.";
    await act(() => app.handlers!.status({ id: 8, kind: "notice", message }));
    expect(screen.getByText(message)).toBeTruthy();
    expect(screen.queryByText(session.text)).toBeNull();
    expect(replaceKey()).toBeNull();
    expect(screen.queryByRole("button", { name: /copy/i })).toBeNull();
  });

  it("reports a failed copy and lets the author copy the same fix again", async () => {
    await openReview({ ...session, canApply: false });
    await engine("proofread", 0, done(fixes));
    const button = screen.getByRole("button", { name: /^Copy/ });
    vi.mocked(ipc.copy).mockResolvedValueOnce(false);
    await fireEvent.click(button);
    expect(screen.getByRole("alert").textContent).toContain("Couldn’t copy");
    expect(screen.queryByText("Copied")).toBeNull();
    await fireEvent.click(button);
    expect(vi.mocked(ipc.copy).mock.calls).toEqual(Array(2).fill(["Rhyan met Brynlee at QuillPoint."]));
    expect(screen.getByText("Copied")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("does not say Copied for text changed while the clipboard was busy", async () => {
    await openReview({ ...session, canApply: false });
    await engine("proofread", 0, done(fixes));
    let finish!: (ok: boolean) => void;
    vi.mocked(ipc.copy).mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    await fireEvent.click(screen.getByRole("button", { name: /^Copy/ }));
    await fireEvent.click(screen.getByTitle(/click to keep original/));
    await act(() => finish(true));
    expect(screen.queryByText("Copied")).toBeNull();
  });

  it("waits for the pending copy and leaves a newer notice open when it finishes", async () => {
    await openReview();
    const show = (id: number) => act(() => app.handlers!.status({ id, kind: "notice", message: "Copy the suggestion.", copy: "Brynlee" }));
    await show(8);
    let finish!: (ok: boolean) => void;
    vi.mocked(ipc.copy).mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    const button = screen.getByRole("button", { name: "Copy suggestion" });
    await fireEvent.click(button);
    await fireEvent.click(button);
    expect(ipc.copy).toHaveBeenCalledOnce();
    await show(9);
    await act(() => finish(true));
    expect(ipc.dismiss).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Copy suggestion" })).toBeTruthy();
  });

  it("keeps a notice and its suggestion until copying succeeds", async () => {
    await openReview();
    await act(() => app.handlers!.status({ id: 8, kind: "notice", message: "Copy the suggestion.", copy: "Brynlee" }));
    const button = screen.getByRole("button", { name: "Copy suggestion" });
    vi.mocked(ipc.copy).mockRejectedValueOnce(new Error());
    await fireEvent.click(button);
    expect(screen.getByRole("alert").textContent).toContain("Couldn’t copy");
    expect(ipc.dismiss).not.toHaveBeenCalled();
    await fireEvent.click(button);
    expect(vi.mocked(ipc.copy).mock.calls).toEqual([["Brynlee"], ["Brynlee"]]);
    expect(ipc.dismiss).toHaveBeenCalledOnce();
  });

  it.each([true, false])("keeps late dictionary feedback out of the next session (saved %s)", async (saved) => {
    await openReview();
    const offer = { ...done(fixes), kept: [0], learnable: ["brynlee"] };
    await engine("proofread", 0, offer);
    let finish!: () => void;
    vi.mocked(ipc.addWord).mockReturnValueOnce(new Promise<boolean>((resolve, reject) => {
      finish = () => saved ? resolve(true) : reject(new Error());
    }));
    await fireEvent.click(screen.getByRole("button", { name: /Always keep/ }));
    expect(ipc.addWord).toHaveBeenCalledWith("brynlee");
    await act(() => app.handlers!.session({ ...session, id: 8 }));
    await act(() => app.handlers!.engine(8, "proofread", 0, offer, false));
    await act(() => finish());
    expect(screen.getByRole("button", { name: /Always keep/ })).toBeTruthy();
    expect(screen.queryByText(/Added “brynlee”|Couldn’t save “brynlee”/)).toBeNull();
  });

  it("offers no replace key when there is nothing to fix", async () => {
    await openReview();
    await engine("proofread", 0, done({ segments: [{ type: "equal", text: session.text }], pending: "", changeCount: 0 }));
    expect(screen.getByText("No changes")).toBeTruthy();
    expect(replaceKey()).toBeNull();
  });

  it("ignores a late answer from a run another style replaced", async () => {
    await openReview();
    await fireEvent.keyDown(window, { key: "2" });
    expect(ipc.runPreset).toHaveBeenCalledWith(session.id, 1, { presetId: "shorter", steer: null, fresh: false });
    await engine("proofread", 0, done(fixes));
    expect(replaceKey()).toBeNull();
    expect(spinner()).not.toBeNull();
    await engine("shorter", 1, done(fixes));
    expect(replaceKey()).not.toBeNull();
  });

  it("shows the digits only once the panel has the keys", async () => {
    setPlatform("macos");
    await openReview({ ...session, auto: true });
    const shorter = screen.getByRole("button", { name: /^Shorter/ });
    expect(shorter.title).toBe("Shorter");
    expect(getComputedStyle(shorter.querySelector(".num")!).visibility).toBe("hidden");

    await fireEvent.click(screen.getByRole("button", { name: /^Enable shortcuts\s⌘E E$/ }));
    expect(ipc.focus).toHaveBeenCalledOnce();
    expect(shorter.title).toBe("Shorter (2)");
    expect(getComputedStyle(shorter.querySelector(".num")!).visibility).toBe("visible");
    expect(screen.queryByRole("button", { name: /^Enable shortcuts/ })).toBeNull();
  });

  it("shows the digits when the review shortcut gives an automatic panel the keys", async () => {
    await openReview({ ...session, auto: true });
    await act(() => app.handlers!.focus!());
    expect(screen.getByRole("button", { name: /^Shorter/ }).title).toBe("Shorter (2)");
  });

  it.each(["", "Control+Shift+VkBA"])("offers the keys without naming a shortcut it can't label (%s)", async (reviewShortcut) => {
    await openReview({ ...session, auto: true, reviewShortcut });
    expect(screen.getByRole("button", { name: "Enable shortcuts" })).toBeTruthy();
  });

  it("asks the app to close the review on esc", async () => {
    await openReview();
    await fireEvent.keyDown(window, { key: "Escape" });
    expect(ipc.dismiss).toHaveBeenCalledWith(session.id);
    expect(screen.queryByRole("navigation", { name: "Styles" })).toBeNull();
  });

  it("replaces with the fix the author kept on return", async () => {
    await openReview();
    await engine("proofread", 0, done(fixes));
    await fireEvent.keyDown(window, { key: "Enter" });
    expect(ipc.apply).toHaveBeenCalledWith(session.id, "Rhyan met Brynlee at QuillPoint.", false);
  });

  it("updates the protected value warning for the author's current choices", async () => {
    const original = "Send 12 notes.";
    const view: DiffView = {
      segments: [
        { type: "equal", text: "Send " },
        { type: "change", id: 0, old: "12", new: "120", kind: "style", oldStart: 5 },
        { type: "equal", text: " notes." },
      ],
      pending: "",
      changeCount: 1,
    };
    await openReview({ ...session, text: original });
    await engine("proofread", 0, { ...done(view), changedTokens: ["12", "120"] });
    expect(screen.getByText(/this version changes 12, 120/)).toBeTruthy();

    await fireEvent.keyDown(window, { key: "ArrowRight" });
    await fireEvent.keyDown(window, { key: " " });
    expect(ipc.checkProtectedTokens).toHaveBeenLastCalledWith(session.id, original);
    expect(screen.queryByText(/this version changes/)).toBeNull();

    vi.mocked(ipc.checkProtectedTokens).mockResolvedValueOnce(["12", "120"]);
    await fireEvent.keyDown(window, { key: " " });
    expect(ipc.checkProtectedTokens).toHaveBeenLastCalledWith(session.id, "Send 120 notes.");
    expect(screen.getByText(/this version changes 12, 120/)).toBeTruthy();
    expect(replaceKey()).not.toBeNull();
  });

  it("replaces and copies nothing until the text as chosen has been checked", async () => {
    await openReview();
    await engine("proofread", 0, done(fixes));
    await fireEvent.keyDown(window, { key: "ArrowRight" });

    let checked!: (changed: string[]) => void;
    vi.mocked(ipc.checkProtectedTokens).mockReturnValueOnce(new Promise((resolve) => (checked = resolve)));
    await fireEvent.keyDown(window, { key: " " });
    await fireEvent.keyDown(window, { key: "Enter" });
    await fireEvent.keyDown(window, { key: "c", metaKey: true });
    expect(ipc.apply).not.toHaveBeenCalled();
    expect(ipc.copy).not.toHaveBeenCalled();
    checked([]);
    await vi.waitFor(() => expect(replaceKey()).not.toBeNull());

    // A check that fails leaves the text unusable and says what to do.
    vi.mocked(ipc.checkProtectedTokens).mockRejectedValueOnce(new Error("no answer"));
    await fireEvent.keyDown(window, { key: " " });
    await vi.waitFor(() => expect(screen.getByText(/Press R to try again/)).toBeTruthy());
    await fireEvent.keyDown(window, { key: "Enter" });
    expect(ipc.apply).not.toHaveBeenCalled();
  });
});
