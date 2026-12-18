import { act, render } from "@testing-library/react";
import { StrictMode, useEffect, useLayoutEffect, useRef } from "react";
import { expect, test } from "vitest";
import { useSyncRef } from "./useSyncRef";

test("a_handler_reads_the_latest_value_after_a_re_render", () => {
  let call: () => number = () => -1;
  function Box({ n }: { n: number }) {
    const ref = useRef(n);
    useSyncRef(ref, n);
    call = () => ref.current;
    return null;
  }
  const { rerender } = render(<Box n={1} />);
  expect(call()).toBe(1);
  rerender(<Box n={2} />);
  expect(call()).toBe(2);
});

test("effects_of_the_same_commit_already_see_the_new_value", () => {
  const seen: string[] = [];
  function Child({ probe }: { probe: () => string }) {
    useLayoutEffect(() => {
      seen.push(`layout:${probe()}`);
    });
    useEffect(() => {
      seen.push(`passive:${probe()}`);
    });
    return null;
  }
  function Parent({ v }: { v: string }) {
    const ref = useRef(v);
    useSyncRef(ref, v);
    return <Child probe={() => ref.current} />;
  }
  const { rerender } = render(<Parent v="a" />);
  seen.length = 0;
  rerender(<Parent v="b" />);
  expect(seen).toEqual(["layout:b", "passive:b"]);
});

test("strict_mode_keeps_the_committed_value", () => {
  // Under StrictMode every render runs twice; the ref ends on the committed value.
  let call: () => string = () => "";
  function Box({ v }: { v: string }) {
    const ref = useRef(v);
    useSyncRef(ref, v);
    call = () => ref.current;
    return null;
  }
  const { rerender } = render(
    <StrictMode>
      <Box v="a" />
    </StrictMode>,
  );
  act(() => {
    rerender(
      <StrictMode>
        <Box v="b" />
      </StrictMode>,
    );
  });
  expect(call()).toBe("b");
});
