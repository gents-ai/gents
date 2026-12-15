import type { ComponentType } from "react";
import { FolderClosed, Paperclip } from "lucide-react";

/** One entry of the composer's "+" menu. */
export type ComposerAction = {
  id: string;
  label: string;
  icon: ComponentType<{ className?: string }>;
  run: () => void;
  disabled?: boolean;
  /** `run` opens a popup of its own, which this menu's close would dismiss,
      so it waits for the menu to close; every other action runs within the
      click, where the browser still allows a file chooser */
  opensPopup?: boolean;
};

/** The "+" menu of one composer, in order. `folder` is left out where
    there is no folder picker. */
export function composerActions({
  attach,
  folder,
}: {
  attach: { run: () => void; disabled: boolean };
  folder: (() => void) | null;
}): ComposerAction[] {
  return [
    {
      id: "attach",
      label: "Add files or photos",
      icon: Paperclip,
      run: attach.run,
      disabled: attach.disabled,
    },
    ...(folder
      ? [
          {
            id: "folder",
            label: "Work in a folder",
            icon: FolderClosed,
            run: folder,
            opensPopup: true,
          },
        ]
      : []),
  ];
}
