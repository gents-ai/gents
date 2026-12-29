import { packInstallRefusal } from "@source-inc/gents-desktop-client";
import type {
  PackFolderAccess,
  PackInstallReport,
  PackReviewDocument,
} from "@source-inc/gents-desktop-client";
import type { UxPluginRecord } from "@/ui/contrib/plugins-store";
import type { NodeView } from "@/hooks/fleetStore";
import { packOrigin } from "@/ui/screens/agent/ListDetail";
import {
  nodeDocuments,
  PACK_KINDS,
  type PackItem,
} from "@/ui/screens/agent/packContents";
import type { PackPart } from "./model";
import type { PackReviewRequest } from "@/ui/lib/packReview";

/** The file a path names, for the review's title. */
export const fileName = (path: string) => path.slice(path.search(/[^/\\]*$/));

export const isPackFile = (path: string) => /\.pack$/i.test(path);

/** Kinds a review names that a pack's page doesn't list. */
const REVIEW_KINDS = [
  { collection: "DatastoreToolSurface", one: "data tool set", many: "data tool sets" },
] as const;

const toolsOf = (tools: readonly string[]) =>
  `${tools.length} ${tools.length === 1 ? "tool" : "tools"}: ${tools.join(", ")}`;

const itemOf = (d: PackReviewDocument): PackItem => ({
  collection: d.collection,
  id: d.id ?? "",
  name: d.name ?? d.id ?? d.collection,
  ...(d.tools?.length ? { detail: toolsOf(d.tools) } : {}),
});

/* a page is counted with the plugins a pack installs (`previewPlugins`) */
const kinds = new Set<string>([
  ...[...PACK_KINDS, ...REVIEW_KINDS].map((k) => k.collection),
  "Page",
]);

/** What a pack would add, by the kinds people look for, from the documents
    its preview reports: the kinds its page shows, then the kinds only a
    review names. */
export function previewParts(documents: readonly PackReviewDocument[]): PackPart[] {
  const part = (one: string, many: string, section: string | null, items: PackItem[]) =>
    ({ one, many, section, count: items.length, items }) as PackPart;
  const of = (collection: string) =>
    documents.filter((d) => d.collection === collection).map(itemOf);
  return [
    ...PACK_KINDS.map((k) => part(k.one, k.many, k.section, of(k.collection))),
    ...REVIEW_KINDS.map((k) => part(k.one, k.many, null, of(k.collection))),
  ].filter((p) => p.count > 0);
}

/** The rest of what a pack would add: settings that belong to something
    else it adds, or to nothing. */
export const previewSettings = (documents: readonly PackReviewDocument[]) =>
  documents.filter((d) => !kinds.has(d.collection)).map(itemOf);

/** A document already on the node that an install would write over. */
export type PackOverlap = {
  key: string;
  kind: string;
  name: string;
  /** the pack that installed it, or null when someone made it */
  owner: string | null;
};

/** The node's page documents, from this window's listing of that node: the
    node's own view carries none. */
function pageDocuments(
  node: NodeView,
  records: Readonly<Record<string, UxPluginRecord>>,
) {
  const items = Object.values(records)
    .filter((r) => r.door === "document" && r.scope === `${node.nodeDid}/page/${r.id}`)
    .map((r) => ({ id: r.id, name: r.name, origin: r.pack ?? null }));
  return { collection: "Page", one: "page", items };
}

/** The documents a preview would write that the node already has under the
    same id, other than ones this pack installed: one someone made is taken
    over and replaced, and one another pack installed refuses the install.
    `pack` and each document's origin are full "namespace/name"
    coordinates. */
export function overlapsOf(
  documents: readonly PackReviewDocument[],
  node: NodeView,
  pack: string,
  records: Readonly<Record<string, UxPluginRecord>>,
): PackOverlap[] {
  const existing = [
    ...nodeDocuments(node).map(({ collection, one, items }) => ({
      collection,
      one,
      items: items.map(({ id, name, tags }) => ({
        id,
        name,
        origin: packOrigin(tags),
      })),
    })),
    pageDocuments(node, records),
  ];
  return documents.flatMap((d) => {
    const kind = existing.find((k) => k.collection === d.collection);
    const doc = kind?.items.find((item) => item.id === d.id);
    if (!kind || !doc || doc.origin === pack) return [];
    return [
      {
        key: `${d.collection}:${doc.id}`,
        kind: kind.one,
        name: doc.name,
        owner: doc.origin,
      },
    ];
  });
}

/** The plugins and pages a plugins pack would install, from its preview. */
export function previewPlugins(report: PackInstallReport): {
  plugins: string[];
  pages: string[];
} {
  const names = (value: unknown) =>
    Array.isArray(value)
      ? value
          .map((v) =>
            typeof v === "object" && v !== null ? (v as { name?: unknown }).name : null,
          )
          .filter((n): n is string => typeof n === "string")
      : [];
  const pages = (report.documents ?? [])
    .filter((d) => d.collection === "Page")
    .map((d) => d.name ?? d.id ?? "Page");
  return { plugins: names(report.installed_plugins), pages };
}

/** The folder on this node a pack's agents would work in, from its preview.
    An install reports one step per agent under the same name instead, which
    is not a review. */
export function folderAccessOf(
  report: PackInstallReport | null,
): PackFolderAccess | null {
  const roots = report?.host_tool_roots;
  return roots && !Array.isArray(roots) ? roots : null;
}

export function packAuthorityScope(
  report: PackInstallReport,
  refusal: string | null = null,
) {
  return JSON.stringify([
    report.digest,
    report.authority ?? [],
    folderAccessOf(report),
    refusal,
  ]);
}

export type PackReviewApproval = { request: PackReviewRequest; authority: string };

export function packReviewApproved(
  approval: PackReviewApproval | null,
  request: PackReviewRequest | null,
  authority: string | null,
): boolean {
  return (
    approval !== null &&
    approval.request === request &&
    approval.authority === authority
  );
}

/** Why a pack can't be installed, when reading it again would fail the same
    way: a pack built for an older Gents names fields this one doesn't know,
    a listed pack may have no version yet, and a link's pack may not be the
    one it names. Null for a failure that may pass, such as an unreachable
    registry. */
export function lastingReadFailure(error: string, cause?: unknown): string | null {
  if (/unknown field|manifest is not valid|is not a valid pack/.test(error))
    return "This pack was made for an older version of Gents, so it can't be installed. Its publisher needs to update it.";
  if (error.includes("has no published version"))
    return "This pack has no version to install yet.";
  if (refusalOf(cause) === "changed")
    return "This isn't the pack the link names: its digest is different, so it isn't offered.";
  return null;
}

/** Why a pack couldn't be read, in words. The installer's own words stay
    available as detail. */
export function readFailure(error: string, cause?: unknown): string {
  return lastingReadFailure(error, cause) ?? "Couldn't read this pack.";
}

/** Why an install stopped, as the review asks about it: the pack needs
    authority the person hasn't allowed, documents it would replace were
    edited, or the pack is not the one reviewed. Read from the install's
    typed refusal only. */
export function refusalOf(error: unknown): "authority" | "edited" | "changed" | null {
  switch (packInstallRefusal(error)?.class) {
    case "authority_required":
      return "authority";
    case "documents_edited":
      return "edited";
    case "digest_changed":
      return "changed";
    default:
      return null;
  }
}
