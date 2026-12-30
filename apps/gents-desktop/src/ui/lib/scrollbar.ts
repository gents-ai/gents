/** A thin scrollbar for a native scroller, drawn like the kit's scroll
    area: a rounded thumb in the border colour on a clear track. */
export const thinScrollbar =
  "[&::-webkit-scrollbar]:size-2.5 [&::-webkit-scrollbar-track]:bg-transparent [&::-webkit-scrollbar-corner]:bg-transparent [&::-webkit-scrollbar-thumb]:rounded-full [&::-webkit-scrollbar-thumb]:border-2 [&::-webkit-scrollbar-thumb]:border-solid [&::-webkit-scrollbar-thumb]:border-transparent [&::-webkit-scrollbar-thumb]:bg-border [&::-webkit-scrollbar-thumb]:bg-clip-padding";

/** Marks the root `data-scrollbars="classic"` where the system's scrollbars
    take room (a Mac set to show them always, or with a mouse plugged in), and
    `"overlay"` where they float and hide. App.css draws the app's thin bar in
    place of a classic one.

    One hidden box that scrolls stays in the page. The system's bar takes room
    from it, so its size changes when the setting does, also while the app is
    open. It needs something to scroll: WebKit passes over an empty one when
    the setting changes. Returns the undo. */
export function followScrollbarStyle(doc: Document = document): () => void {
  const probe = doc.createElement("div");
  probe.setAttribute("data-scrollbar-probe", "");
  probe.setAttribute("aria-hidden", "true");
  probe.style.cssText =
    "position:fixed;top:-9999px;width:100px;height:100px;overflow:scroll;visibility:hidden;pointer-events:none";
  const inside = doc.createElement("div");
  inside.style.cssText = "width:200px;height:200px";
  probe.append(inside);
  doc.body.append(probe);
  const mark = () => {
    doc.documentElement.dataset.scrollbars =
      probe.offsetWidth > probe.clientWidth ? "classic" : "overlay";
  };
  mark();
  const sizes = new ResizeObserver(mark);
  sizes.observe(probe);
  return () => {
    sizes.disconnect();
    probe.remove();
  };
}
