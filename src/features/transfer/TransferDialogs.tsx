import { useTransfers } from "../../stores/transfers";
import { ExportDialog } from "./ExportDialog";

/**
 * The one host of the transfer windows (mounted once in App): the export window asked for
 * through `useTransfers().openExport`. A new request is a new window (keyed), never the
 * previous one's state.
 */
export function TransferDialogs() {
  const dialog = useTransfers((s) => s.dialog);
  const key = useTransfers((s) => s.dialogKey);
  const close = useTransfers((s) => s.closeDialog);
  if (!dialog) return null;
  return <ExportDialog key={key} request={dialog} onClose={close} />;
}
