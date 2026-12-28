// Browser-only preview with canned data, used for design work outside the native app.
import type { DiffView, EngineEvent, SessionPayload, StatusPayload } from "../lib/types";

const text = "Their going to love this, it work good and its really fast. Lets ship it tommorow.";
const local: DiffView = {
  segments: [
    { type: "change", id: 0, old: "Their", new: "They're", kind: "grammar", oldStart: 0, note: "Did you mean the contraction “they're”?" },
    { type: "equal", text: " going to love this, it work good and its really fast. Lets ship it " },
    { type: "change", id: 1, old: "tommorow", new: "tomorrow", kind: "spelling", oldStart: 72, note: "Possible spelling mistake." },
    { type: "equal", text: "." },
  ],
  pending: "",
  changeCount: 2,
};
const done: DiffView = {
  segments: [
    { type: "change", id: 0, old: "Their", new: "They're", kind: "grammar", oldStart: 0 },
    { type: "equal", text: " going to love this" },
    { type: "change", id: 1, old: ", it work good", new: ". It works well,", kind: "style", oldStart: 18 },
    { type: "equal", text: " and " },
    { type: "change", id: 2, old: "its", new: "it's", kind: "punctuation", oldStart: 37 },
    { type: "equal", text: " really fast. " },
    { type: "change", id: 3, old: "Lets", new: "Let's", kind: "punctuation", oldStart: 55 },
    { type: "equal", text: " ship it " },
    { type: "change", id: 4, old: "tommorow", new: "tomorrow", kind: "spelling", oldStart: 69 },
    { type: "equal", text: "." },
  ],
  pending: "",
  changeCount: 5,
};

type Handlers = {
  session: (payload: SessionPayload) => void;
  engine: (id: number, presetId: string, run: number, event: EngineEvent, remembered: boolean) => void;
  status: (payload: StatusPayload) => void;
  anyway?: (id: number) => void;
};

let handlers: Handlers | null = null;

const finished: EngineEvent = { type: "done", view: done, text: "", source: "claude-haiku-5-5", firstTokenMs: 290, totalMs: 520, changedTokens: [], gradeBefore: null, gradeAfter: null, backupFor: null, kept: [], keptTerms: [], learnable: [] };
/** Styles already answered, shown again on switching back, as the app does. */
const answered = new Set<string>();

function play(presetId: string, run: number, keep = true) {
  const h = handlers;
  if (!h) return;
  setTimeout(() => h.engine(1, presetId, run, { type: "local", view: local, ms: 4 }, false), 30);
  setTimeout(() => h.engine(1, presetId, run, { type: "partial", view: { ...done, segments: done.segments.slice(0, 4), pending: " really fast. Lets ship it tommorow." }, firstTokenMs: 290, source: "claude-haiku-5-5" }, false), 350);
  setTimeout(() => {
    h.engine(1, presetId, run, finished, false);
    if (keep) answered.add(presetId);
  }, 650);
}

export const demo = {
  invoke(cmd: string, args?: Record<string, unknown>) {
    if (cmd === "run_preset") {
      const presetId = String(args?.presetId);
      const run = Number(args?.run);
      if (!args?.fresh && !args?.steer && answered.has(presetId)) setTimeout(() => handlers?.engine(1, presetId, run, finished, true), 0);
      else play(presetId, run, !args?.steer);
    }
    if (cmd === "copy_text") return navigator.clipboard?.writeText(String(args?.text)).then(() => true);
    if (cmd === "add_word") return true;
    // No choice of the canned changes alters a number or a link.
    if (cmd === "check_protected_tokens") return [];
    // ?anyway previews the panel after a replacement that couldn't put the clipboard aside.
    if (cmd === "apply_text" && !args?.anyway && new URLSearchParams(location.search).has("anyway")) {
      setTimeout(() => handlers?.anyway?.(1), 300);
    }
    return undefined;
  },
  listen(h: Handlers) {
    handlers = h;
    const notice = new URLSearchParams(location.search).get("notice");
    setTimeout(() => {
      if (notice) {
        h.status({ id: 1, kind: "notice", message: notice });
        return;
      }
      h.session({
        id: 1,
        text,
        appName: "Mail",
        canApply: true,
        auto: new URLSearchParams(location.search).has("auto"),
        presetId: "proofread",
        presets: ["Proofread", "Polish", "Shorter", "Friendlier", "Professional", "Simplify", "To English"].map((name, i) => ({
          id: ["proofread", "polish", "shorter", "friendly", "professional", "simplify", "english"][i],
          name,
        })),
        showTiming: true,
        alwaysShowTips: new URLSearchParams(location.search).has("tips"),
        reviewShortcut: new URLSearchParams(location.search).get("shortcut") ?? "Command+E Command+E",
        provider: "claude-haiku-5-5",
      });
      play("proofread", 0);
    }, 50);
    return () => (handlers = null);
  },
};
