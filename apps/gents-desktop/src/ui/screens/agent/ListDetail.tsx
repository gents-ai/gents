import { Fragment, useRef, useState, type ReactNode } from "react";
import {
  ArrowLeft,
  ArrowUpRight,
  ChevronDown,
  EyeOff,
  Package,
  Plus,
  Trash2,
} from "lucide-react";
import { Badge } from "@gents/ui/components/badge";
import { Button } from "@gents/ui/components/button";
import { Input } from "@gents/ui/components/input";
import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@gents/ui/components/alert-dialog";
import { Checkbox } from "@gents/ui/components/checkbox";
import { FieldLegend, FieldRows, FieldSet } from "@gents/ui/components/field";
import { toast } from "sonner";
import { href, navigate, type Route } from "@/ui/lib/router";
import { isEnter } from "@/ui/screens/shortcutKeys";
import { Row } from "./rows";
import type { DeleteBlocker } from "./dependents";
import { toastFailure } from "@/ui/lib/failure";
import { SEARCH_FIELD } from "@/ui/lib/textAssist";

function RowLink({
  onOpen,
  href,
  className,
  children,
}: {
  onOpen?: () => void;
  href: string;
  className: string;
  children: ReactNode;
}) {
  return onOpen ? (
    <button type="button" onClick={onOpen} className={className}>
      {children}
    </button>
  ) : (
    <a href={href} className={className}>
      {children}
    </a>
  );
}

function ListItem({
  row: r,
  base,
  nested = false,
  compact = false,
  expanded,
  onToggle,
  inPackGroup = false,
}: {
  row: ListRow;
  base: Extract<Route, { name: "agent" }>;
  nested?: boolean;
  compact?: boolean;
  expanded?: boolean;
  onToggle?: () => void;
  /** under its pack's header, which already names the pack */
  inPackGroup?: boolean;
}) {
  const origin = inPackGroup ? null : packOrigin(r.tags);
  if (nested || compact) {
    return (
      <li
        className={`flex items-center hover:bg-accent ${nested ? "bg-background/40" : ""} ${r.hidden ? "opacity-75" : ""}`}
      >
        <RowLink
          onOpen={r.onOpen}
          href={r.href ?? href({ ...base, item: r.id })}
          className={`flex min-w-0 flex-1 items-center gap-2 py-1.5 text-left ${nested ? "pl-10" : "pl-4"}`}
        >
          {nested && (
            <span className="grid size-4 shrink-0 place-items-center">{r.icon}</span>
          )}
          <span className="truncate text-sm">{r.title}</span>
          {r.meta && (
            <span className="truncate text-xs text-muted-foreground">{r.meta}</span>
          )}
          {r.badge && (
            <Badge
              variant={r.badgeTone === "bad" ? "destructive" : "secondary"}
              className="ml-auto shrink-0"
            >
              {r.badge}
            </Badge>
          )}
        </RowLink>
        <div className="flex shrink-0 items-center gap-1 pr-3 pl-2">{r.trailing}</div>
      </li>
    );
  }
  return (
    <li className={`flex items-center hover:bg-accent ${r.hidden ? "opacity-75" : ""}`}>
      <RowLink
        onOpen={r.onOpen}
        href={r.href ?? href({ ...base, item: r.id })}
        className="grid min-w-0 flex-1 grid-cols-[auto_1fr_auto] items-center gap-4 py-3 pl-4 text-left"
      >
        <span className="grid size-8 place-items-center rounded-lg border border-border/60 bg-background">
          {r.icon ?? <span className="size-2 rounded-full bg-border" />}
        </span>
        <div className="min-w-0">
          <p className="flex min-w-0 items-baseline gap-2">
            <span className="truncate text-sm font-medium">{r.title}</span>
            {r.titleNote && (
              <span className="shrink-0 font-mono text-[10px] tracking-wider text-ink uppercase">
                {r.titleNote}
              </span>
            )}
          </p>
          {(r.meta || origin) && (
            <p
              className={`mt-0.5 truncate text-muted-foreground ${r.metaMono ? "font-mono text-[11px]" : "text-xs"}`}
            >
              {r.metaLeadToggles && onToggle && r.meta ? (
                <>
                  <button
                    type="button"
                    className="underline-offset-2 hover:text-foreground hover:underline"
                    onClick={(e) => {
                      e.preventDefault();
                      e.stopPropagation();
                      onToggle();
                    }}
                  >
                    {r.meta.split(" · ")[0]}
                  </button>
                  {r.meta.includes(" · ")
                    ? ` · ${r.meta.split(" · ").slice(1).join(" · ")}`
                    : ""}
                </>
              ) : (
                r.meta
              )}
              {origin ? `${r.meta ? " · " : ""}pack ${origin}` : ""}
            </p>
          )}
          {r.subtitle && (
            <p className="mt-0.5 truncate font-mono text-[11px] text-muted-foreground">
              {r.subtitle}
            </p>
          )}
        </div>
        {r.badge && (
          <Badge variant={r.badgeTone === "bad" ? "destructive" : "secondary"}>
            {r.badge}
          </Badge>
        )}
      </RowLink>
      <div className="flex shrink-0 items-center gap-1 pr-3 pl-2">
        {r.trailing}
        {expanded !== undefined && (
          <Button
            variant="quiet"
            size="icon-sm"
            aria-expanded={expanded}
            aria-label={
              expanded ? `Hide what ${r.title} serves` : `Show what ${r.title} serves`
            }
            onClick={onToggle}
          >
            <ChevronDown
              className={`transition-transform ${expanded ? "rotate-180" : ""}`}
            />
          </Button>
        )}
      </div>
    </li>
  );
}

