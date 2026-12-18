import { useTransfers } from "../../stores/transfers";
import { ExportDialog } from "./ExportDialog";
import { ImportCsvDialog } from "./ImportCsvDialog";

/**
 * The one host of the transfer windows (mounted once in App): the export window asked for
 * through `useTransfers().openExport`, the CSV import window through `openImport` (one at a
 * time). A new request is a new window (keyed), never the previous one's state.
 */
export function TransferDialogs() {
  const dialog = useTransfers((s) => s.dialog);
  const importDialog = useTransfers((s) => s.importDialog);
  const key = useTransfers((s) => s.dialogKey);
  const close = useTransfers((s) => s.closeDialog);
  if (importDialog) return <ImportCsvDialog key={key} request={importDialog} onClose={close} />;
  if (!dialog) return null;
  return <ExportDialog key={key} request={dialog} onClose={close} />;
}
