/* Each message uses this computer's picked path as the tools' working folder,
   or a session's last one on this computer; with none, the agent's own
   folder applies. */
import { useId } from "react";
import { ChevronDown, FolderClosed, TriangleAlert } from "lucide-react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@gents/ui/components/dropdown-menu";
import { useApp } from "@/ui/app/AppContext";
import { Hint } from "./Hint";
import {
  useChatFolder,
  useFolderLimit,
  useFolderOffered,
  useRecentFolders,
} from "@/ui/hooks/useClient";
import { useHomeFolder } from "@/ui/hooks/useHomeFolder";
import { toastFailure } from "@/ui/lib/failure";
import { distinctNames, pathName, shortPath } from "@/ui/lib/paths";
import { navigate } from "@/ui/lib/router";
import { canPickDirectory, pickDirectory } from "@/lib/nativeShell";

const NONE = "";

export function SelectedChatFolder(menu: MenuState) {
  const {
    actions: { setChatFolder },
  } = useApp();
  const offered = useFolderOffered();
  const folder = useChatFolder();
  const recent = useRecentFolders();
  const home = useHomeFolder();
  const limit = useFolderLimit(folder);
  if (!offered) return null;
  return (
    <ChatFolderPicker
      folder={folder}
      recent={recent}
      home={home}
      limit={limit}
      onChange={setChatFolder}
      {...menu}
    />
  );
}

/** the picker's menu, for a composer that opens it from elsewhere */
type MenuState = { open?: boolean; onOpenChange?: (open: boolean) => void };

export function ChatFolderPicker({
  folder,
  recent = [],
  home = null,
  limit = null,
  onChange,
  open,
  onOpenChange,
}: {
  folder: string | null;
  recent?: string[];
  /** this computer's home folder; every path here was picked on it */
  home?: string | null;
  /** the folder the node works in, when `folder` is outside it */
  limit?: string | null;
  onChange: (folder: string | null) => void;
} & MenuState) {
  const why = useId();
  if (!canPickDirectory()) return null;
  const choose = async () => {
    const picked = await pickDirectory({
      defaultPath: folder,
      title: "Choose the folder to work in",
    });
    if (picked) onChange(picked);
  };
  const value = folder ?? NONE;
  const pick = (next: unknown) =>
    onChange(typeof next === "string" && next ? next : null);
  const names = distinctNames(recent, home);
  return (
    <DropdownMenu open={open} onOpenChange={onOpenChange}>
      <Hint
        label={
          limit
            ? "Choose another folder: the node won't start in this one"
            : "Change the working folder for this session"
        }
      >
        <DropdownMenuTrigger
          render={
            <button
              type="button"
              data-testid="chat-folder"
              className="inline-flex h-7 max-w-64 min-w-0 cursor-pointer items-center gap-1.5 rounded-md px-1.5 text-xs text-muted-foreground transition-colors hover:text-foreground data-[popup-open]:text-foreground"
            />
          }
        >
          {limit ? (
            <TriangleAlert className="size-3.5 shrink-0 text-warning" />
          ) : (
            <FolderClosed className="size-3.5 shrink-0" />
          )}
          <span className="truncate">
            {folder ? pathName(folder) : "Agent's folder"}
            {limit && <span className="sr-only">, the node won't start here</span>}
          </span>
          <ChevronDown className="size-3 shrink-0" />
        </DropdownMenuTrigger>
      </Hint>
      <DropdownMenuContent
        align="start"
        side="top"
        className="w-64 text-xs [&_[role^=menuitem]]:text-xs"
      >
        {folder && (
          <>
            <DropdownMenuGroup>
              <DropdownMenuLabel
                className="truncate font-mono text-muted-foreground"
                title={folder}
              >
                {shortPath(folder, { home, max: 34 })}
              </DropdownMenuLabel>
              {limit && (
                <>
                  {/* not a group label: the path above names the group */}
                  <p id={why} className="m-0 px-2 py-1 text-muted-foreground">
                    <span className="text-warning">The node won't start here.</span> It
                    starts only inside{" "}
                    {/* in full: "~" would be the home this app runs with */}
                    <span className="block font-mono wrap-anywhere">{limit}</span>
                  </p>
                  <DropdownMenuItem
                    aria-describedby={why}
                    onClick={() =>
                      navigate({ name: "localNodeSettings", item: "host-access" })
                    }
                  >
                    Change host access…
                  </DropdownMenuItem>
                </>
              )}
            </DropdownMenuGroup>
            <DropdownMenuSeparator />
          </>
        )}
        {recent.length > 0 && (
          <>
            <DropdownMenuGroup>
              <DropdownMenuLabel>Recent</DropdownMenuLabel>
              <DropdownMenuRadioGroup value={value} onValueChange={pick}>
                {recent.map((path) => {
                  const { name, where } = names.get(path)!;
                  return (
                    <DropdownMenuRadioItem
                      key={path}
                      value={path}
                      title={path}
                      closeOnClick
                    >
                      <FolderClosed className="size-3.5 shrink-0 text-muted-foreground" />
                      <span className="truncate">{name}</span>
                      {where && (
                        <span className="min-w-0 truncate text-muted-foreground">
                          {where}
                        </span>
                      )}
                    </DropdownMenuRadioItem>
                  );
                })}
              </DropdownMenuRadioGroup>
            </DropdownMenuGroup>
            <DropdownMenuSeparator />
          </>
        )}
        <DropdownMenuGroup>
          <DropdownMenuItem
            onClick={() =>
              choose().catch((e: unknown) => toastFailure("choose a folder", e))
            }
          >
            Choose a folder…
          </DropdownMenuItem>
          <DropdownMenuRadioGroup value={value} onValueChange={pick}>
            <DropdownMenuRadioItem value={NONE} closeOnClick>
              Agent's folder
            </DropdownMenuRadioItem>
          </DropdownMenuRadioGroup>
        </DropdownMenuGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
