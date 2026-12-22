/**
 * Tab sets, enhanced from stacked panels: `components/Tabs.astro` renders the markup, and without this script every
 * panel stays readable. Arrow keys, Home and End move between tabs and open the one they land on.
 */
export function startTabs(root: ParentNode = document): void {
  for (const set of root.querySelectorAll<HTMLElement>("[data-tabs]")) wire(set);
}

function wire(set: HTMLElement): void {
  const tabs = [...set.querySelectorAll<HTMLButtonElement>('[role="tab"]')];
  tabs.forEach((tab, index) => {
    tab.addEventListener("click", () => open(tabs, tab));
    tab.addEventListener("keydown", (event) => {
      const next = tabs[landing(event.key, index, tabs.length)];
      if (!next) return;
      event.preventDefault();
      open(tabs, next);
      next.focus();
    });
  });
}

/** The index a key moves to, or -1 for a key that moves nowhere. */
function landing(key: string, index: number, count: number): number {
  switch (key) {
    case "ArrowRight":
      return (index + 1) % count;
    case "ArrowLeft":
      return (index - 1 + count) % count;
    case "Home":
      return 0;
    case "End":
      return count - 1;
    default:
      return -1;
  }
}

function open(tabs: readonly HTMLButtonElement[], chosen: HTMLButtonElement): void {
  for (const tab of tabs) {
    const isChosen = tab === chosen;
    tab.setAttribute("aria-selected", String(isChosen));
    tab.tabIndex = isChosen ? 0 : -1;
    document.getElementById(tab.getAttribute("aria-controls") ?? "")?.toggleAttribute("data-open", isChosen);
  }
}
