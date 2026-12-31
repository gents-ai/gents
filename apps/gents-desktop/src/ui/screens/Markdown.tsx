import {
  isValidElement,
  memo,
  useMemo,
  useRef,
  type ComponentProps,
  type ReactNode,
} from "react";
import ReactMarkdown, { defaultUrlTransform } from "react-markdown";
import remarkGfm from "remark-gfm";
import { Check, Copy } from "lucide-react";
import { Button } from "@gents/ui/components/button";
import { useCopied } from "@/ui/lib/clipboard";
import { ContribBoundary } from "@/ui/contrib/react/boundary";
import { useContributions } from "@/ui/contrib/react/use-contributions";
import { isAppLink } from "@/ui/lib/links";
import {
  parseTranscriptDirective,
  resolveDirective,
  type ParsedTranscriptDirective,
} from "@/ui/contrib/directives";
import {
  TRANSCRIPT_DIRECTIVE_AREA,
  type TranscriptDirectiveContribution,
} from "@/ui/contrib/types";

function language(children: ReactNode) {
  if (!isValidElement<{ className?: string }>(children)) return null;
  return /language-([\w+-]+)/.exec(children.props.className ?? "")?.[1] ?? null;
}

export function CopyButton({
  getText,
  className,
}: {
  getText: () => string;
  className?: string;
}) {
  const { copied, copy } = useCopied();
  return (
    <Button
      variant="quiet"
      size="icon-xs"
      className={className}
      aria-label="Copy"
      onClick={() => copy(getText())}
    >
      {copied ? <Check /> : <Copy />}
    </Button>
  );
}

function CodeBlock({ children }: { children?: ReactNode }) {
  const pre = useRef<HTMLPreElement>(null);
  const lang = language(children);
  return (
    <div className="relative">
      <div className="absolute top-1 right-1 flex items-center gap-1">
        {lang && (
          <span className="font-mono text-[10px] text-muted-foreground">{lang}</span>
        )}
        <CopyButton getText={() => pre.current?.textContent ?? ""} />
      </div>
      <pre ref={pre}>{children}</pre>
    </div>
  );
}

function Table({ children }: { children?: ReactNode }) {
  return (
    <div data-slot="reply-table" className="max-w-full overflow-x-auto">
      <table dir="auto">{children}</table>
    </div>
  );
}

/* the plain text of a paragraph's children, for the directive check: a
   directive is a bare `::name{...}` line with no inline markup, so anything
   but text nodes means it is not one */
function paragraphText(children: ReactNode): string | null {
  const parts: string[] = [];
  for (const child of Array.isArray(children) ? children : [children]) {
    if (typeof child === "string") parts.push(child);
    else if (child === null || child === undefined || typeof child === "boolean")
      continue;
    else return null;
  }
  return parts.join("");
}

/* only a paragraph shaped like a directive subscribes to the area: a long
   reply has hundreds of paragraphs and one toggle would re-render them all */
function Paragraph({ children }: { children?: ReactNode }) {
  const text = paragraphText(children);
  const directive = text ? parseTranscriptDirective(text) : null;
  if (!directive) return <p>{children}</p>;
  return <DirectiveParagraph directive={directive}>{children}</DirectiveParagraph>;
}

/* claimed: the plugin's component inside its own boundary; unclaimed: the
   prose it was. The `streaming` flag is unknown here, so a directive is
   rendered as settled. Subscribing means a plugin enabled after the message
   rendered claims its directives without a re-mount. */
function DirectiveParagraph({
  directive,
  children,
}: {
  directive: ParsedTranscriptDirective;
  children?: ReactNode;
}) {
  const area = useContributions(TRANSCRIPT_DIRECTIVE_AREA);
  const claimed = resolveDirective(directive.name, area);
  if (!claimed) return <p>{children}</p>;
  return (
    <ContribBoundary id={`directive:${directive.name}`} variant="chip">
      <DirectiveRender claimed={claimed} directive={directive} />
    </ContribBoundary>
  );
}

function DirectiveRender({
  claimed,
  directive,
}: {
  claimed: TranscriptDirectiveContribution;
  directive: ParsedTranscriptDirective;
}) {
  return (
    <div data-testid="transcript-directive" data-directive={directive.name}>
      {claimed.render({
        attrs: directive.attrs,
        source: directive.source,
        streaming: false,
      })}
    </div>
  );
}

type MdNode = {
  type: string;
  value?: string;
  children?: MdNode[];
  position?: { start: { offset?: number } };
};

function softBreaks(node: MdNode) {
  if (!node.children) return;
  node.children = node.children.flatMap((child) => {
    if (child.type !== "text" || !child.value?.includes("\n")) {
      softBreaks(child);
      return [child];
    }
    return child.value
      .split("\n")
      .flatMap((value, i) =>
        i === 0
          ? [{ type: "text", value }]
          : [{ type: "break" }, { type: "text", value }],
      );
  });
}
const remarkSoftBreaks = () => softBreaks;

/* the default drops every scheme it doesn't know; a gents: link only
   navigates, through the router's click handling */
const urlTransform = (url: string) => (isAppLink(url) ? url : defaultUrlTransform(url));

