// Runtime half of the secret-field rule (#372; the static half is src/styles/secretInput.test.ts):
// a password input, or an element marked `data-secret` (a SecretInput, revealed or not), must
// never carry a `value` attribute, which is where a controlled React input writes the typed
// secret. setup.ts watches the test document and fails the test that lets one through.

const SECRET = 'input[type="password"], [data-secret]';
const LEAKED = 'input[type="password"][value], [data-secret][value]';

/** A short name for an element, without its value. */
function describe(el: Element): string {
  const id = el.id ? `#${el.id}` : "";
  const label = el.getAttribute("aria-label");
  return `<${el.tagName.toLowerCase()}${id} type="${el.getAttribute("type") ?? ""}"${label ? ` aria-label="${label}"` : ""}>`;
}

export interface SecretLeakWatch {
  /** The fields that leaked since the last call (pending records read first); then forgets them. */
  take(): string[];
  stop(): void;
}

/**
 * Watches `doc` for a secret field that gets a `value` attribute: set on a field in the page
 * (even set and removed again before the records are read: its old value tells), a field
 * attached with one (React sets a new element's attributes before attaching it), or a field
 * that becomes secret (type, `data-secret`) while it has one.
 */
export function watchSecretLeaks(doc: Document): SecretLeakWatch {
  let leaked = new Set<Element>();
  const read = (records: MutationRecord[]) => {
    for (const r of records) {
      if (r.type === "childList") {
        for (const node of r.addedNodes) {
          if (node.nodeType !== 1) continue;
          const el = node as Element;
          if (el.matches(LEAKED)) leaked.add(el);
          el.querySelectorAll(LEAKED).forEach((e) => leaked.add(e));
        }
        continue;
      }
      const el = r.target as Element;
      if (r.attributeName === "value") {
        if (el.matches(SECRET) && (el.hasAttribute("value") || r.oldValue !== null)) leaked.add(el);
      } else if (el.matches(LEAKED)) leaked.add(el);
    }
  };
  const observer = new MutationObserver(read);
  observer.observe(doc, {
    subtree: true,
    childList: true,
    attributes: true,
    attributeOldValue: true,
    attributeFilter: ["value", "type", "data-secret"],
  });
  return {
    take() {
      read(observer.takeRecords());
      const out = [...leaked].map((el) => `${describe(el)} got a value attribute`);
      leaked = new Set();
      return out;
    },
    stop: () => observer.disconnect(),
  };
}
