import { useId } from "react";
import { effectiveSafeMode, safeModeLabel } from "../../lib/safeMode";
import { strings } from "../../lib/strings";
import type { EnvTag, SafeMode } from "../../lib/types";
import { fieldClass, labelClass, rowClass } from "./formStyles";

interface Props {
  value: SafeMode | null | undefined;
  envTag: EnvTag;
  onChange: (mode: SafeMode | null) => void;
  /** False on a document connection: "Confirm all queries" is shown disabled, with its reason (#754). */
  confirmAllApplies?: boolean;
}

/** Safe-mode line; "Default" (null) follows the tag and says what that means. */
export function SafetySection({ value, envTag, onChange, confirmAllApplies = true }: Props) {
  const reasonId = useId();
  const effective = effectiveSafeMode({ envTag, safeMode: null });
  return (
    <div data-form-row="" className={rowClass}>
      <label htmlFor="cf-safe-mode" className={labelClass}>
        {strings.safety.sectionLabel}
      </label>
      <select
        id="cf-safe-mode"
        className={fieldClass}
        value={value ?? ""}
        onChange={(e) => onChange(e.target.value === "" ? null : (e.target.value as SafeMode))}
        aria-describedby={confirmAllApplies ? undefined : reasonId}
      >
        <option value="">{strings.safety.defaultOption(safeModeLabel(effective))}</option>
        {(["off", "confirmWrites", "confirmAll"] as const).map((m) => (
          <option key={m} value={m} disabled={m === "confirmAll" && !confirmAllApplies}>
            {m === "confirmAll" && !confirmAllApplies ? strings.safety.modeConfirmAllNotApplicable : safeModeLabel(m)}
          </option>
        ))}
      </select>
      {!confirmAllApplies && (
        <span id={reasonId} className="sr-only">
          {strings.safety.confirmAllNotApplicable}
        </span>
      )}
    </div>
  );
}
