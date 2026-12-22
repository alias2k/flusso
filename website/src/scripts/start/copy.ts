/** Copy buttons: each copies the commands it names, says so on itself, and announces it to a screen reader. */
const SAID_FOR_MS = 2000;
/** Per button, the timer that takes its confirmation back, so a second press starts the wait over. */
const fading = new WeakMap<HTMLButtonElement, number>();

export function startCopyButtons(root: ParentNode = document): void {
  for (const button of root.querySelectorAll<HTMLButtonElement>("[data-copy]")) {
    button.addEventListener("click", () => void copyAndSay(button));
  }
}

async function copyAndSay(button: HTMLButtonElement): Promise<void> {
  const { copy = "", copyLabel = "", copiedLabel = "" } = button.dataset;
  if (!(await copyText(copy))) return;
  const status = button.parentElement?.querySelector("[role=status]");
  clearTimeout(fading.get(button));
  button.textContent = copiedLabel;
  if (status) {
    // Emptied first: a screen reader stays silent when the text it announced doesn't change.
    status.textContent = "";
    requestAnimationFrame(() => (status.textContent = copiedLabel));
  }
  const timer = window.setTimeout(() => {
    button.textContent = copyLabel;
    if (status) status.textContent = "";
  }, SAID_FOR_MS);
  fading.set(button, timer);
}

async function copyText(text: string): Promise<boolean> {
  // Browsers offer the clipboard API only over HTTPS and on loopback.
  if (!window.isSecureContext) return copyBySelection(text);
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return copyBySelection(text);
  }
}

function copyBySelection(text: string): boolean {
  const focused = document.activeElement;
  const area = document.createElement("textarea");
  area.value = text;
  area.readOnly = true;
  area.className = "visually-hidden";
  document.body.append(area);
  area.select();
  const copied = document.execCommand("copy");
  area.remove();
  if (focused instanceof HTMLElement) focused.focus({ preventScroll: true });
  return copied;
}
