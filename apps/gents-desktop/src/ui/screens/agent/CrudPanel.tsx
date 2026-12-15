import { Fragment, useState, type ReactNode } from "react";
import { ArrowLeft } from "lucide-react";
import type { NodeView } from "../../../hooks/fleetStore";
import { leave, navigate, replace, type Route } from "@/lib/router";
import { NEW_ITEM } from "./draftItems";
import { ListDetail, type ListRow } from "./ListDetail";

type SectionRoute = Extract<Route, { name: "agent" }>;

export type ItemDraft = { onSaved: (id: string) => void; onCancel: () => void };

export const sectionRoute = (nodeDid: string, section: string): SectionRoute => ({
  name: "agent",
  nodeDid,
  section,
});

export function NewItemPage<T>({
  base,
  back,
  fresh,
  children,
}: {
  base: SectionRoute;
  back: string;
  fresh: () => T;
  children: (entry: T, draft: ItemDraft) => ReactNode;
}) {
  const here = { ...base, item: NEW_ITEM };
  const close = () => leave(here, base);
  const [entry] = useState(fresh);
  const [draft] = useState<ItemDraft>(() => ({
    onSaved: (id) => replace(here, { ...base, item: id }),
    onCancel: close,
  }));
  return (
    <div data-testid="new-item-page">
      <div className="mb-6 flex items-center justify-between gap-3">
        <button
          type="button"
          onClick={close}
          className="inline-flex items-center gap-1 text-sm text-muted-foreground hover:text-foreground"
        >
          <ArrowLeft className="size-3.5" /> {back}
        </button>
      </div>
      {children(entry, draft)}
    </div>
  );
}

/** A section listing one kind of configuration document, each opening its
    editor, and the page that makes a new one; a saved entry always wins over
    the new page, even if another writer used its id. */
export function CrudPanel<T>({
  deployment,
  section,
  item,
  entries,
  idOf,
  row,
  createLabel,
  empty,
  back,
  fresh,
  editor,
}: {
  deployment: NodeView;
  section: string;
  item?: string;
  entries: readonly T[];
  idOf: (entry: T) => string;
  row: (entry: T, base: SectionRoute) => Omit<ListRow, "id">;
  createLabel: string;
  empty: ReactNode;
  back: string;
  fresh: () => NoInfer<T>;
  editor: (entry: T, draft?: ItemDraft) => ReactNode;
}) {
  const base = sectionRoute(deployment.nodeDid, section);
  if (item === NEW_ITEM && !entries.some((entry) => idOf(entry) === NEW_ITEM))
    return (
      <NewItemPage key={deployment.nodeDid} base={base} back={back} fresh={fresh}>
        {editor}
      </NewItemPage>
    );
  return (
    <ListDetail
      base={base}
      item={item}
      rows={entries.map((entry) => ({ id: idOf(entry), ...row(entry, base) }))}
      createLabel={createLabel}
      empty={empty}
      onCreate={() => navigate({ ...base, item: NEW_ITEM })}
      detail={(id) => (
        <Fragment key={id}>
          {editor(entries.find((entry) => idOf(entry) === id)!)}
        </Fragment>
      )}
    />
  );
}
