import type { Config, Saved, SettingsPayload } from "../lib/types";
import { mergeUnsaved, needsRepairBeforeMerge, saveUntilCurrent } from "./merge";

export class SettingsReadError extends Error {}

interface Storage {
  get(reread: boolean): Promise<SettingsPayload>;
  save(config: Config, revision: number): Promise<Saved>;
}

interface View {
  /** A detached copy of the current form, including edits made during I/O. */
  snapshot(): Config;
  loaded(payload: SettingsPayload, blocked: boolean, dictionaryPending: boolean): void;
  saved(result: Saved, current: boolean): void;
}

/** One queue per window. Only Rust can accept a revision and advance it. */
export function settingsTransaction(api: Storage, view: View) {
  let dictionaryDraft: { base: string[]; edited: string[] } | null = null;
  let writable = false;
  /** The config as Settings last loaded or saved it: what the user's unsaved changes are measured from. */
  let base: Config | null = null;
  /** The revision `base` was saved at: a save based on an older one is refused. */
  let revision = 0;
  /** Changes made here, and how many of them a finished save has reached. */
  let edits = 0;
  let savedEdits = 0;
  /** Apply save and reload responses in order so a late response can't replace a newer base. */
  let pending: Promise<unknown> = Promise.resolve();

  function enqueue<T>(operation: () => Promise<T>): Promise<T> {
    const done = pending.then(operation);
    pending = done.catch(() => {});
    return done;
  }

  async function load(reread = false) {
    const fresh = await api.get(reread).catch((error) => {
      throw new SettingsReadError(error instanceof Error ? error.message : String(error), { cause: error });
    });
    const latest = structuredClone(fresh.config);
    writable = fresh.recovery?.writable !== false;
    // Changes waiting to be saved, or still being saved, survive a reload.
    if (base && edits !== savedEdits) {
      const unsaved = view.snapshot();
      if (fresh.recovery?.writable && fresh.recovery.issues.includes("words")
        && JSON.stringify(base.words) !== JSON.stringify(unsaved.words)) {
        dictionaryDraft = { base: base.words, edited: unsaved.words };
        unsaved.words = base.words;
        if (JSON.stringify(unsaved) === JSON.stringify(base)) savedEdits = edits;
      }
      if (needsRepairBeforeMerge(base, unsaved, fresh)) {
        writable = false;
        view.loaded(fresh, true, dictionaryDraft !== null);
        return;
      }
      fresh.config = mergeUnsaved(base, unsaved, fresh.config);
    }
    if (dictionaryDraft && fresh.recovery?.writable !== false && !fresh.recovery?.issues.includes("words")) {
      fresh.config.words = mergeUnsaved(
        { words: dictionaryDraft.base },
        { words: dictionaryDraft.edited },
        { words: fresh.config.words },
      ).words;
      dictionaryDraft = null;
      edits++;
    }
    base = latest;
    revision = fresh.revision;
    view.loaded(fresh, false, dictionaryDraft !== null);
  }

  async function attempt(): Promise<boolean> {
    if (!base || edits === savedEdits) return true;
    if (!writable) return false;
    const reached = edits;
    const snapshot = view.snapshot();
    const result = await api.save(snapshot, revision);
    if (result.revision === null) return false;
    revision = result.revision;
    writable = result.recovery?.writable !== false;
    base = snapshot;
    savedEdits = reached;
    view.saved(result, edits === reached && !dictionaryDraft);
    return true;
  }

  return {
    changed() { edits++; },
    reload: () => enqueue(() => load()),
    // Retry must reread the repaired file and save before a queued focus event can run.
    save: (reread = false) => enqueue(async () => {
      if (reread) await load(true);
      return saveUntilCurrent(attempt, load);
    }),
  };
}
