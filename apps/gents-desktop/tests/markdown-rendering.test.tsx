import { act, render } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { Options } from "react-markdown";

const markdownParse = vi.hoisted(() => vi.fn<(text: string) => void>());

vi.mock("react-markdown", async (load) => {
  const original = await load<typeof import("react-markdown")>();
  const Renderer = original.default;
  return {
    ...original,
    default: (props: Options) => {
      markdownParse(props.children ?? "");
      return <Renderer {...props} />;
    },
  };
});

import { Markdown } from "@/ui/screens/Markdown";
import { StreamText } from "@/ui/screens/StreamText";

describe("Markdown render boundary", () => {
  it("does not parse unchanged content again", () => {
    markdownParse.mockClear();
    const view = render(<Markdown>stable markdown</Markdown>);

    expect(markdownParse).toHaveBeenCalledTimes(1);
    view.rerender(<Markdown>stable markdown</Markdown>);
    expect(markdownParse).toHaveBeenCalledTimes(1);

    view.rerender(<Markdown>changed markdown</Markdown>);
    expect(markdownParse).toHaveBeenCalledTimes(2);
  });

  it("does not parse a long reply from the start for every revealed word", () => {
    vi.useFakeTimers({
      toFake: ["requestAnimationFrame", "cancelAnimationFrame", "performance"],
    });
    try {
      const prefix = "Look at **this** [plan](gents:session/1).\n\n".repeat(48);
      const reply = prefix + "And now the next words arrive. ".repeat(6) + "Done.";
      const revealed = vi.fn();
      const view = render(<StreamText text={prefix} onRevealed={revealed} />);
      const drain = (length: number) => {
        for (let i = 0; i < 200 && revealed.mock.lastCall?.[0] !== length; i++)
          act(() => vi.advanceTimersToNextFrame());
        expect(revealed).toHaveBeenLastCalledWith(length);
      };
      drain(prefix.length);
      markdownParse.mockClear();
      view.rerender(<StreamText text={reply} onRevealed={revealed} />);
      expect(revealed).toHaveBeenLastCalledWith(null);
      expect(markdownParse).not.toHaveBeenCalled();
      drain(reply.length);
      const parsed = markdownParse.mock.calls.reduce((n, [s]) => n + s.length, 0);
      expect(parsed).toBeLessThan(reply.length * 6);
      const full = render(<Markdown>{reply}</Markdown>);
      expect(view.container.innerHTML).toBe(full.container.innerHTML);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps the closed prefix across pauses but parses each complete delivery canonically", () => {
    vi.useFakeTimers({
      toFake: ["requestAnimationFrame", "cancelAnimationFrame", "performance"],
    });
    try {
      const prefix = "A long **reply**.\n\n".repeat(48);
      let text = prefix + "Next paragraph continues here. ".repeat(4);
      const revealed = vi.fn();
      const stream = () => (
        <StreamText text={text} revealKey="pauses" onRevealed={revealed} />
      );
      const view = render(stream());
      const finish = () => {
        for (let i = 0; i < 200 && revealed.mock.lastCall?.[0] !== text.length; i++)
          act(() => vi.advanceTimersToNextFrame());
        expect(revealed).toHaveBeenLastCalledWith(text.length);
      };
      finish();
      for (let i = 0; i < 3; i++) {
        markdownParse.mockClear();
        text += "A few more words in the last paragraph. ".repeat(3);
        view.rerender(stream());
        finish();
        const frames = markdownParse.mock.calls.map(([value]) => value);
        expect(frames.length).toBeGreaterThan(1);
        expect(frames.filter((frame) => frame.startsWith(prefix))).toEqual([text]);
      }
    } finally {
      vi.useRealTimers();
    }
  });

  it("matches a whole parse as block structure, references and earlier text change", () => {
    const partial = render(
      <Markdown streamKey="reply" partial>
        {""}
      </Markdown>,
    );
    const full = render(<Markdown>{""}</Markdown>);
    const check = (text: string) => {
      partial.rerender(
        <Markdown directives streamKey="reply" partial>
          {text}
        </Markdown>,
      );
      full.rerender(<Markdown directives>{text}</Markdown>);
      expect(partial.container.innerHTML).toBe(full.container.innerHTML);
    };
    let text = "";
    for (const chunk of [
      "See [plan] and [^note].\n\nAnother",
      " **step** 👩🏽‍💻\n\n- [x] A\n\n  Still in the list",
      "\n\nHere is code:\n\n```ts\n\nNot prose",
      "\n\n::widget\n```\n\nHeading",
      "\n---\n\nA | B\n--- | ---\n1 | 2\n\nNext",
      " [link](gents:session/2) and [bad](javascript:bad)",
      "\n\n[plan]: gents:session/1\n\n[^note]: Footnote",
      "\n\nMore [plan]",
    ]) {
      text += chunk;
      check(text);
    }
    check("Changed\n\nNext");
    check("Replaced\n\nNext words");
    check("Replaced\n\n    Now indented");
  });
});

it("lets a list or table start on the side its text does", () => {
  const { container } = render(
    <Markdown>
      {"3. ثلاثة\n4. أربعة\n\n- [ ] نقطة\n\n| أ | ب |\n| --- | --- |\n| 1 | 2 |"}
    </Markdown>,
  );
  const list = container.querySelector("ol")!;
  expect(list.start).toBe(3);
  expect(container.querySelector("ul")).toHaveClass("contains-task-list");
  for (const each of container.querySelectorAll("ol, ul, table"))
    expect(each).toHaveAttribute("dir", "auto");
});
