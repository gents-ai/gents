/** A thin scrollbar for a native scroller, drawn like the kit's scroll
    area: a rounded thumb in the border colour on a clear track. */
export const thinScrollbar =
  "[&::-webkit-scrollbar]:size-2.5 [&::-webkit-scrollbar-track]:bg-transparent [&::-webkit-scrollbar-corner]:bg-transparent [&::-webkit-scrollbar-thumb]:rounded-full [&::-webkit-scrollbar-thumb]:border-2 [&::-webkit-scrollbar-thumb]:border-solid [&::-webkit-scrollbar-thumb]:border-transparent [&::-webkit-scrollbar-thumb]:bg-border [&::-webkit-scrollbar-thumb]:bg-clip-padding";

/** Whether the system draws scrollbars that take room: classic ones (a Mac
    set to show them always, or with a mouse plugged in) rather than overlay
    ones that appear while scrolling. A scrolling box with no styling of its
    own is measured: the probe attribute keeps the app's rule off it. */
function measureScrollbars(doc: Document): "classic" | "overlay" {
  const probe = doc.createElement("div");
  probe.setAttribute("data-scrollbar-probe", "");
  probe.style.cssText =
    "position:absolute;top:-9999px;width:100px;height:100px;overflow:scroll;visibility:hidden";
  doc.body.append(probe);
  const taken = probe.offsetWidth - probe.clientWidth;
  probe.remove();
  return taken > 0 ? "classic" : "overlay";
}

/** Marks the root `data-scrollbars="classic|overlay"` and keeps it current:
    the system setting can change while the app is open (a mouse plugged in),
    and the window is resized or refocused when it does. App.css draws the
    app's thin scrollbar in place of a classic one; overlay ones are left to
    the system. Returns the unsubscribe. */
export function followScrollbarStyle(win: Window = window): () => void {
  const root = win.document.documentElement;
  const apply = () => {
    root.dataset.scrollbars = measureScrollbars(win.document);
  };
  apply();
  win.addEventListener("resize", apply);
  win.addEventListener("focus", apply);
  return () => {
    win.removeEventListener("resize", apply);
    win.removeEventListener("focus", apply);
  };
}
