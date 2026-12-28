import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { afterEach, describe, expect, it } from "vitest";

import { TagsRow } from "../src/ui/screens/agent/editors";
import { tagsInUse } from "../src/ui/screens/agent/tags";
import { deployment } from "./config-panel-wiring/fixtures";

function Field({ suggestions }: { suggestions: string[] }) {
  const [tags, setTags] = useState(["review"]);
  return (
    <>
      <TagsRow
        id="tags"
        label="Tags"
        value={tags}
        onChange={setTags}
        suggestions={suggestions}
      />
      <p data-testid="tags">{tags.join(" ")}</p>
    </>
  );
}
const tags = () => screen.getByTestId("tags").textContent;

afterEach(cleanup);

describe("the tags field", () => {
  const field = () => screen.getByRole("combobox", { name: "Tags" });
  const options = () => screen.queryAllByRole("option").map((o) => o.textContent);

  it("lists the node's tags when clicked, the ones it has checked, and stays open", async () => {
    const user = userEvent.setup();
    render(<Field suggestions={["review", "coding", "ops"]} />);
    await user.click(field());
    await screen.findByRole("option", { name: "coding" });
    expect(options()).toEqual(["review", "coding", "ops"]);
    expect(screen.getByRole("option", { name: "review" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    await user.click(screen.getByRole("option", { name: "ops" }));
    expect(tags()).toBe("review ops");
    await user.click(screen.getByRole("option", { name: "review" }));
    expect(tags()).toBe("ops");
  });

  it("narrows while typing and offers what is typed as a new tag", async () => {
    const user = userEvent.setup();
    render(<Field suggestions={["review", "coding", "code-search", "ops"]} />);
    await user.type(field(), "cod");
    await screen.findByRole("option", { name: "coding" });
    expect(options()).toEqual(["coding", "code-search", "Create “cod”"]);
    await user.keyboard("{ArrowDown}{Enter}");
    expect(tags()).toBe("review coding");
    expect(field()).toHaveValue("");
    await user.type(field(), "cod");
    await user.click(await screen.findByRole("option", { name: "Create “cod”" }));
    expect(tags()).toBe("review coding cod");
  });

  it("still takes a new tag by Enter, a comma or leaving the field", async () => {
    const user = userEvent.setup();
    render(<Field suggestions={["coding"]} />);
    await user.type(field(), "cod{Enter}");
    await user.type(field(), "new,");
    await user.type(field(), "last");
    await user.tab();
    await waitFor(() => expect(tags()).toBe("review cod new last"));
    await user.click(field());
    await user.keyboard("{Backspace}{Escape}");
    await waitFor(() => expect(tags()).toBe("review cod new"));
    await waitFor(() => expect(options()).toEqual([]));
    await user.click(screen.getByRole("button", { name: "Remove cod" }));
    expect(tags()).toBe("review new");
  });

  it("says what to do on a node with no tags yet", async () => {
    const user = userEvent.setup();
    render(<Field suggestions={[]} />);
    await user.click(field());
    expect(await screen.findByText("Type a new tag")).toBeVisible();
  });

  it("knows the node's tags by how often they are used, without gents' own", () => {
    const node = {
      ...deployment,
      agentConfigs: [],
      inferenceBackends: [],
      inferenceProfiles: [],
      contexts: [],
      compactions: [],
      toolServiceRegistries: [],
      schedules: [],
      eventSources: [],
      triggers: [],
      tasks: [],
      tools: [{ tags: ["ops", "gents:pack:source/demo"] }, { tags: ["coding"] }],
      skills: [{ tags: ["ops"] }, { tags: null }],
    };
    expect(tagsInUse(node as never)).toEqual(["ops", "coding"]);
  });
});
