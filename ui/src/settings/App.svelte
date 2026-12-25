<script lang="ts">
  import { subscriptions } from "../lib/subscriptions";
  import { onMount } from "svelte";
  import type { Config, SettingsPayload } from "../lib/types";
  import Dictionary from "./Dictionary.svelte";
  import General from "./General.svelte";
  import Models from "./Models.svelte";
  import Privacy from "./Privacy.svelte";
  import Shortcuts from "./Shortcuts.svelte";
  import Styles from "./Styles.svelte";
  import Welcome from "./Welcome.svelte";
  import LinuxSetup from "./LinuxSetup.svelte";
  import ThirdPartyLicences from "./ThirdPartyLicences.svelte";
  import { api } from "./ipc";
  import { SettingsReadError, settingsTransaction } from "./transaction";
  import { isLinux, isMac, isWindows, setKeyLabels, setPlatform } from "../lib/platform";

  type Section = "welcome" | "setup" | "models" | "styles" | "dictionary" | "general" | "shortcuts" | "privacy" | "about" | "licences";
  // The pages about the writing, then a gap, then the app's own.
  const nav: { id: Section; name: string; icon: string; gap?: boolean }[] = [
    { id: "welcome", name: "Get Started", icon: "✦" },
    { id: "models", name: "Models", icon: "◎" },
    { id: "styles", name: "Styles", icon: "¶" },
    { id: "dictionary", name: "Dictionary", icon: "Aa" },
    { id: "general", name: "General", icon: "⚙", gap: true },
    ...(isLinux() ? [{ id: "setup" as Section, name: "Desktop setup", icon: "▣" }] : []),
    { id: "shortcuts", name: "Shortcuts", icon: isMac() ? "⌘" : "⌨" },
    { id: "privacy", name: "Privacy", icon: "⚿" },
    { id: "about", name: "About", icon: "ⓘ" },
  ];

  let payload = $state<SettingsPayload | null>(null);
  let config = $state<Config | null>(null);
  let section = $state<Section>("welcome");
  let problems = $state<string[]>([]);
  let saved = $state(false);
  let failure = $state("");
  let retrying = $state(false);
  let waitingForRepair = $state(false);
  let dictionaryPending = $state(false);
  let timer: ReturnType<typeof setTimeout> | undefined;
  /** Set by Get Started's "Find my AI accounts": Models scans as soon as it opens. */
  let scanOnOpen = $state(false);

  function findAccounts() {
    scanOnOpen = true;
    section = "models";
  }

  const repairMessage = "Your changes are still pending. Repair the affected settings and select Retry.";
  const transaction = settingsTransaction(api, {
    snapshot: () => $state.snapshot(config!) as Config,
    loaded(fresh, blocked, pending) {
      setPlatform(fresh.platform);
      setKeyLabels(fresh.keyLabels ?? {});
      dictionaryPending = pending;
      waitingForRepair = blocked;
      payload = fresh;
      if (blocked) {
        failure = repairMessage;
        return;
      }
      problems = fresh.hotkeyProblems ?? [];
      config = payload.config;
    },
    saved(result, current) {
      if (payload) payload.recovery = result.recovery;
      problems = result.problems;
      saved = current;
      if (current) setTimeout(() => (saved = false), 1200);
    },
  });

  async function reload() {
    try {
      await transaction.reload();
    } catch (error) {
      failure = `Couldn’t load settings. ${errorMessage(error)}`;
    }
  }

  function errorMessage(error: unknown) {
    return error instanceof Error ? error.message : String(error);
  }

  function settingsWriteFailed(message: string, error: unknown) {
    saved = false;
    failure = `${message} ${errorMessage(error)}`;
  }

  function onchange() {
    saved = false;
    transaction.changed();
    clearTimeout(timer);
    timer = setTimeout(() => void save(), 250);
  }

  /** Saves now, in turn with any other save, for a step that needs the change saved first (checking
   * an AI's new address). Settled once that save is: false when the app kept refusing it, so the
   * change is still unsaved. */
  function saveNow(): Promise<boolean> {
    saved = false;
    transaction.changed();
    clearTimeout(timer);
    return save();
  }

  async function save(reread = false): Promise<boolean> {
    saved = false;
    try {
      const done = await transaction.save(reread);
      failure = done ? "" : waitingForRepair
        ? repairMessage
        : "Couldn’t save your changes. Try again.";
      return done;
    } catch (error) {
      settingsWriteFailed(error instanceof SettingsReadError ? "Couldn’t load settings." : "Couldn’t save your changes.", error);
      return false;
    }
  }

  function retry() {
    retrying = true;
    clearTimeout(timer);
    void save(true).finally(() => { retrying = false; });
  }

  function finish() {
    if (!config) return;
    config.onboarded = true;
    onchange();
    section = "models";
  }

  onMount(() => {
    reload().then(() => {
      if (payload?.config.onboarded) section = "models";
    });
    const { listen, close } = subscriptions(api.on);
    listen("settings:section", (s) => {
      if (s === "privacy") section = payload?.config.onboarded ? "privacy" : "welcome";
      else if (nav.some((n) => n.id === s)) section = s as Section;
      reload();
    });
    // A word added from the panel ("Always keep").
    listen("settings:reload", () => reload());
    const refresh = () => reload();
    window.addEventListener("focus", refresh);
    return () => {
      clearTimeout(timer);
      close();
      window.removeEventListener("focus", refresh);
    };
  });

  // On macOS a click anywhere closes the review panel, Settings included. Windows closes it only
  // when another app comes to the front, so a click in Settings (Set up AI under Try it now, say)
  // has to close it here.
  function closeReview() {
    if (isWindows()) api.dismissReview();
  }
