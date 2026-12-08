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
 * TablePlus export password, a pasted URL. React copies a controlled input's value into its
 * `value` attribute, so the secret would sit in the markup (innerHTML, the inspector): this
 * input is uncontrolled, and the parent's value reaches only the DOM property, set here when
 * it differs (emptied after Save, a new SSH authentication; pre-filled by a URL import).
 * No autofill, no spell checking. `src/styles/secretInput.test.ts` refuses a password input
 * anywhere else.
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
      type={revealed ? "text" : "password"}
      autoComplete="off"
      spellCheck={false}
      className={className}
      onChange={(e) => onValueChange(e.target.value)}
    />
  );
}
