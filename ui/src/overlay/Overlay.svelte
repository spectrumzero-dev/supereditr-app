<script lang="ts">
  import { onMount, tick } from "svelte";
  import { slide } from "svelte/transition";
  import DiffText from "../lib/DiffText.svelte";
  import { applyView, changes } from "../lib/diff";
  import type { EngineEvent, SessionPayload, StatusPayload } from "../lib/types";
  import { ipc } from "./ipc";
  import { keyAction, viewOf, type KeyPress } from "./panel";
  import { carryRejected, emptyReview, isCurrentRun, notReplacing, offerAnyway, reduce, runRequest, sameChange, startReplacing, type Replacing, type Review } from "./review";
  import { closeTips, countTip } from "./tips";
  import { keySymbols } from "../lib/accelerator";
  import { words } from "../lib/platform";

  /** The longest a card that has just opened waits for its window, in ms. */
  const LONGEST_PLACING = 150;

  let session = $state<SessionPayload | null>(null);
  let presetId = $state("proofread");
  /** The run of this session the panel shows: 0 for the one the session starts with, then one more
   *  for each style run the panel asks for. Other runs' engine events are dropped. */
  let run = 0;
  let protectedCheck = 0;
  let review = $state<Review>(emptyReview());
  let notice = $state("");
  /** A suggestion the notice offers to copy: one that may or may not have gone into the app. */
  let noticeCopy = $state<string | null>(null);
  let copyError = $state("");
  let copyAttempt = 0;
  let copying = $state(false);

  function resetCopy() {
    copyAttempt++;
    copyError = "";
    if (flash === "Copied") flash = "";
  }

  let rejected = $state(new Set<number>());
  /** The changes the author turned down in this run. One can be missing from a result that is still
   *  arriving and come back in a later one, so they're kept apart from the result shown. */
  let turnedDown: ReturnType<typeof changes> = [];
  let focusedId = $state<number | null>(null);
  /** The panel takes the review keys: a review the user opened, or "Enable shortcuts". */
  let keyboard = $state(true);
  let steer = $state("");
  let steering = $state(false);
  /** A brief confirmation ("Copied"), shown in a row that slides out below the styles. */
  let flash = $state("");
  let flashTimer: ReturnType<typeof setTimeout> | undefined;
  /** Words added to the word list from this panel, so the offer doesn't repeat. */
  let added = $state(new Set<string>());
  /** A replacement in flight, and whether the next one goes ahead without the clipboard put aside. */
  let replacing = $state<Replacing<SessionPayload>>(notReplacing());
  let card: HTMLElement | undefined = $state();
  let steerInput: HTMLInputElement | undefined = $state();
  let styles: HTMLElement | undefined = $state();

  // Styles that don't fit beside the keys are out of sight; the current one never is.
  $effect(() => {
    void presetId;
    styles?.querySelector(".active")?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  });

  /** Key tips for the first few reviews, until the keys are familiar or the author closes them. */
  let showTips = $state(false);

  const view = $derived(review.view);
  const phase = $derived(review.phase);
  const result = $derived(view ? applyView(view, rejected) : session?.text ?? "");
  const panel = $derived(
    viewOf({
      review,
      canApply: session?.canApply ?? false,
      showTiming: session?.showTiming ?? false,
      presets: session?.presets ?? [],
      presetId,
      rejected,
      focusedId,
      added,
      keyboard,
      showTips,
      anyway: replacing.anyway,
    }),
  );
  const list = $derived(panel.changes);
  /** The shortcut that gives the panel the keys, as it reads. Left out for a key saved by its Windows
   *  virtual key, whose label on this layout only Settings knows. */
  const enableKeys = $derived(/\bVk[0-9A-F]{2}\b/.test(session?.reviewShortcut ?? "") ? "" : keySymbols(session?.reviewShortcut ?? ""));

  function hideTips() {
    showTips = false;
    closeTips();
    // Also turns "always show" off; if that can't be saved, the tips return with the next review.
    ipc.hideTips().catch(() => {});
    showFlash("The keys are listed in Settings → Shortcuts", 4000);
  }

  function reset(next: SessionPayload) {
    resetCopy();
    session = next;
    presetId = next.presetId;
    run = 0;
    review = emptyReview();
    notice = "";
    noticeCopy = null;
    rejected = new Set();
    turnedDown = [];
    focusedId = null;
    keyboard = !next.auto;
    showTips = keyboard && countTip(next.alwaysShowTips);
    steer = "";
    steering = false;
    clearTimeout(flashTimer);
    flash = "";
    added = new Set();
    replacing = notReplacing();
  }

  function onEngine(id: number, eventPreset: string, eventRun: number, event: EngineEvent, fromEarlier = false) {
    const current = session ? { id: session.id, presetId, run } : null;
    if (!isCurrentRun(current, { id, presetId: eventPreset, run: eventRun })) return;
    const before = review.view;
    review = reduce(review, event, fromEarlier);
    if (review.view === before) return;
    // What the author turned down while the answer was still arriving stays turned down.
    const carried = carryRejected(turnedDown, review.view);
    // Changes that would drop the author's own terms start out rejected (␣ accepts one).
    rejected = event.type === "done" ? new Set([...event.kept, ...carried]) : carried;
    // The result's protected tokens were checked without those.
    if (carried.size) checkProtected();
  }

  /** Shows a style's result: the one this selection already has, or the AI's. `fresh` (R) asks the AI again. */
  function runPreset(id: string, instruction?: string, fresh = false) {
    if (!session) return;
    presetId = id;
    // Numbered before asking, so the replaced run's late events are dropped from here on.
    run += 1;
    resetCopy();
    review = emptyReview();
    rejected = new Set();
    turnedDown = [];
    focusedId = null;
    ipc.runPreset(session.id, run, runRequest(id, instruction, fresh));
  }

  function cycle(step: number) {
    if (list.length === 0) return;
    const index = list.findIndex((c) => c.id === focusedId);
    const next = index === -1 ? (step > 0 ? 0 : list.length - 1) : (index + step + list.length) % list.length;
    focusedId = list[next].id;
  }

  function toggle(id: number) {
    resetCopy();
    const next = new Set(rejected);
    const accepting = next.has(id);
    accepting ? next.delete(id) : next.add(id);
    rejected = next;
    const change = changes(view).find((c) => c.id === id);
    if (change) turnedDown = [...turnedDown.filter((t) => !sameChange(t, change)), ...(accepting ? [] : [change])];
    checkProtected();
  }

  /** Asks again which protected tokens the text as now chosen would change. The text can't be
   *  replaced or copied until the answer for it is in. */
  function checkProtected() {
    if (!session || !view || !review.complete) return;
    const sessionId = session.id;
    const checkedRun = run;
    const check = ++protectedCheck;
    review = { ...review, checking: true };
    ipc.checkProtectedTokens(sessionId, applyView(view, rejected)).catch(() => null).then((changedTokens) => {
      if (session?.id !== sessionId || run !== checkedRun || check !== protectedCheck) return;
      if (changedTokens) review = { ...review, checking: false, changedTokens };
      else showFlash("Couldn’t check the text for changed numbers and links. Press R to try again.", 4000);
    });
  }

  async function apply() {
    // Only a finished result can be applied: never a revision that is still streaming or failed.
    if (!session || !panel.usable) return;
    // ↩ and ⌥↩ mean the same in every app: they replace. Copying is what ⌘C is for. Only a replacement
    // that fails leaves the fix on the clipboard, so it isn't lost, and the backend says so.
    if (!session.canApply) {
      showFlash(`Nothing replaced. Press ${words().copyKey} to copy the fix.`, 2500);
      return;
    }
    const text = result;
    const id = session.id;
    resetCopy();
    const started = startReplacing(replacing, session);
    replacing = started.state;
    session = null;
    try {
      await ipc.apply(id, text, started.anyway);
    } catch {
      /* the backend shows the reason, or brings the review back to replace anyway */
    }
  }

  /** The clipboard couldn't be put aside for review `id`: it comes back, and the apply key again replaces anyway. */
  function onAnyway(id: number) {
    const offer = offerAnyway(replacing, id);
    if (!offer) return;
    replacing = offer.state;
    session = offer.session;
    keyboard = true;
    open();
  }

  async function alwaysKeep(word: string) {
    if (!session) return;
    const id = session.id;
    try {
      const isNew = await ipc.addWord(word);
      if (session?.id !== id) return;
      added = new Set([...added, word]);
      showFlash(isNew === false ? `“${word}” is already in your dictionary` : `Added “${word}” to your dictionary`);
    } catch {
      if (session?.id !== id) return;
      // The offer stays, so the author can try again.
      showFlash(`Couldn’t save “${word}”. Try again.`);
    }
  }

  function showFlash(message: string, ms = 2000) {
    clearTimeout(flashTimer);
    flash = message;
    flashTimer = setTimeout(() => (flash = ""), ms);
  }

  async function copy() {
    if (!panel.usable) return;
    if (await copyText(result)) showFlash("Copied", 1200);
  }

  async function copyNotice() {
    if (noticeCopy !== null && await copyText(noticeCopy)) close();
  }

  async function copyText(text: string) {
    if (copying) return false;
    copying = true;
    const attempt = ++copyAttempt;
    clearTimeout(flashTimer);
    flash = "";
    const copied = await ipc.copy(text).catch(() => false);
    copying = false;
    if (attempt !== copyAttempt) return false;
    copyError = copied ? "" : "Couldn’t copy to the clipboard. Try again.";
    return copied;
  }

  function close() {
    resetCopy();
    ipc.dismiss(session?.id ?? null);
    session = null;
    notice = "";
    noticeCopy = null;
  }

  function useKeyboard() {
    keyboard = true;
    ipc.focus();
  }

  function startSteering() {
    steering = true;
    // The panel takes keyboard focus only for typing the instruction.
    ipc.typing(true).then(tick).then(() => steerInput?.focus());
  }

  function stopSteering() {
    steering = false;
    steerInput?.blur();
    ipc.typing(false);
  }

  /** A key typed into the panel, or one the keyboard tap took from the app (`forwarded`). */
  function onKeydown(e: KeyPress & Pick<KeyboardEvent, "preventDefault">, forwarded = false) {
    const outcome = keyAction(
      { notice: !!notice && !session, review: !!session, steering, presets: session?.presets ?? [], focusedId, keepOffer: panel.keepOffer },
      e,
      forwarded,
    );
    if (!outcome) return;
    if (outcome.preventDefault) e.preventDefault();
    const action = outcome.action;
    if (!action) return;
    switch (action.type) {
      case "close":
        close();
        break;
      case "cancelSteering":
        steer = "";
        stopSteering();
        break;
      case "submitSteering":
        stopSteering();
        runPreset(presetId, steer);
        break;
      case "typeSteering":
        steer = action.key === "Backspace" ? steer.slice(0, -1) : steer + action.key;
        break;
      case "runPreset":
        runPreset(action.presetId);
        break;
      case "apply":
        apply();
        break;
      case "cycle":
        cycle(action.step);
        break;
      case "toggle":
        toggle(action.id);
        break;
      case "startSteering":
        startSteering();
        break;
      case "copy":
        copy();
        break;
      case "retry":
        runPreset(presetId, undefined, true);
        break;
      case "keep":
        alwaysKeep(action.word);
        break;
      case "openSettings":
        ipc.openSettings();
        break;
    }
  }

  // The window is reset to a starting height for every review or notice, but ResizeObserver only
  // reports changes: a repeat review the same height as the last would stay cut off. Report the
  // height once the new content has rendered, after the reset has been applied.
  async function reportHeight() {
    await tick();
    await new Promise(requestAnimationFrame);
    if (card) await ipc.resize(Math.ceil(card.getBoundingClientRect().height) + 54);
  }

  /** The window is still at its starting height and place, so the card isn't shown yet: it would be
   *  cut off, or jump once the window fits it. */
  let placing = $state(false);
  let openings = 0;

  /** Shows a review or notice that has just opened, once the window has been sized and placed for it. */
  function open() {
    const opening = ++openings;
    placing = true;
    const show = () => {
      if (opening === openings) placing = false;
    };
    reportHeight().then(show, show);
    // The card must never stay hidden because the window took too long to answer.
    setTimeout(show, LONGEST_PLACING);
  }

  onMount(() => {
    const unlisten = ipc.listen({
      session: (payload) => {
        reset(payload);
        open();
      },
      engine: (id, preset, eventRun, event, fromEarlier) => onEngine(id, preset, eventRun, event, fromEarlier),
      status: (payload: StatusPayload) => {
        resetCopy();
        session = null;
        notice = payload.message;
        noticeCopy = payload.copy ?? null;
        open();
      },
      focus: () => (keyboard = true),
      command: (command) => {
        if (command === "apply") apply();
      },
      key: (key) => onKeydown({ ...key, preventDefault: () => {} }, true),
      anyway: onAnyway,
    });
    const observer = new ResizeObserver(reportHeight);
    if (card) observer.observe(card);
    return () => {
      unlisten();
      observer.disconnect();
    };
  });
