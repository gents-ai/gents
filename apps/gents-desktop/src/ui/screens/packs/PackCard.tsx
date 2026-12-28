import type { ReactNode } from "react";
import { ChevronDown, Download, MoreHorizontal } from "lucide-react";
import { Button } from "@gents/ui/components/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@gents/ui/components/dropdown-menu";
import type {
  PackAuthorityAsk,
  PackFolderAccess,
} from "@source-inc/gents-desktop-client";
import { navigate } from "@/ui/lib/router";
import { Skeleton } from "@gents/ui/components/skeleton";
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@gents/ui/components/collapsible";
import { cn } from "@gents/ui/lib/utils";
import { namespaceOf, shortName } from "./model";

/** what a pack adds, as quiet chips */
export function Chips({ items }: { items: readonly string[] }) {
  if (!items.length) return null;
  return (
    <span className="flex flex-wrap gap-1">
      {items.map((item) => (
        <span
          key={item}
          className="rounded-full bg-muted px-2 py-0.5 text-[11px] text-muted-foreground"
        >
          {item}
        </span>
      ))}
    </span>
  );
}

/* the row is as wide as the page's heading and its text starts where the
   heading's does; only its hover reaches past the edges, so it has room */
export const HOVER_OUT =
  "isolate before:pointer-events-none before:absolute before:inset-y-0 before:-inset-x-3 before:-z-10 before:rounded-lg before:transition-colors";
export const CARD = `group/row relative flex min-w-0 items-center gap-3 py-2.5 text-left ${HOVER_OUT} hover:before:bg-accent has-[a:focus-visible]:before:ring-2 has-[a:focus-visible]:before:ring-ring/50`;

/** Rows shaped like packs while the list is read, so it doesn't jump when
    they arrive. */
export function PackRowsLoading({ label, rows = 3 }: { label: string; rows?: number }) {
  return (
    <ul aria-label={label} aria-busy="true" className="divide-y divide-border/60">
      {Array.from({ length: rows }, (_, i) => (
        <li key={i} className="flex items-center gap-3 px-3 py-2.5">
          <span className="grid flex-1 gap-1.5">
            <Skeleton className="h-3.5 w-40 max-w-full" />
            <Skeleton className="h-3 w-72 max-w-full" />
          </span>
          <Skeleton className="h-3 w-12" />
        </li>
      ))}
    </ul>
  );
}

const compact = new Intl.NumberFormat(undefined, { notation: "compact" });

/** A pack's keywords and how often it's been downloaded, as the registry
    list in the configuration shows them. */
export function PackMeta({
  keywords,
  downloads,
  className,
}: {
  keywords: readonly string[];
  downloads: number | null;
  className?: string;
}) {
  if (!keywords.length && downloads === null) return null;
  return (
    <span className={cn("flex flex-wrap items-center gap-1.5", className)}>
      {keywords.map((word) => (
        <span
          key={word}
          className="rounded-md bg-muted px-1.5 py-0.5 text-xs text-muted-foreground"
        >
          {word}
        </span>
      ))}
      {downloads !== null && (
        <span
          title={`${downloads.toLocaleString()} downloads`}
          className="grid w-12 grid-cols-[auto_1fr] items-center gap-1 text-xs text-muted-foreground tabular-nums"
        >
          <Download aria-hidden className="size-3" />
          <span className="text-right">
            <span className="sr-only">Downloads: </span>
            {compact.format(downloads)}
          </span>
        </span>
      )}
    </span>
  );
}

/** The quiet row that ends a list with more to show: Show more, or
    Browse the registry. */
export function MoreRow({
  children,
  onClick,
}: {
  children: ReactNode;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={`relative flex cursor-pointer items-center gap-1.5 py-2.5 text-left text-sm text-muted-foreground transition-colors outline-none hover:text-foreground ${HOVER_OUT} hover:before:bg-accent focus-visible:before:ring-2 focus-visible:before:ring-ring/50`}
    >
      {children}
      <ChevronDown aria-hidden className="size-3.5" />
    </button>
  );
}

/** A list of packs, divided like the sessions list. */
export function PackList({ label, children }: { label?: string; children: ReactNode }) {
  return (
    <ul aria-label={label} className="divide-y divide-border/60">
      {children}
    </ul>
  );
}

/** One pack as a row of the list: its name and namespace, a line
    about it, what it adds and how it stands. The name is a link stretched
    over the row, so the whole row opens the pack while `action` stays its
    own control. */
