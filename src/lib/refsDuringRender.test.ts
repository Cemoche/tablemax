import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import ts from "typescript";
import { expect, test } from "vitest";

// Refs are not written while rendering (#431): a render React throws away (StrictMode, a
// concurrent render) would leave `ref.current` ahead of what is on screen. A "latest value" ref
// is kept with useSyncRef (src/lib/useSyncRef.ts), a reset or a counter in an effect or a handler.
// The project has no ESLint, so this stands in for the `react-hooks/refs` rule, for its writes:
// in a component or a hook (a function named `use…` or capitalised), an assignment, `++`/`--`
// or compound assignment to `<x>.current`, made in the function's own body (not in a callback it
// creates: handlers and effects), fails. Allowed: the lazy initialisation React documents, `ref.current ??= v`
// and `if (!ref.current) ref.current = v` (also `=== null` / `=== undefined`).

function sources(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const path = join(dir, e.name);
    if (e.isDirectory()) return sources(path);
    return /\.(ts|tsx)$/.test(e.name) && !/\.test\.(ts|tsx)$/.test(e.name) ? [path] : [];
  });
}

const isFn = (n: ts.Node): n is ts.FunctionLikeDeclaration =>
  ts.isFunctionDeclaration(n) || ts.isFunctionExpression(n) || ts.isArrowFunction(n) || ts.isMethodDeclaration(n);

/** The name a function is known by: its own, or the variable / property it is assigned to. */
function nameOf(fn: ts.FunctionLikeDeclaration): string | null {
  if (fn.name && ts.isIdentifier(fn.name)) return fn.name.text;
  const p = fn.parent;
  if (ts.isVariableDeclaration(p) && ts.isIdentifier(p.name)) return p.name.text;
  // memo(function Name…) / forwardRef((props, ref) => …) hand the name to the wrapper's variable.
  if (ts.isCallExpression(p) && ts.isVariableDeclaration(p.parent) && ts.isIdentifier(p.parent.name)) return p.parent.name.text;
  return null;
}

const isComponentOrHook = (name: string | null) => name !== null && /^(use[A-Z0-9]|[A-Z])/.test(name);

/** The `ref` of `ref.current`, as text, or null when `n` is not a `….current` access. */
function currentOf(n: ts.Node): string | null {
  return ts.isPropertyAccessExpression(n) && n.name.text === "current" ? n.expression.getText() : null;
}

/** Whether `n` sits in the then-branch of `if (!<ref>.current)` or `if (<ref>.current === null | undefined)`. */
function lazyInit(n: ts.Node, ref: string): boolean {
  for (let p = n.parent; p && !isFn(p); p = p.parent) {
    if (!ts.isIfStatement(p)) continue;
    const cond = p.expression.getText().replace(/\s/g, "");
    if (cond === `!${ref}.current` || cond === `${ref}.current===null` || cond === `${ref}.current===undefined`) return true;
  }
  return false;
}

export function renderWrites(file: string, text: string): string[] {
  const sf = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const found: string[] = [];
  const visit = (node: ts.Node) => {
    let target: ts.Node | null = null;
    if (ts.isBinaryExpression(node)) {
      const op = node.operatorToken.kind;
      const writes = op >= ts.SyntaxKind.FirstAssignment && op <= ts.SyntaxKind.LastAssignment;
      // `??=`, `||=` and `&&=` only write when the ref is empty, falsy or set: the lazy initialisation.
      if (writes && op !== ts.SyntaxKind.QuestionQuestionEqualsToken) target = node.left;
    } else if (
      (ts.isPrefixUnaryExpression(node) || ts.isPostfixUnaryExpression(node)) &&
      (node.operator === ts.SyntaxKind.PlusPlusToken || node.operator === ts.SyntaxKind.MinusMinusToken)
    ) {
      target = node.operand;
    }
    const ref = target && currentOf(target);
    if (target && ref !== null) {
      let fn: ts.Node | undefined = node.parent;
      while (fn && !isFn(fn)) fn = fn.parent;
      if (fn && isFn(fn) && isComponentOrHook(nameOf(fn)) && !lazyInit(node, ref)) {
        const { line } = sf.getLineAndCharacterOfPosition(node.getStart());
        found.push(`${file}:${line + 1}: ${node.getText().split("\n")[0]}`);
      }
    }
    ts.forEachChild(node, visit);
  };
  visit(sf);
  return found;
}

test("no_ref_is_written_while_rendering", () => {
  const found = sources("src").flatMap((f) => renderWrites(f, readFileSync(f, "utf8")));
  expect(found, "write the ref with useSyncRef, or in an effect or a handler").toEqual([]);
});

test("the_scan_sees_a_ref_written_in_a_render_body", () => {
  const bad = `function Box({ v }) { const r = useRef(v); r.current = v; return null; }`;
  expect(renderWrites("x.tsx", bad)).toHaveLength(1);
  const counter = `const useCount = () => { const n = useRef(0); n.current++; };`;
  expect(renderWrites("x.ts", counter)).toHaveLength(1);
});

test("the_scan_leaves_effects_handlers_and_lazy_initialisation_alone", () => {
  const ok = `
    function Box({ v }) {
      const r = useRef(null); const o = useRef(null);
      r.current ??= make();
      if (!o.current) o.current = make();
      useEffect(() => { r.current = v; }, [v]);
      const onClick = () => { r.current = v; o.current++; };
      return null;
    }
    function plain() { const r = { current: 0 }; r.current = 1; }`;
  expect(renderWrites("x.tsx", ok)).toEqual([]);
});