const FILTER_AFTER = 8;
const NESTED_SHOWN = 5;

export type ListRow = {
  id: string;
  title: string;
  titleNote?: string;
  meta?: string;
  subtitle?: string;
  badge?: string;
  badgeTone?: "default" | "bad";
  metaMono?: boolean;
  icon?: ReactNode;
  trailing?: ReactNode;
  tags?: string[] | null;
  onOpen?: () => void;
  href?: string;
  children?: ListRow[];
  metaLeadToggles?: boolean;
  /** left out of the menus on this device: listed last, under a foldable
      Hidden group */
  hidden?: boolean;
};

/* which packs' groups the person opened (true) or folded (false) in a list,
   per section, kept on this device; a pack they never touched follows the
   list's default */
const groupsKey = (section: string) => `gents.config.packGroups.${section}`;
function loadGroupChoices(section: string): Record<string, boolean> {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(groupsKey(section)) ?? "{}");
    if (!saved || typeof saved !== "object" || Array.isArray(saved)) return {};
    return Object.fromEntries(
      Object.entries(saved).filter(
        (entry): entry is [string, boolean] => typeof entry[1] === "boolean",
      ),
    );
  } catch {
    return {};
  }
}
function saveGroupChoices(section: string, choices: Record<string, boolean>) {
  try {
    localStorage.setItem(groupsKey(section), JSON.stringify(choices));
  } catch {}
}

/** Which of a list's pack groups are open: the person's choice for a pack,
    else the list's default. */
export function usePackGroups(section: string) {
  const [choices, setChoices] = useState<Record<string, boolean>>(() =>
    loadGroupChoices(section),
  );
  return {
    isOpen: (pack: string, byDefault: boolean) => choices[pack] ?? byDefault,
    toggle: (pack: string, byDefault: boolean) =>
      setChoices((prev) => {
        const next = { ...prev, [pack]: !(prev[pack] ?? byDefault) };
        saveGroupChoices(section, next);
        return next;
      }),
  };
}

/** A list's entries as it shows them: the person's own, then each pack's
    under its name, in name order. */
