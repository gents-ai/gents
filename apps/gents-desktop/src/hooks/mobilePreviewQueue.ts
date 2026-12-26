/* Native reads cannot be cancelled. Keep one spare for a new selection and
   only the newest unstarted preview. Neither slot gates a full read. */
export function mobilePreviewQueue() {
  let inFlight = 0;
  let latest: (() => Promise<void>) | undefined;
  const take = () => {
    if (!latest || inFlight >= 2) return;
    const start = latest;
    latest = undefined;
    inFlight += 1;
    void start().finally(() => {
      inFlight -= 1;
      take();
    });
  };
  return (start: () => Promise<void>) => {
    latest = start;
    take();
  };
}
