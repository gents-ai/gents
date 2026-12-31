import { useEffect, useEffectEvent, useRef, type ReactNode } from "react";
import { toast, type ExternalToast } from "sonner";

import { plainFailure, wasShown, type ReportFailure } from "@/hooks/actionFailure";
import { ErrorDetail } from "@/ui/components/ErrorDetail";

/* long enough to open Details; sonner holds it while the pointer is on it */
const DETAIL_MS = 10_000;

/** A pop-up with `detail` under Details. The pointer resting on a pop-up
    holds it at the height last measured for its words, so opening Details
    draws it again, to be measured with them. */
export function toastWithDetail(
  show: typeof toast.error,
  message: string,
  detail: string,
  options: ExternalToast,
) {
  let id = options.id;
  const draw = () => {
    id = show(message, {
      ...options,
      id,
      description: (
        <Resizes onResize={draw}>
          <ErrorDetail error={detail} />
        </Resizes>
      ),
    });
  };
  draw();
}

function Resizes({
  onResize,
  children,
}: {
  onResize: () => void;
  children: ReactNode;
}) {
  const box = useRef<HTMLDivElement>(null);
  const resized = useEffectEvent(onResize);
  useEffect(() => {
    const el = box.current;
    if (!el) return;
    let height = el.offsetHeight;
    const sizes = new ResizeObserver(() => {
      if (el.offsetHeight === height) return;
      height = el.offsetHeight;
      resized();
    });
    sizes.observe(el);
    return () => sizes.disconnect();
  }, []);
  return <div ref={box}>{children}</div>;
}

/** A failure's pop-up: what went wrong in plain words, with the original
    text under Details where there is more to it. */
export const showFailure: ReportFailure = (message, detail) => {
  if (detail)
    toastWithDetail(toast, message, detail, { id: message, duration: DETAIL_MS });
  else toast(message, { id: message });
};

export function toastFailure(label: string, error: unknown) {
  if (!wasShown(error)) showFailure(...plainFailure(label, error));
}
