import { tipIfCut } from "../../../lib/tooltip";
import type { WidgetValue } from "../widgetData";

/** The value's size follows its length: a short number reads from afar, a long one stays whole. */
const sizeOf = (text: string) => (text.length <= 10 ? "text-4xl" : text.length <= 20 ? "text-2xl" : "text-lg");

const valueBase = "line-clamp-3 max-w-full font-semibold tabular-nums [overflow-wrap:anywhere]";

/**
 * The body of a value widget: one value in large type (wrapped rather than cut while it fits
 * in three lines, whole in its tooltip beyond), and the label column's cell under it when
 * the widget names one. Both are database text: text nodes only.
 */
export function ValueWidget({ value }: { value: WidgetValue }) {
  // NULL and the empty string are placeholders, dim like in the grid.
  const tone = value.placeholder ? "text-text-2" : "text-text";
  return (
    <div className="flex h-full min-h-0 flex-col items-center justify-center gap-1 overflow-hidden px-3 text-center">
      <p className={`${valueBase} ${sizeOf(value.text)} ${tone}`} {...tipIfCut(value.text)}>
        {value.text}
      </p>
      {value.detail !== null && (
        <p className="max-w-full truncate text-sm text-text-2" {...tipIfCut(value.detail)}>
          {value.detail}
        </p>
      )}
    </div>
  );
}
