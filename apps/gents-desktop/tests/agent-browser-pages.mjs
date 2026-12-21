const VISIBLE_FRAMES = "iframe[data-ux-frame]:visible";
export const AGENT_PAGE_PATH = "/__fixtures__/agent-page";

export function visibleFrames(page) {
  return page
    .locator(VISIBLE_FRAMES)
    .evaluateAll((frames) => frames.map((frame) => frame.dataset.uxFrame));
}

export function visibleFrame(page, key) {
  if (typeof key !== "string" || !/^[\w./:-]+$/.test(key)) {
    throw new Error("frame must be a listing key from the frames command");
  }
  return page.locator(`${VISIBLE_FRAMES}[data-ux-frame="${key}"]`);
}

export function captureFrame(frame, path, timeout) {
  return frame.screenshot({ path, timeout, scale: "css" });
}

export async function openPageExport(page, url, exported) {
  const { listing, document } = exported ?? {};
  const id = document?.page_id;
  if (
    typeof id !== "string" ||
    !/^[a-z][a-z0-9_]*$/.test(id) ||
    listing?.door !== "document" ||
    listing.id !== `page/${id}` ||
    typeof document.module !== "string" ||
    !document.module.trim() ||
    (document.css != null && typeof document.css !== "string")
  ) {
    throw new Error(
      "--page needs matching { listing, document } from ux list and page get",
    );
  }
  if (listing.defaultEnabled === false || document.enabled === false) {
    throw new Error(`${listing.id} is disabled`);
  }
  const digest = await crypto.subtle.digest("SHA-256", Buffer.from(document.module));
  const module = {
    source: document.module,
    css: document.css?.trim() ? document.css : null,
    digest: `sha256:${Buffer.from(digest).toString("hex")}`,
  };
  url.searchParams.set("view", "plugin");
  url.searchParams.set("plugin", id);
  url.searchParams.set("agentPage", "1");
  await page.route(new URL(AGENT_PAGE_PATH, url).href, (route) =>
    route.fulfill({ json: { listing, module } }),
  );
  return listing.id;
}