const PLUGINS = [remarkGfm];
const PLUGINS_WITH_BREAKS = [remarkGfm, remarkSoftBreaks];
/* a list's marks and indent stand on the side its text starts from */
const List = ({ className, children }: ComponentProps<"ul">) => (
  <ul dir="auto" className={className}>
    {children}
  </ul>
);
const NumberedList = ({ className, start, children }: ComponentProps<"ol">) => (
  <ol dir="auto" className={className} start={start}>
    {children}
  </ol>
);

const COMPONENTS = { pre: CodeBlock, table: Table, ul: List, ol: NumberedList };
const COMPONENTS_WITH_DIRECTIVES = { ...COMPONENTS, p: Paragraph };

/* Only restart at a root paragraph that remark already found after a blank
   line, keeping its first unindented letter: the blocks before it are closed.
   Reference and footnote definitions can affect earlier blocks. A leading BOM
   changes remark's source offsets. In either case parse the whole reply. */
function streamInput() {
  let saved: { throughLetter: string; blocks: MdNode[] } | undefined;
  return (text: string) => {
    if (text.includes("]:") || text.startsWith("\uFEFF")) return null;
    const prefix = saved && text.startsWith(saved.throughLetter) ? saved : undefined;
    const offset = prefix ? prefix.throughLetter.length - 1 : 0;
    const join = () => (root: MdNode) => {
      if (!root.children) return;
      const last = root.children[root.children.length - 1];
      if (prefix) root.children = [...prefix.blocks, ...root.children];
      const start = last?.position?.start.offset;
      if (last?.type !== "paragraph" || !start) return;
      const at = offset + start;
      if (text.slice(at - 2, at) === "\n\n" && /[a-zA-Z]/.test(text[at]!))
        saved = {
          throughLetter: text.slice(0, at + 1),
          blocks: root.children.slice(0, -1),
        };
    };
    return { children: text.slice(offset), remarkPlugins: [remarkGfm, join] };
  };
}

const MAX_MARKDOWN_CACHE = 256;
const MAX_MARKDOWN_CACHE_CHARS = 256_000;
const MAX_MARKDOWN_CACHE_ENTRY_CHARS = 16_384;
const markdownCache = new Map<string, { node: ReactNode; chars: number }>();
let markdownCacheChars = 0;

function cachedMarkdown(
  children: string,
  breaks: boolean,
  directives: boolean,
): ReactNode {
  if (children.length > MAX_MARKDOWN_CACHE_ENTRY_CHARS) {
    return ReactMarkdown({
      remarkPlugins: breaks ? PLUGINS_WITH_BREAKS : PLUGINS,
      components: directives ? COMPONENTS_WITH_DIRECTIVES : COMPONENTS,
      urlTransform,
      children,
    });
  }
  const key = `${breaks ? 1 : 0}:${directives ? 1 : 0}:${children}`;
  const hit = markdownCache.get(key);
  if (hit !== undefined) {
    markdownCache.delete(key);
    markdownCache.set(key, hit);
    return hit.node;
  }
  const rendered = ReactMarkdown({
    remarkPlugins: breaks ? PLUGINS_WITH_BREAKS : PLUGINS,
    components: directives ? COMPONENTS_WITH_DIRECTIVES : COMPONENTS,
    urlTransform,
    children,
  });
  const chars = children.length;
  while (
    markdownCache.size >= MAX_MARKDOWN_CACHE ||
    (markdownCache.size > 0 && markdownCacheChars + chars > MAX_MARKDOWN_CACHE_CHARS)
  ) {
    const oldest = markdownCache.entries().next().value;
    if (!oldest) break;
    markdownCache.delete(oldest[0]);
    markdownCacheChars -= oldest[1].chars;
  }
  markdownCache.set(key, { node: rendered, chars });
  markdownCacheChars += chars;
  return rendered;
}

export const Markdown = memo(function Markdown({
  children,
  breaks = false,
  directives = false,
  streamKey,
  partial = false,
}: {
  children: string;
  streamKey?: string;
  partial?: boolean;
  breaks?: boolean;
  /** render `::name{…}` paragraphs through the plugins that claim them.
      Only for the model's own replies in this session: a reasoning trace is
      not the model addressing this UI, and a plugin must not be reachable
      from text a third party put there. */
  directives?: boolean;
}) {
  const stream = useMemo(
    () => (streamKey === undefined || breaks ? null : streamInput()),
    [streamKey, breaks],
  );
  const input = partial && stream ? stream(children) : null;
  if (!partial && streamKey === undefined)
    return cachedMarkdown(children, breaks, directives);
  return (
    <ReactMarkdown
      remarkPlugins={input?.remarkPlugins ?? (breaks ? PLUGINS_WITH_BREAKS : PLUGINS)}
      components={directives ? COMPONENTS_WITH_DIRECTIVES : COMPONENTS}
      urlTransform={urlTransform}
    >
      {input?.children ?? children}
    </ReactMarkdown>
  );
});

const NO_ELEMENTS: string[] = [];

/** Markdown's words alone, without its marks, links or pictures. */
export const MarkdownWords = memo(function MarkdownWords({
  children,
}: {
  children: string;
}) {
  return (
    <ReactMarkdown
      remarkPlugins={PLUGINS}
      allowedElements={NO_ELEMENTS}
      unwrapDisallowed
    >
      {children}
    </ReactMarkdown>
  );
});