</script>

<svelte:window onkeydown={onKeydown} />

<main>
  <section class={["card", { hidden: !session && !notice, placing }]} bind:this={card} aria-live="polite">
    {#if notice && !session}
      <div class="notice">
        <div class="notice-icon" aria-hidden="true">!</div>
        <p>{notice}</p>
        <div class="notice-actions">
          {#if noticeCopy !== null}
            <button class="ghost" onclick={copyNotice} disabled={copying}>Copy suggestion</button>
          {:else}
            <button class="ghost" onclick={() => ipc.openSettings()}>Settings</button>
          {/if}
          <button class="primary" onclick={close}>OK</button>
        </div>
      </div>
    {:else if session}
      <!-- What changes as the review goes on sits in this row, above the text, so it stays put while
           the text below grows. -->
      <header>
        <div class="status" title={panel.status.title}>
          {#if panel.status.mark === "working"}
            <span class="spinner" role="img" aria-label="Working"></span>
          {:else}
            <span class="mark {panel.status.mark}" aria-hidden="true">{panel.status.mark === "good" ? "✓" : "!"}</span>
          {/if}
          <strong>{panel.status.text}</strong>
          <!-- The backup note below explains a stand-in, so this keeps the name short; the name may
               shorten with an ellipsis, the time never does. -->
          {#if panel.status.source}<span class="muted source">{panel.status.source}</span>{/if}
          {#if panel.status.timing}<span class="muted time">· {panel.status.timing}</span>{/if}
          <!-- An earlier result of the same selection, shown again: no model ran, so no time. -->
          {#if panel.status.fromEarlier}<span class="muted time">· from earlier</span>{/if}
        </div>
        <div class="keys">
          {#if panel.keys.toggle}<span><kbd>␣</kbd> {panel.keys.toggle}</span>{/if}
          {#if panel.keys.next}<span><kbd>{words().tabKey}</kbd> next</span>{/if}
          <!-- ⌥↩ works in every panel, so it is the one replace key shown; ↩ also works in a review
               the user opened. Until the answer is in, the button is dimmed and does nothing, and
               screen readers aren't told of it. Nothing to replace, nothing to show. Text that
               can't be replaced gets a button that does something with the fix. -->
          {#if panel.action !== "none"}
            {const waiting = $derived(panel.action === "working")}
            {#if session.canApply}
              <button class="main" onclick={apply} disabled={waiting} aria-hidden={waiting}>Replace <kbd>{words().applyKey}</kbd></button>
            {:else}
              <button class="main" onclick={copy} disabled={waiting || copying} aria-hidden={waiting}>Copy <kbd>{words().copyKey}</kbd></button>
            {/if}
          {/if}
        </div>
      </header>

      <div class="body">
        {#if view}
          <DiffText {view} {rejected} focused={focusedId} streaming={phase === "streaming"} ontoggle={toggle} />
        {:else}
          <div class="diff-placeholder">{session.text}</div>
        {/if}
        {#if review.error}
          <p class="error">{review.error}</p>
        {/if}
        {#if review.backupFor}
          <p class="error">{review.backupFor}. Apple Intelligence answered instead.</p>
        {/if}
        {#if panel.keptTerms.length || panel.keepOffer}
          {const keptTerms = $derived(panel.keptTerms)}
          {const keepOffer = $derived(panel.keepOffer)}
          <p class="kept">
            {#if keptTerms.length}Kept your wording: {keptTerms.slice(0, 3).join(", ")}{keptTerms.length > 3 ? "…" : ""}{/if}
            {#if keptTerms.length && keepOffer}·{/if}
            {#if keepOffer}
              <button class="link" onclick={() => alwaysKeep(keepOffer)}>Always keep “{keepOffer}”</button>{#if keyboard}&nbsp;<kbd>A</kbd>{/if}
            {/if}
          </p>
        {/if}
        {#if review.changedTokens.length}
          {const changedTokens = $derived(review.changedTokens)}
          <p class="error">Check before applying: this version changes {changedTokens.slice(0, 3).join(", ")}{changedTokens.length > 3 ? "…" : ""}</p>
        {/if}
      </div>

      {#if steering}
        <div class="steer">
          <span aria-hidden="true">✦</span>
          <input
            bind:this={steerInput}
            bind:value={steer}
            placeholder="Tell SuperEditr what to change, e.g. “make it warmer and shorter”"
            spellcheck="false"
          />
          <kbd>↩</kbd>
        </div>
      {/if}

      {#if panel.copyOnly}
        <p class="tips">SuperEditr can’t replace text here.{#if session.copyOnlyHint} {session.copyOnlyHint}{/if} Press <kbd>{words().copyKey}</kbd> to copy the fix.</p>
      {/if}
      {#if panel.banner === "anyway"}
        <p class="anyway" role="status">Your clipboard can’t be restored after replacing. <kbd>{words().applyKey}</kbd> again to replace anyway.</p>
      {:else if panel.banner === "tips"}
        <p class="tips"><span>Tip: {#if session.canApply}<kbd>{words().applyKey}</kbd> replaces your text with{:else}<kbd>{words().copyKey}</kbd> copies{/if} everything you see · <kbd>{words().tabKey}</kbd> steps through changes · <kbd>␣</kbd> switches a change between yours and the suggestion · <kbd>{words().escKey}</kbd> closes</span><button class="hide-tips" onclick={hideTips} title="Don’t show again. The keys are listed in Settings → Shortcuts." aria-label="Don’t show tips again">×</button></p>
      {/if}
      <footer>
        <nav class="presets" aria-label="Styles" bind:this={styles}>
          {#each panel.chips as chip (chip.id)}
            <button
              class={["chip", { active: chip.active }]}
              title={keyboard ? `${chip.name} (${chip.key})` : chip.name}
              onclick={() => runPreset(chip.id)}
            >
              <!-- Until the panel has the keys, a digit would type over the selection, so none shows.
                   Its space is kept, so the styles stay put when the digits appear. -->
              {chip.name}<span class={["num", { waiting: !keyboard }]}>{chip.key}</span>
            </button>
          {/each}
        </nav>
        <div class="keys">
          {#if panel.keys.instruct}<span><kbd>/</kbd> instruct</span>{/if}
          {#if keyboard}
            <span><kbd>{words().escKey}</kbd></span>
          {:else}
            <button class="link" onclick={useKeyboard}>Enable shortcuts{#if enableKeys}&nbsp;<kbd>{enableKeys}</kbd>{/if}</button>
          {/if}
        </div>
      </footer>
      {#if flash}
        <div class="flash" role="status" transition:slide={{ duration: 180 }}>{flash}</div>
      {/if}
    {/if}
    {#if copyError}
      <p class="error" role="alert">{copyError}</p>
    {/if}
  </section>
</main>

<style>
  :global(body.overlay-body) {
    background: transparent;
    overflow: hidden;
    user-select: none;
    -webkit-user-select: none;
    cursor: default;
  }
  /* Room for the whole card shadow (--shadow-card reaches 14px up, 24px sideways, 34px down):
     the window clips anything outside it, which shows as a hard edge. Kept in step with
     overlay.rs PAD_* and the +54 height report. */
  main {
    padding: 16px 26px 38px;
  }
  .card {
    background: var(--bg-raised);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    box-shadow: var(--shadow-card);
    overflow: hidden;
    animation: rise 140ms cubic-bezier(0.2, 0.8, 0.2, 1);
  }
  .card.hidden {
    visibility: hidden;
  }
  /* Laid out and measured, but not seen until the window fits it. */
  .card.placing {
    opacity: 0;
  }
  @keyframes rise {
    from {
      opacity: 0;
      transform: translateY(-4px) scale(0.99);
    }
  }
  header {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 12px;
    /* The same height with the main button or without it. */
    min-height: 43px;
    padding: 0 9px 0 16px;
    border-bottom: 1px solid var(--border);
    font-size: 12px;
    color: var(--text-2);
  }
  .presets {
    display: flex;
    flex: 1;
    min-width: 0;
    gap: 1px;
    overflow-x: auto;
    /* Clear of the fade at the end. */
    padding-right: 28px;
    scroll-padding-right: 28px;
    scrollbar-width: none;
    mask-image: linear-gradient(90deg, #000 calc(100% - 28px), transparent);
    -webkit-mask-image: linear-gradient(90deg, #000 calc(100% - 28px), transparent);
  }
  .chip {
    all: unset;
    display: inline-flex;
    align-items: center;
    gap: 3px;
    padding: 3px 5px;
    border-radius: 6px;
    font-size: 11.5px;
    color: var(--text-2);
    cursor: pointer;
    white-space: nowrap;
  }
  .chip:hover {
    background: var(--bg-hover);
    color: var(--text);
  }
  .chip.active {
    background: var(--accent-soft);
    color: var(--accent);
    font-weight: 600;
  }
  .chip .num {
    font-size: 10px;
    opacity: 0.6;
  }
  .chip .num.waiting {
    visibility: hidden;
  }
  .body {
    padding: 12px 16px;
    max-height: 420px;
    overflow-y: auto;
    user-select: text;
    -webkit-user-select: text;
  }
  .diff-placeholder {
    white-space: pre-wrap;
    line-height: 1.6;
    font-size: 14px;
    color: var(--text-3);
  }
  .tips {
    margin: 0;
    padding: 8px 18px;
    font-size: 12px;
    color: var(--text-2);
    background: var(--accent-soft);
    border-top: 1px solid var(--border);
  }
  /* Only the tip line has a close button; the copy-only note shares the class without one. */
  .tips:has(.hide-tips) {
    display: flex;
    align-items: flex-start;
    gap: 12px;
    padding-right: 10px;
  }
  .tips > span {
    flex: 1;
  }
  .hide-tips {
    all: unset;
    flex: none;
    width: 20px;
    height: 20px;
    border-radius: 6px;
    text-align: center;
    font-size: 15px;
    line-height: 20px;
    color: var(--text-3);
    cursor: pointer;
  }
  .hide-tips:hover {
    color: var(--text);
    background: var(--border);
  }
  .anyway {
    margin: 0;
    padding: 8px 18px;
    font-size: 12px;
    color: var(--warn);
    background: var(--warn-bg);
    border-top: 1px solid var(--border);
  }
  .kept {
    margin: 8px 0 0;
    font-size: 12px;
    color: var(--text-2);
  }
  .error {
    margin: 8px 0 0;
    padding: 6px 10px;
    border-radius: 8px;
    background: var(--warn-bg);
    color: var(--warn);
  }
  .steer {
    display: flex;
    align-items: center;
    gap: 8px;
    margin: 0 10px 10px;
    padding: 6px 10px;
    border-radius: 10px;
    border: 1px solid var(--accent);
    background: var(--accent-soft);
    color: var(--accent);
  }
  .steer input {
    flex: 1;
    border: none;
    outline: none;
    background: transparent;
    font: inherit;
    font-size: 13px;
    color: var(--text);
  }
  footer {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 10px;
    padding: 5px 12px 5px 11px;
    border-top: 1px solid var(--border);
    background: var(--bg-sunken);
    font-size: 11.5px;
    color: var(--text-2);
  }
  .status {
    display: flex;
    align-items: center;
    gap: 7px;
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
  }
  .status strong {
    flex: none;
    font-weight: 600;
    color: var(--text);
  }
  .status .source {
    min-width: 0;
    text-overflow: ellipsis;
  }
  .status .time {
    flex: none;
  }
  .muted {
    color: var(--text-3);
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .flash {
    padding: 7px 12px;
    border-top: 1px solid var(--border);
    background: var(--accent-soft);
    color: var(--accent);
    font-size: 12px;
    font-weight: 600;
  }
  /* The spinner and the mark that takes its place are the same width, so the words don't move. */
  .mark {
    flex: none;
    width: 12px;
    font-weight: 700;
    line-height: 12px;
    text-align: center;
  }
  .mark.good {
    color: var(--ins);
  }
  .mark.bad {
    color: var(--del);
  }
  .keys {
    display: flex;
    align-items: center;
    gap: 12px;
    white-space: nowrap;
    flex: none;
    font-size: 11.5px;
  }
  .main {
    all: unset;
    display: inline-flex;
    align-items: center;
    gap: 7px;
    height: 26px;
    padding: 0 9px 0 10px;
    border-radius: 7px;
    background: var(--accent);
    color: var(--accent-text);
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
  }
  .main:hover {
    filter: brightness(1.08);
  }
  .main kbd {
    border-color: transparent;
    background: rgba(255, 255, 255, 0.2);
    color: inherit;
  }
  /* Each change turned down or taken back is checked again, which takes an instant: the wait before
     dimming keeps the button from blinking. */
  .main:disabled {
    background: var(--bg-hover);
    color: var(--text-3);
    cursor: default;
    filter: none;
    transition: background 0s 120ms, color 0s 120ms;
  }
  .main:disabled kbd {
    background: transparent;
    transition: background 0s 120ms;
  }
  .spinner {
    box-sizing: border-box;
    flex: none;
    width: 12px;
    height: 12px;
    border-radius: 50%;
    border: 1.5px solid var(--border-strong);
    border-top-color: var(--accent);
    animation: spin 0.8s linear infinite;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  .link {
    all: unset;
    color: var(--accent);
    cursor: pointer;
  }
  .notice {
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 6px 12px;
    align-items: center;
    padding: 14px 16px;
  }
  .notice p {
    margin: 0;
    font-size: 13px;
    line-height: 1.45;
  }
  .notice-icon {
    width: 22px;
    height: 22px;
    border-radius: 50%;
    display: grid;
    place-items: center;
    background: var(--accent-soft);
    color: var(--accent);
    font-weight: 700;
  }
  .notice-actions {
    grid-column: 2;
    display: flex;
    gap: 8px;
    justify-content: flex-end;
  }
  .primary,
  .ghost {
    border-radius: 7px;
    padding: 4px 12px;
    border: 1px solid var(--border-strong);
    background: var(--bg);
    cursor: pointer;
  }
  .primary {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--accent-text);
  }
</style>
