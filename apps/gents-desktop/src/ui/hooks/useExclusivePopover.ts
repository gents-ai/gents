import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";

type PopoverController = {
  activate: () => void;
  closeForPeer: () => boolean;
};

let activePopoverId: string | null = null;
let pendingPopoverId: string | null = null;
const controllers = new Map<string, PopoverController>();

function activatePending() {
  const pending = pendingPopoverId;
  pendingPopoverId = null;
  if (!pending) return;
  const controller = controllers.get(pending);
  if (!controller) return;
  activePopoverId = pending;
  controller.activate();
}

function release(id: string) {
  if (activePopoverId !== id) return;
  activePopoverId = null;
  activatePending();
}

/** Keep the shell to one mounted popover, sheet or dialog across Base UI exit animations. */
export function useExclusivePopover(onClose?: () => void) {
  const id = useId();
  const [open, setOpen] = useState(false);
  const requestedOpenRef = useRef(false);
  const popupElement = useRef<HTMLDivElement | null>(null);
  /* An open committed and its popup not yet unmounted: the popup mounts and
     exits whether or not it has attached when a peer asks for the lease. */
  const committedRef = useRef(false);
  const onCloseRef = useRef(onClose);
  const mounting = useCallback(
    () => popupElement.current !== null || committedRef.current,
    [],
  );
  const closeIfReady = useCallback(() => {
    /* Base UI's `useOpenChangeComplete` arms its exit unmount only when `open`
       commits false while `popupRef` is attached; closing between open commit
       and portal attach leaks a mounted popup. Defer `setOpen(false)` until
       `popupRef(el)` attaches. */
    if (popupElement.current !== null || !committedRef.current) {
      setOpen(false);
    }
  }, []);

  useLayoutEffect(() => {
    if (open) committedRef.current = true;
  }, [open]);

  const popupRef = useCallback(
    (element: HTMLDivElement | null) => {
      const previous = popupElement.current;
      popupElement.current = element;
      if (element) {
        if (!requestedOpenRef.current) setOpen(false);
        return;
      }
      /* React StrictMode (`disappearLayoutEffects`) and Base UI's merged refs
         can transiently call `popupRef(null)` while the DOM node stays
         connected. Confirm actual detachment in a microtask before releasing. */
      if (previous?.isConnected) {
        queueMicrotask(() => {
          if (
            popupElement.current ||
            previous.isConnected ||
            requestedOpenRef.current
          ) {
            return;
          }
          committedRef.current = false;
          release(id);
        });
        return;
      }
      committedRef.current = false;
      if (!requestedOpenRef.current) release(id);
    },
    [id],
  );

  useEffect(() => {
    onCloseRef.current = onClose;
  }, [onClose]);

  useEffect(() => {
    const controller: PopoverController = {
      activate: () => {
        requestedOpenRef.current = true;
        setOpen(true);
      },
      closeForPeer: () => {
        if (!requestedOpenRef.current) return mounting();
        requestedOpenRef.current = false;
        const awaitsUnmount = mounting();
        closeIfReady();
        onCloseRef.current?.();
        return awaitsUnmount;
      },
    };
    controllers.set(id, controller);
    return () => {
      controllers.delete(id);
      if (pendingPopoverId === id) pendingPopoverId = null;
      if (activePopoverId === id) release(id);
    };
  }, [id, mounting, closeIfReady]);

  const onOpenChange = useCallback(
    (next: boolean) => {
      const controller = controllers.get(id);
      if (!controller) return;
      if (!next) {
        const wasRequestedOpen = requestedOpenRef.current;
        requestedOpenRef.current = false;
        if (pendingPopoverId === id) pendingPopoverId = null;
        closeIfReady();
        if (wasRequestedOpen) onCloseRef.current?.();
        if (activePopoverId === id && !mounting()) release(id);
        return;
      }
      requestedOpenRef.current = true;
      if (activePopoverId === id) {
        pendingPopoverId = null;
        setOpen(true);
        return;
      }
      if (activePopoverId === null) {
        activePopoverId = id;
        controller.activate();
        return;
      }
      pendingPopoverId = id;
      const closingId = activePopoverId;
      const active = controllers.get(closingId);
      if (!active || !active.closeForPeer()) release(closingId);
    },
    [id, mounting, closeIfReady],
  );

  const onOpenChangeComplete = useCallback(
    (next: boolean) => {
      if (!next && !requestedOpenRef.current && !popupElement.current) {
        committedRef.current = false;
        release(id);
      }
    },
    [id],
  );

  const peerPending = useCallback(
    () => pendingPopoverId !== null && pendingPopoverId !== id,
    [id],
  );

  return {
    open,
    onOpenChange,
    onOpenChangeComplete,
    popupRef,
    popupFocusRef: popupElement,
    peerPending,
  };
}