export function splitByPack<T>(
  items: readonly T[],
  packOf: (item: T) => string | null | undefined,
): { own: T[]; packs: { pack: string; entries: T[] }[] } {
  const names = [
    ...new Set(items.map(packOf).filter((pack): pack is string => Boolean(pack))),
  ].sort();
  return {
    own: items.filter((item) => !packOf(item)),
    packs: names.map((pack) => ({
      pack,
      entries: items.filter((item) => packOf(item) === pack),
    })),
  };
}

/** A list's entries with each pack's under a foldable header that names the
    pack, counts its entries and links to Packs. */
export function PackGrouped<T>({
  section,
  items,
  packOf,
  packsHref,
  as = "li",
  forceOpen = false,
  startsOpen,
  children,
}: {
  /** what the folds are remembered under */
  section: string;
  items: readonly T[];
  packOf: (item: T) => string | null | undefined;
  /** where a header's Packs link leads: one place for every pack, or each
      pack's own from its entries, with no link where there is none */
  packsHref: string | ((entries: T[]) => string | null);
  /** the header's element, to suit the list it sits in */
  as?: "li" | "div";
  /** every group open whatever was chosen, as while searching */
  forceOpen?: boolean;
  /** a group that starts open even under the person's own entries */
  startsOpen?: (entries: T[]) => boolean;
  children: (item: T, inPackGroup: boolean) => ReactNode;
}) {
  const groups = usePackGroups(section);
  const { own, packs } = splitByPack(items, packOf);
  const Header = as;
  return (
    <>
      {own.map((item) => children(item, false))}
      {packs.map(({ pack, entries }) => {
        /* a pack's entries start folded under the person's own, so packs
           don't flood the list; with none of their own showing, the groups
           are the list, so they start open */
        const byDefault = own.length === 0 || Boolean(startsOpen?.(entries));
        const packs = typeof packsHref === "string" ? packsHref : packsHref(entries);
        const open = forceOpen || groups.isOpen(pack, byDefault);
        return (
          <Fragment key={`pack:${pack}`}>
            <Header className="flex items-center gap-2 bg-background/40 pr-4">
              <button
                type="button"
                aria-expanded={open}
                onClick={() => groups.toggle(pack, byDefault)}
                className="flex min-w-0 flex-1 items-center gap-2 py-2.5 pl-4 text-left text-xs text-muted-foreground hover:text-foreground"
              >
                <ChevronDown
                  aria-hidden
                  className={`size-3.5 shrink-0 transition-transform ${open ? "" : "-rotate-90"}`}
                />
                <Package aria-hidden className="size-3.5 shrink-0" />
                <span className="truncate font-medium text-foreground">{pack}</span>
                <span className="shrink-0">· {entries.length} from this pack</span>
              </button>
              {packs && (
                <a
                  href={packs}
                  className="inline-flex shrink-0 items-center gap-0.5 text-xs text-muted-foreground hover:text-foreground"
                >
                  Packs <ArrowUpRight aria-hidden className="size-3" />
                </a>
              )}
            </Header>
            {open && entries.map((item) => children(item, true))}
          </Fragment>
        );
      })}
    </>
  );
}

/** What a config list says when it has nothing, inside the list's surface. */
function EmptyRow({ children }: { children: ReactNode }) {
  return (
    <li className="px-4 py-8 text-center text-sm text-muted-foreground">{children}</li>
  );
}

/** An empty config list on its own: the same card a list shows when it has
    no entries, for pages that draw their lists another way. */
export function EmptyList({ children }: { children: ReactNode }) {
  return (
    <ul className="rounded-2xl border border-border/60 bg-raised">
      <EmptyRow>{children}</EmptyRow>
    </ul>
  );
}

const PACK_ORIGIN_PREFIX = "gents:pack:";
export function packOrigin(tags: string[] | null | undefined): string | null {
  const origins = (tags ?? [])
    .filter((tag) => tag.startsWith(PACK_ORIGIN_PREFIX))
    .map((tag) => tag.slice(PACK_ORIGIN_PREFIX.length))
    .filter(Boolean);
  return origins.length === 1 ? origins[0] : null;
}