</script>

<svelte:window onpointerdown={closeReview} />

<div class="shell">
  <aside data-tauri-drag-region>
    <div class="brand" data-tauri-drag-region>
      <img src="/icon.png" alt="" width="28" height="28" />
      <span>SuperEditr</span>
    </div>
    <nav>
      {#each nav as item (item.id)}
        <button class={{ active: section === item.id || (section === "licences" && item.id === "about"), gap: item.gap }} onclick={() => (section = item.id)}>
          <span class="icon" aria-hidden="true">{item.icon}</span>{item.name}
        </button>
      {/each}
    </nav>
    <div class="foot">
      {#if payload && !payload.accessibility}
        <button class="warn" onclick={() => (section = payload?.config.onboarded ? "privacy" : "welcome")}>Accessibility access needed</button>
      {/if}
      {#if saved}<span class="saved">Saved</span>{/if}
    </div>
  </aside>
  <main>
    <div class="drag" data-tauri-drag-region></div>
    {#if payload?.recovery || failure}
      <section class="recovery" aria-label="Settings recovery">
        {#if payload?.recovery}
          {const recovery = $derived(payload.recovery)}
          <div role="status">
            {#if recovery.writable}
              <strong>Some settings need attention</strong>
              <p>Check these fields in the settings file. {recovery.issues.join(", ")}.</p>
              {#if recovery.issues.includes("providers")}
                <p>Unavailable AI profiles are kept in the file.</p>
              {/if}
            {:else}
              <strong>SuperEditr couldn’t load your settings</strong>
              <p>{recovery.issues.join(" ")}</p>
            {/if}
            {#if !recovery.exclusionsSafe}
              <p>Reviewing text from other apps is paused until your excluded apps can be read.</p>
            {/if}
            {#if !recovery.destinationSafe}
              <p>Reviews use on-device checks while the selected AI is unavailable.</p>
            {/if}
            <p>To reload a repaired file, select Retry.</p>
            <code>{recovery.path}</code>
          </div>
        {/if}
        {#if failure}<p role="alert">{failure}</p>{/if}
        {#if dictionaryPending && !waitingForRepair}
          <p>Your changes are still pending. Repair the dictionary and select Retry.</p>
        {/if}
        <button class="btn small" disabled={retrying} onclick={retry}>Retry</button>
      </section>
    {/if}
    {#if config && payload && !retrying && !waitingForRepair && payload.recovery?.writable !== false}
      {#if section === "welcome"}
        <Welcome bind:config accessibility={payload.accessibility} {saveNow} {finish} openModels={() => (section = "models")} {findAccounts} />
      {:else if section === "models"}
        <Models
          bind:config
          keys={payload.keys}
          {saveNow}
          {reload}
          onWriteFailure={settingsWriteFailed}
          bind:scanOnOpen
          backToSetup={config.onboarded ? null : () => (section = "welcome")}
        />
      {:else if section === "styles"}
        <Styles bind:config {onchange} openModels={() => (section = "models")} />
      {:else if section === "dictionary"}
        <Dictionary bind:config {onchange} wordsReadOnly={payload.recovery?.issues.includes("words") ?? false} />
      {:else if section === "general"}
        <General bind:config logPath={payload.logPath} {onchange} />
      {:else if section === "shortcuts"}
        <Shortcuts bind:config {problems} {onchange} />
      {:else if section === "setup"}
        <LinuxSetup />
      {:else if section === "privacy"}
        <Privacy bind:config accessibility={payload.accessibility} {onchange} />
      {:else if section === "licences"}
        <ThirdPartyLicences back={() => (section = "about")} />
      {:else}
        <div class="page">
          <h1>About SuperEditr</h1>
          <p class="lede">Version {payload.version}. Fast, private, keyboard-first proofreading that works in any app, with the AI you choose.</p>
          <div class="group">
            <div class="row"><span>The rule-based checker is <button class="linklike" onclick={() => api.openUrl("https://writewithharper.com")}>Harper</button> (Apache-2.0).</span></div>
            <div class="row"><span>The secret-detection rules include patterns from <button class="linklike" onclick={() => api.openUrl("https://github.com/gitleaks/gitleaks")}>Gitleaks</button> (MIT).</span></div>
            <div class="row"><button class="btn" onclick={() => (section = "licences")}>Third-party licences</button></div>
          </div>
        </div>
      {/if}
    {/if}
  </main>
</div>

<style>
  .shell {
    display: grid;
    grid-template-columns: 210px 1fr;
    height: 100vh;
  }
  aside {
    background: var(--bg-sunken);
    border-right: 1px solid var(--border);
    padding: 40px 10px 12px;
    display: flex;
    flex-direction: column;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 10px;
    font-weight: 650;
    font-size: 15px;
    padding: 0 8px 16px;
  }
  nav {
    display: grid;
    gap: 2px;
  }
  nav button {
    all: unset;
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 7px 10px;
    border-radius: 8px;
    cursor: pointer;
    font-weight: 500;
  }
  nav button:hover {
    background: var(--bg-hover);
  }
  nav button.gap {
    margin-top: 12px;
  }
  nav button.active {
    background: var(--accent-soft);
    color: var(--accent);
  }
  .icon {
    width: 16px;
    text-align: center;
    opacity: 0.8;
  }
  .foot {
    margin-top: auto;
    display: grid;
    gap: 8px;
    padding: 0 6px;
  }
  .warn {
    all: unset;
    font-size: 12px;
    color: var(--warn);
    background: var(--warn-bg);
    padding: 6px 9px;
    border-radius: 8px;
    cursor: pointer;
  }
  .saved {
    font-size: 12px;
    color: var(--text-3);
  }
  .recovery {
    color: var(--warn);
    background: var(--warn-bg);
    border-radius: 8px;
    max-width: 720px;
    margin-bottom: 16px;
    padding: 12px;
  }
  .recovery p {
    margin: 4px 0;
  }
  .recovery code {
    overflow-wrap: anywhere;
  }
  .recovery button {
    margin-top: 8px;
  }
  main {
    overflow-y: auto;
    padding: 0 36px 40px;
    position: relative;
  }
  .drag {
    height: 36px;
    position: sticky;
    top: 0;
  }
  main :global(.page) {
    max-width: 720px;
  }
  /* Narrow, as when a tiling desktop puts Settings beside another window: less room for the sidebar
     and the margins, so the page keeps its width. */
  @media (max-width: 700px) {
    .shell {
      grid-template-columns: 168px minmax(0, 1fr);
    }
    main {
      padding: 0 18px 32px;
    }
  }
</style>
