/** How wide a session's column of messages gets, where the window has room. */
export type ChatWidth = "narrow" | "standard" | "wide";

const mark = (name: string, value: string | null) => {
  const { dataset } = document.documentElement;
  if (value === null) delete dataset[name];
  else dataset[name] = value;
};

/* the root's marks drive the rules in App.css; the defaults mark nothing */
export const applyChatWidth = (width: ChatWidth) =>
  mark("chatWidth", width === "standard" ? null : width);

/** Whether a long line in a reply's code block wraps, or scrolls sideways. */
export const applyWrapCode = (wrap: boolean) => mark("wrapCode", wrap ? "" : null);
