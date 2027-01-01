/* What the bridge answers about UX pages: the inventory on the selected node
   and one page's module. */

/** What a page declares it may contribute; the host refuses the rest. */
export interface UxDeclaredContributions {
  areas: string[];
  directives: string[];
}

export interface UxPluginListing {
  /** `page/<page_id>` for a page document on the selected node */
  id: string;
  door: "dev" | "pack" | "document";
  file: string;
  /** the pack that installed the page, when one did */
  pack?: string | null;
  description?: string | null;
  contributes?: UxDeclaredContributions | null;
  defaultEnabled?: boolean | null;
  /** host capabilities declared on the page document (e.g. `["eval"]`) */
  capabilities?: string[] | null;
  /** a page document's content digest: a changed digest triggers reload */
  digest?: string | null;
}

export interface UxPluginInventory {
  plugins: UxPluginListing[];
  pagesError?: string | null;
}

export interface UxPluginSource {
  source: string;
  css?: string | null;
  digest: string;
}

/** one data call a plugin's page makes: a declared tool of a declared
    surface on a node, under the calling plugin's listing */
export interface UxDataCallRequest {
  ux: string;
  nodeDid: string;
  surface: string;
  tool: string;
  args?: Record<string, unknown>;
}

export interface UxDataCallResult {
  kind: "query" | "create" | "upsert" | "update" | "delete";
  output: unknown;
}

export interface UxDataSurfacesRequest {
  ux: string;
  nodeDid: string;
}