export function ListDetail({
  base,
  item,
  rows,
  onCreate,
  createLabel,
  empty,
  detail,
  back,
  toolbar,
  createMenu,
  compact = false,
}: {
  base: Extract<Route, { name: "agent" }>;
  item?: string;
  rows: ListRow[];
  onCreate?: () => void | Promise<void>;
  createLabel: string;
  empty: ReactNode;
  detail: (id: string) => ReactNode;
  back?: { route: Route; label: string };
  toolbar?: (id: string) => ReactNode;
  createMenu?: ReactNode;
  compact?: boolean;
}) {
  const creatingRef = useRef(false);
  const [creating, setCreating] = useState(false);
  const [query, setQuery] = useState("");
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set());
  const [allNested, setAllNested] = useState<Set<string>>(() => new Set());
  const hiddenGroup = usePackGroups(`${base.section}.hidden`);

  const create = async () => {
    if (!onCreate || creatingRef.current) return;
    creatingRef.current = true;
    setCreating(true);
    try {
      await onCreate();
    } catch (error) {
      toastFailure("create it", error);
    } finally {
      creatingRef.current = false;
      setCreating(false);
    }
  };
  if (item && rows.some((r) => r.id === item)) {
    return (
      <div>
        <div className="mb-6 flex items-center justify-between gap-3">
          <a
            href={href(back?.route ?? { ...base, item: undefined })}
            className="inline-flex items-center gap-1 text-sm text-muted-foreground hover:text-foreground"
          >
            <ArrowLeft className="size-3.5" /> {back?.label ?? "Back"}
          </a>
          {toolbar?.(item)}
        </div>
        {detail(item)}
      </div>
    );
  }
  const filterable = rows.length > FILTER_AFTER;
  const q = query.trim().toLowerCase();
  /* a search matches an entry's own words or the name of the pack it came
     from, so typing a pack's name brings up its group */
  const shown = rows.filter(
    (r) =>
      !filterable ||
      !q ||
      [r.title, r.titleNote, r.meta, r.badge, packOrigin(r.tags)].some((t) =>
        t?.toLowerCase().includes(q),
      ),
  );
  const hiddenRows = shown.filter((r) => r.hidden);
  const hiddenOpen = Boolean(q) || hiddenGroup.isOpen("hidden", false);
  const renderRow = (r: ListRow, inPackGroup: boolean) => (
    <Fragment key={r.id}>
      <ListItem
        row={r}
        base={base}
        compact={compact}
        inPackGroup={inPackGroup}
        expanded={r.children ? expanded.has(r.id) : undefined}
        onToggle={() =>
          setExpanded((prev) => {
            const next = new Set(prev);
            if (next.has(r.id)) next.delete(r.id);
            else next.add(r.id);
            return next;
          })
        }
      />
      {expanded.has(r.id) &&
        (allNested.has(r.id) || (r.children?.length ?? 0) <= NESTED_SHOWN + 1
          ? r.children
          : r.children?.slice(0, NESTED_SHOWN)
        )?.map((c) => <ListItem key={c.id} row={c} base={base} nested />)}
      {expanded.has(r.id) &&
        !allNested.has(r.id) &&
        (r.children?.length ?? 0) > NESTED_SHOWN + 1 && (
          <ListItem
            base={base}
            nested
            row={{
              id: `${r.id}:more`,
              title: `Show ${(r.children?.length ?? 0) - NESTED_SHOWN} more`,
              onOpen: () => setAllNested((prev) => new Set(prev).add(r.id)),
            }}
          />
        )}
    </Fragment>
  );
  return (
    <div>
      {(onCreate || createMenu || filterable) && (
        <div className="mb-6 flex flex-wrap items-center gap-3">
          {filterable && (
            <Input
              {...SEARCH_FIELD}
              type="search"
              aria-label="Filter the list"
              placeholder={`Filter ${rows.length}`}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              className="w-72 max-md:w-full"
            />
          )}
          {createMenu && <div className="ml-auto">{createMenu}</div>}
          {onCreate && (
            <Button
              className="ml-auto"
              variant="outline"
              disabled={creating}
              onClick={create}
              data-readonly-hide=""
            >
              <Plus /> {creating ? "Creating…" : createLabel}
            </Button>
          )}
        </div>
      )}
      <ul className="divide-y divide-border/60 rounded-2xl border border-border/60 bg-raised">
        {/* your own entries first, then each pack's under its name, foldable;
            a search shows every match, folded or not */}
        <PackGrouped
          section={base.section}
          items={shown.filter((r) => !r.hidden)}
          packOf={(r) => packOrigin(r.tags)}
          packsHref={href({ ...base, section: "packs", item: undefined })}
          forceOpen={Boolean(q)}
        >
          {renderRow}
        </PackGrouped>
        {/* what this device leaves out of the menus, last and folded */}
        {hiddenRows.length > 0 && (
          <>
            <li className="flex items-center bg-background/40 pr-4">
              <button
                type="button"
                aria-expanded={hiddenOpen}
                onClick={() => hiddenGroup.toggle("hidden", false)}
                className="flex min-w-0 flex-1 items-center gap-2 py-2.5 pl-4 text-left text-xs text-muted-foreground hover:text-foreground"
              >
                <ChevronDown
                  aria-hidden
                  className={`size-3.5 shrink-0 transition-transform ${hiddenOpen ? "" : "-rotate-90"}`}
                />
                <EyeOff aria-hidden className="size-3.5 shrink-0" />
                <span className="truncate font-medium text-foreground">Hidden</span>
                <span className="shrink-0">· {hiddenRows.length}</span>
              </button>
            </li>
            {hiddenOpen && hiddenRows.map((r) => renderRow(r, false))}
          </>
        )}
        {rows.length === 0 && <EmptyRow>{empty}</EmptyRow>}
        {rows.length > 0 && shown.length === 0 && (
          <li className="px-4 py-8 text-center text-sm text-muted-foreground">
            {q ? `Nothing matches “${query.trim()}”.` : "Nothing matches."}
          </li>
        )}
      </ul>
      {filterable && q && shown.length > 0 && (
        <p className="mt-2 text-xs text-muted-foreground">
          {shown.length} of {rows.length}
        </p>
      )}
    </div>
  );
}

