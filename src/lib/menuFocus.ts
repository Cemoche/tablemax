/** The items of an open menu that can take the focus, in order (not the disabled ones). */
export function menuItems(menu: HTMLElement | null | undefined): HTMLElement[] {
  return [...(menu?.querySelectorAll<HTMLElement>("[role^='menuitem']") ?? [])].filter((el) => !el.matches(":disabled"));
}

/**
 * Roving focus of a WAI-ARIA menu, shared by every menu of the app: ↓ / ↑ move the focus
 * through `items`, wrapping, Home / End go to the ends. A key held with Ctrl, Alt or Meta is
 * not the menu's. True when the key was one of them (the caller prevents it).
 */
export function moveMenuFocus(
  e: { key: string; ctrlKey?: boolean; altKey?: boolean; metaKey?: boolean },
  items: HTMLElement[],
): boolean {
  if (e.ctrlKey || e.altKey || e.metaKey || items.length === 0) return false;
  const i = items.indexOf(document.activeElement as HTMLElement);
  let next: number;
  if (e.key === "ArrowDown") next = (i + 1) % items.length;
  else if (e.key === "ArrowUp") next = i < 0 ? items.length - 1 : (i - 1 + items.length) % items.length;
  else if (e.key === "Home") next = 0;
  else if (e.key === "End") next = items.length - 1;
  else return false;
  items[next].focus();
  return true;
}