export function PackCard({
  pack,
  to,
  description,
  adds,
  status,
  warn = false,
  action,
  menu,
  meta,
  badge,
  statusClassName,
}: {
  pack: string;
  to: string;
  description: string | null;
  adds: readonly string[];
  status: ReactNode;
  warn?: boolean;
  action?: ReactNode;
  /** the row's menu, shown while it's pointed at or open */
  menu?: ReactNode;
  /** what the registry says of it at a glance, where there's room */
  meta?: ReactNode;
  /** a word beside its name, such as Yours */
  badge?: ReactNode;
  /** the status column's width, where every row's should line up */
  statusClassName?: string;
}) {
  const namespace = namespaceOf(pack);
  return (
    <li className={CARD} data-testid="pack-card">
      <span className="grid min-w-0 flex-1 gap-0.5">
        <span className="flex min-w-0 items-baseline gap-2">
          <a
            href={to}
            className="truncate text-sm outline-none after:absolute after:inset-0 after:rounded-lg"
          >
            {shortName(pack)}
          </a>
          {namespace && (
            <span className="shrink-0 text-xs text-muted-foreground">{namespace}</span>
          )}
          {badge && (
            <span className="shrink-0 rounded-md bg-muted px-1.5 py-px text-[11px] text-muted-foreground">
              {badge}
            </span>
          )}
        </span>
        <span className="truncate text-xs text-muted-foreground">
          {description ?? adds.join(" · ")}
        </span>
      </span>
      {description && adds.length > 0 && (
        <span className="hidden shrink-0 md:block">
          <Chips items={adds} />
        </span>
      )}
      {meta && <span className="hidden shrink-0 lg:block">{meta}</span>}
      <span
        className={cn(
          "max-w-48 min-w-10 shrink-0 truncate text-right text-xs tabular-nums",
          warn ? "text-warning" : "text-muted-foreground",
          statusClassName,
        )}
      >
        {status}
      </span>
      {action && (
        <span className="relative z-10 flex min-w-20 shrink-0 justify-end">
          {action}
        </span>
      )}
      {menu && (
        <span className="relative z-10 shrink-0 opacity-0 group-hover/row:opacity-100 focus-within:opacity-100 has-[[data-popup-open]]:opacity-100 [@media(hover:none)]:opacity-100">
          {menu}
        </span>
      )}
    </li>
  );
}

/** a section of the page: a quiet heading over its content */
export function Section({
  title,
  action,
  children,
}: {
  title: string;
  action?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section aria-label={title} className="grid gap-3">
      <div className="flex items-center gap-2">
        <h2 className="flex-1 font-mono text-[11px] tracking-wide text-muted-foreground uppercase">
          {title}
        </h2>
        {action}
      </div>
      {children}
    </section>
  );
}

/** A pack's ⋯ menu: in a list, Open first; then what can be done to it from
    here. */
export function PackMenu({
  pack,
  busy,
  items,
  opens = false,
}: {
  pack: string;
  busy: boolean;
  items: { label: string; run: () => void; destructive?: boolean }[];
  opens?: boolean;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={`More for ${pack}`}
            className="text-muted-foreground"
          />
        }
      >
        <MoreHorizontal />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-44">
        {opens && (
          <DropdownMenuItem onClick={() => navigate({ name: "packs", item: pack })}>
            Open
          </DropdownMenuItem>
        )}
        {items.map((item) => (
          <DropdownMenuItem
            key={item.label}
            disabled={busy}
            variant={item.destructive ? "destructive" : undefined}
            onClick={item.run}
          >
            {item.label}
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

/** what each plugin of a pack asks to be allowed, one plugin to a row */
export function AccessAsks({ asks }: { asks: readonly PackAuthorityAsk[] }) {
  return (
    <ul className="grid gap-1 text-sm">
      {asks.map((ask) => (
        <li key={ask.plugin}>
          <span className="font-medium">{ask.plugin}</span>{" "}
          <span className="text-muted-foreground">{ask.asks}</span>
        </li>
      ))}
    </ul>
  );
}

/** the folder a pack's agents would work in, one agent to a row */
export function FolderAccess({ access }: { access: PackFolderAccess }) {
  const detail = (verb: string) => `${verb} file and shell tools in ${access.root}`;
  return (
    <ul className="grid gap-1 text-sm" aria-label="Folder access">
      {access.agents.length > 0 ? (
        access.agents.map((agent) => (
          <li key={agent}>
            <span className="font-medium">{agent}</span>{" "}
            <span className="wrap-break-word text-muted-foreground">
              {detail("uses its")}
            </span>
          </li>
        ))
      ) : (
        <li>
          <span className="font-medium">The agents it adds</span>{" "}
          <span className="wrap-break-word text-muted-foreground">
            {detail("use their")}
          </span>
        </li>
      )}
    </ul>
  );
}

/** the installer's own words, folded away */
export function ErrorDetail({ error }: { error: string }) {
  return (
    <Collapsible className="group/detail">
      <CollapsibleTrigger className="inline-flex cursor-pointer items-center gap-1 text-xs text-muted-foreground hover:text-foreground">
        Details
        <ChevronDown className="size-3 transition-transform duration-150 group-data-open/detail:rotate-180 motion-reduce:transition-none" />
      </CollapsibleTrigger>
      <CollapsibleContent>
        <p className="mt-1 max-h-32 overflow-y-auto text-xs wrap-anywhere whitespace-pre-wrap text-muted-foreground select-text">
          {error}
        </p>
      </CollapsibleContent>
    </Collapsible>
  );
}
