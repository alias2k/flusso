// Copying text, over plain HTTP too.

/// Put `text` on the clipboard; whether it got there.
export async function copyText(text: string): Promise<boolean> {
  // The browser has no `navigator.clipboard` outside a secure context (HTTPS,
  // or loopback), whatever its type says.
  const clipboard = navigator.clipboard as Clipboard | undefined;
  if (!clipboard) return copyByCommand(text);
  return clipboard.writeText(text).then(
    () => true,
    () => false,
  );
}

/// Copies through the browser's own copy command, which works in any context
/// while a click is being handled.
function copyByCommand(text: string): boolean {
  let copied = false;
  // WebKit runs the command with nothing selected only where `beforecopy` was
  // prevented.
  const allow = (event: Event) => event.preventDefault();
  const answer = (event: ClipboardEvent) => {
    event.clipboardData?.setData("text/plain", text);
    event.preventDefault();
    event.stopImmediatePropagation();
    copied = event.clipboardData !== null;
  };
  document.addEventListener("beforecopy", allow, { capture: true });
  document.addEventListener("copy", answer, { capture: true });
  try {
    document.execCommand("copy");
  } finally {
    document.removeEventListener("beforecopy", allow, { capture: true });
    document.removeEventListener("copy", answer, { capture: true });
  }
  return copied;
}
