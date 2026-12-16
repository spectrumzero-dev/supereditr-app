import { isMac, isWindows, keyLabel } from "./platform";

/** Windows virtual keys with names of their own; other keys are saved as `VkXX`. */
const WINDOWS_NAMED: Record<number, string> = {
  0x20: "Space",
  0x0d: "Enter",
  0x09: "Tab",
  0x2d: "Insert",
  0x24: "Home",
  0x23: "End",
  0x21: "PageUp",
  0x22: "PageDown",
  0x25: "ArrowLeft",
  0x26: "ArrowUp",
  0x27: "ArrowRight",
  0x28: "ArrowDown",
};

/** The accelerator name for the virtual key Windows reported (`keyCode` in a Windows web view):
 * letters, digits and function keys by name, other keys that type a character as `VkXX`, so the
 * shortcut is registered on the key the user pressed whatever the layout (see keys.rs). */
export function windowsKeyName(vk: number): string | null {
  if ((vk >= 0x30 && vk <= 0x39) || (vk >= 0x41 && vk <= 0x5a)) return String.fromCharCode(vk);
  if (vk >= 0x70 && vk <= 0x87) return `F${vk - 0x6f}`;
  if (WINDOWS_NAMED[vk]) return WINDOWS_NAMED[vk];
  if ((vk >= 0xba && vk <= 0xc0) || (vk >= 0xdb && vk <= 0xdf) || vk === 0xe1 || vk === 0xe2) {
    return `Vk${vk.toString(16).toUpperCase().padStart(2, "0")}`;
  }
  return null;
}

/** Converts a keydown into an accelerator string ("Control+Alt+E"), or null if incomplete. */
export function acceleratorFromEvent(e: KeyboardEvent): string | null {
  const mods: string[] = [];
  if (e.ctrlKey) mods.push("Control");
  if (e.altKey) mods.push("Alt");
  if (e.shiftKey) mods.push("Shift");
  if (e.metaKey) mods.push("Command");
  let key: string | null = null;
  if (isWindows()) key = windowsKeyName(e.keyCode);
  else if (/^Key[A-Z]$/.test(e.code)) key = e.code.slice(3);
  else if (/^Digit[0-9]$/.test(e.code)) key = e.code.slice(5);
  else if (/^F([1-9]|1[0-9]|20)$/.test(e.code)) key = e.code;
  else if (["Space", "Enter", "Backslash", "Slash", "Period", "Comma", "Semicolon", "Quote", "BracketLeft", "BracketRight", "Minus", "Equal", "Backquote"].includes(e.code)) key = e.code;
  if (!key) return null;
  const isFunctionKey = key.startsWith("F") && key.length > 1;
  // Plain letters would hijack normal typing everywhere; require a modifier other than Shift.
  if (!isFunctionKey && !mods.some((m) => m !== "Shift")) return null;
  return [...mods, key].join("+");
}

/** Formats an accelerator like "Control+Alt+E" as macOS key symbols ("⌃⌥E"), or elsewhere as key
 * names ("Ctrl+Alt+E"). A chord pressed twice ("Command+E Command+E") reads as holding the
 * modifiers and pressing the key twice: "⌘E E". */
export function keySymbols(accelerator: string, mac = isMac()): string {
  if (!accelerator) return "";
  const [first, second] = accelerator.trim().split(/\s+/);
  if (second && second.toLowerCase() === first.toLowerCase()) {
    const key = first.split("+").pop() ?? "";
    return `${keySymbols(first, mac)} ${key.toUpperCase()}`;
  }
  return symbols(accelerator, mac).join("");
}

/** How modifiers and named keys read. Off macOS a modifier carries the "+" that follows it. */
function partSymbols(mac: boolean): Record<string, string> {
  // The key with the Windows logo is Super on Linux.
  const logo = isWindows() ? "Win+" : "Super+";
  const map: Record<string, string> = mac
    ? { control: "⌃", ctrl: "⌃", alt: "⌥", option: "⌥", shift: "⇧", command: "⌘", cmd: "⌘", cmdorctrl: "⌘", super: "⌘", enter: "↩", escape: "⎋", space: "Space", tab: "⇥" }
    : { control: "Ctrl+", ctrl: "Ctrl+", alt: "Alt+", shift: "Shift+", command: logo, super: logo, cmdorctrl: "Ctrl+", enter: "Enter", escape: "Esc", space: "Space", tab: "Tab" };
  return map;
}

/** Each part of one accelerator ("Control+Alt+E") as it reads: "⌃", "⌥", "E", or off macOS "Ctrl+", "Alt+", "E". */
function symbols(accelerator: string, mac: boolean): string[] {
  const map = partSymbols(mac);
  return accelerator.split("+").map((part) => map[part.toLowerCase()] ?? keyLabel(part) ?? part.toUpperCase());
}

/** Keycaps for an accelerator: each modifier and the key on its own cap; a double press
 * ("Command+E Command+E") repeats the key: ⌘ E E. Off macOS, the caps are names: Super Alt E. */
export function keycaps(accelerator: string, mac = isMac()): string[] {
  const [first, second] = accelerator.trim().split(/\s+/);
  if (!first) return [];
  // A key the layout labels "+" stays: only a modifier's joining "+" is dropped.
  const parts = symbols(first, mac).map((part) => (part.length > 1 && part.endsWith("+") ? part.slice(0, -1) : part));
  return second ? [...parts, parts.at(-1) ?? ""] : parts;
}