export const NOUNS: Record<string, string> = {
  agents: "agent",
  contexts: "context",
  skills: "skill",
  inference: "backend",
  profiles: "inference profile",
  tools: "Tools document",
  "tool-services": "tool service",
  tasks: "task",
  schedules: "schedule",
  "event-sources": "event source",
  triggers: "trigger",
  automations: "automation",
};

export function ConfirmDelete({
  label,
  noun,
  open,
  onOpenChange,
  onDelete,
  after,
  warning,
  blocked,
  companion,
}: {
  label: string;
  noun: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onDelete: () => Promise<unknown>;
  after?: Route;
  warning?: string;
  blocked?: DeleteBlocker;
  companion?: { label: string; onDelete: () => Promise<unknown> };
}) {
  const [typed, setTyped] = useState("");
  const [deleting, setDeleting] = useState(false);
  const [alsoDelete, setAlsoDelete] = useState(true);
  const confirmed = typed.trim() === label.trim();
  const close = (next: boolean) => {
    if (deleting) return;
    onOpenChange(next);
    if (!next) {
      setTyped("");
      setAlsoDelete(true);
    }
  };
  async function remove() {
    if (blocked || !confirmed || deleting) return;
    setDeleting(true);
    try {
      await onDelete();
      const withCompanion = companion !== undefined && alsoDelete;
      if (withCompanion) await companion.onDelete();
      toast(
        withCompanion
          ? `Deleted ${label} and ${companion.label.replace(/^Also delete /, "")}`
          : `Deleted ${label}`,
      );
      setTyped("");
      onOpenChange(false);
      if (after) navigate(after);
    } catch (error) {
      toastFailure(`delete ${label}`, error);
    } finally {
      setDeleting(false);
    }
  }
  return (
    <AlertDialog open={open} onOpenChange={close}>
      <AlertDialogContent>
        {blocked ? (
          <>
            <AlertDialogHeader>
              <AlertDialogTitle>Can’t delete {label}</AlertDialogTitle>
              <AlertDialogDescription>{blocked.summary}</AlertDialogDescription>
            </AlertDialogHeader>
            {blocked.items.length > 0 && (
              <ul className="max-h-48 list-disc space-y-1 overflow-y-auto pl-5 text-sm">
                {blocked.items.map((dep) => (
                  <li key={dep.key}>
                    {dep.href ? (
                      <a
                        href={dep.href}
                        onClick={() => close(false)}
                        className="underline underline-offset-2 hover:text-foreground"
                      >
                        {dep.label}
                      </a>
                    ) : (
                      dep.label
                    )}
                  </li>
                ))}
              </ul>
            )}
            <AlertDialogFooter>
              <AlertDialogCancel>Close</AlertDialogCancel>
            </AlertDialogFooter>
          </>
        ) : (
          <>
            <AlertDialogHeader>
              <AlertDialogTitle>Delete {label}?</AlertDialogTitle>
              <AlertDialogDescription>
                This removes the {noun} for good.{warning ? ` ${warning}` : ""} To
                confirm, type its name:{" "}
                <span className="font-medium text-foreground">{label}</span>
              </AlertDialogDescription>
            </AlertDialogHeader>
            <Input
              autoFocus
              aria-label={`Type ${label} to confirm`}
              value={typed}
              onChange={(e) => setTyped(e.target.value)}
              onKeyDown={(e) => {
                if (isEnter(e)) void remove();
              }}
            />
            {companion && (
              <label className="flex items-center gap-2 text-sm">
                <Checkbox
                  checked={alsoDelete}
                  onCheckedChange={(v) => setAlsoDelete(Boolean(v))}
                />
                {companion.label}
              </label>
            )}
            <AlertDialogFooter>
              <AlertDialogCancel>Cancel</AlertDialogCancel>
              <Button
                variant="destructive"
                disabled={!confirmed || deleting}
                onClick={() => void remove()}
              >
                {deleting ? "Deleting…" : `Delete ${noun}`}
              </Button>
            </AlertDialogFooter>
          </>
        )}
      </AlertDialogContent>
    </AlertDialog>
  );
}

