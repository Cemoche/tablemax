import { useEffect, useState } from "react";

/**
 * A polite live region (`role="status"`) for a status or progress message (loading, empty,
 * "Connecting…", a result count). The element stays in the DOM whatever the text is and its
 * text is put in AFTER it mounted: a region that appears together with its text is not
 * announced by screen readers. `text` empty or null leaves an empty region that takes no room
 * (the class applies only while there is text), so the layout is the one of a plain `<p>`.
 * Errors the user must act on stay `role="alert"`. Do not feed it a progress counter's every
 * tick: pass a milestone text.
 */
export function StatusText({
  text,
  className,
  srOnly = false,
  label,
}: {
  text: string | null | undefined;
  className?: string;
  /** Announced only, not shown (a summary of what the screen already shows). */
  srOnly?: boolean;
  /** Names the region (`aria-label`) when a screen holds more than one. */
  label?: string;
}) {
  const wanted = text ?? "";
  const [shown, setShown] = useState("");
  useEffect(() => setShown(wanted), [wanted]);
  const cls = srOnly ? "sr-only" : shown ? className : undefined;
  return (
    <p role="status" aria-label={label} className={cls}>
      {shown}
    </p>
  );
}
