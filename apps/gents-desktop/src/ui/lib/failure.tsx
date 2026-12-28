import { toast } from "sonner";

import { plainFailure, wasShown, type ReportFailure } from "../../hooks/actionFailure";
import { ErrorDetail } from "@/components/ErrorDetail";

/* long enough to open Details; sonner holds it while the pointer is on it */
const DETAIL_MS = 10_000;

/** A failure's pop-up: what went wrong in plain words, with the original
    text under Details where there is more to it. */
export const showFailure: ReportFailure = (message, detail) => {
  toast(message, {
    id: message,
    ...(detail && {
      description: <ErrorDetail error={detail} />,
      duration: DETAIL_MS,
    }),
  });
};

export function toastFailure(label: string, error: unknown) {
  if (!wasShown(error)) showFailure(...plainFailure(label, error));
}