export function DeleteButton({
  label,
  onDelete,
  base,
  noun = NOUNS[base.section] ?? "item",
  after,
  warning,
  blocked,
  companion,
}: {
  label: string;
  onDelete: () => Promise<unknown>;
  base: Extract<Route, { name: "agent" }>;
  noun?: string;
  after?: Route;
  warning?: string;
  blocked?: DeleteBlocker;
  companion?: { label: string; onDelete: () => Promise<unknown> };
}) {
  const [open, setOpen] = useState(false);
  return (
    <FieldSet className="mt-12 mb-8" data-testid="danger-zone" data-readonly-hide="">
      <FieldLegend variant="eyebrow">Danger zone</FieldLegend>
      <FieldRows className="ring-destructive/25 dark:ring-destructive/30">
        <Row
          label={`Delete this ${noun}`}
          description="Removes it for good. This cannot be undone."
        >
          <Button
            variant="outline"
            className="text-destructive hover:text-destructive"
            onClick={() => setOpen(true)}
          >
            <Trash2 /> Delete {noun}
          </Button>
        </Row>
      </FieldRows>
      <ConfirmDelete
        label={label}
        noun={noun}
        open={open}
        onOpenChange={setOpen}
        onDelete={onDelete}
        after={after ?? { ...base, item: undefined }}
        warning={warning}
        blocked={blocked}
        companion={companion}
      />
    </FieldSet>
  );
}
