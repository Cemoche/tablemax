import { useCallback, useLayoutEffect, useRef, type InputHTMLAttributes, type Ref } from "react";

type Props = Omit<
  InputHTMLAttributes<HTMLInputElement>,
  "type" | "value" | "defaultValue" | "onChange" | "autoComplete" | "spellCheck" | "className"
> & {
  /** The secret, as the parent holds it: typed, emptied ("") or given (a URL import's password). */
  value: string;
  onValueChange: (value: string) => void;
  /** Shown as text (a Show toggle), still out of the markup. */
  revealed?: boolean;
  /** Draws the shared focus ring (focusRing.test.ts scans the call sites). */
  className: string;
  ref?: Ref<HTMLInputElement>;
};

/**
 * The app's only password field (#372): DB passwords, SSH passwords, key passphrases, the
 * TablePlus export password, a pasted URL, and the connection form's Host (shown as text: a
 * URL or `user:password@host` typed there is refused, and must not reach the markup while
 * it is on screen). React copies a controlled input's value into its
 * `value` attribute, so the secret would sit in the markup (innerHTML, the inspector): this
 * input is uncontrolled, and the parent's value reaches only the DOM property, set here when
 * it differs (emptied after Save, a new SSH authentication; pre-filled by a URL import).
 * No autofill, no spell checking. `src/styles/secretInput.test.ts` refuses a password input
 * anywhere else; `data-secret` lets the test setup fail any test in which this field, revealed
 * or not, gets a `value` attribute (`src/test/secretLeaks.ts`).
 *
 * The field is re-synced only when `value` changes: a parent that rejects or filters a
 * keystroke (keeps `value` as it was) leaves the typed text in the field, out of step with
 * its state. Callers must take every change as typed (`onValueChange={setSecret}`).
 */
export function SecretInput({ value, onValueChange, revealed = false, className, ref, ...rest }: Props) {
  const own = useRef<HTMLInputElement | null>(null);
  useLayoutEffect(() => {
    const el = own.current;
    if (el && el.value !== value) el.value = value;
  }, [value]);
  const setRef = useCallback(
    (el: HTMLInputElement | null) => {
      own.current = el;
      if (typeof ref === "function") ref(el);
      else if (ref) ref.current = el;
    },
    [ref],
  );
  return (
    <input
      {...rest}
      ref={setRef}
      data-secret=""
      type={revealed ? "text" : "password"}
      autoComplete="off"
      spellCheck={false}
      className={className}
      onChange={(e) => onValueChange(e.target.value)}
    />
  );
}
