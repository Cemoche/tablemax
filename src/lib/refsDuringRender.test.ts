import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import ts from "typescript";
import { expect, test } from "vitest";

// Refs are not written while rendering (#431): a render React throws away (StrictMode, a
// concurrent render) would leave `ref.current` ahead of what is on screen. A "latest value" ref
// is kept with useSyncRef (src/lib/useSyncRef.ts), a reset or a counter in an effect or a handler.
// The project has no ESLint, so this stands in for the `react-hooks/refs` rule, for its writes:
// in a component or a hook (a function named `use…` or capitalised, or an anonymous default export),
// an assignment, `++`/`--` or compound assignment to `<x>.current` or `<x>["current"]`, made while it
// renders, fails: in its own body, in a useMemo / useState / useReducer initialiser, or in a helper
// of the file it calls directly. A callback it creates (handler, effect) is not render time.
// Allowed: the lazy initialisation React documents, `ref.current ??= v` (the only exempt operator:
// `||=` and `&&=` are flagged) and a write in the THEN branch of `if (!ref.current)`, or of
// `if (ref.current === null | undefined)` (`==` too); the else branch is flagged.

function sources(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const path = join(dir, e.name);
    if (e.isDirectory()) return sources(path);
    return /\.(ts|tsx)$/.test(e.name) && !/\.test\.(ts|tsx)$/.test(e.name) ? [path] : [];
  });
}

const isFn = (n: ts.Node): n is ts.FunctionLikeDeclaration =>
  ts.isFunctionDeclaration(n) || ts.isFunctionExpression(n) || ts.isArrowFunction(n) || ts.isMethodDeclaration(n);

const isComponentOrHook = (name: string | null) => name !== null && /^(use[A-Z0-9]|[A-Z])/.test(name);

/** The name a function is known by: its own, or the variable it is assigned to, however many calls wrap it. */
function nameOf(fn: ts.FunctionLikeDeclaration): string | null {
  if (fn.name && ts.isIdentifier(fn.name)) return fn.name.text;
  let p: ts.Node = fn.parent;
  // memo(forwardRef((props, ref) => …)), `(…) as X`: the name is the variable at the top.
  while (ts.isCallExpression(p) || ts.isParenthesizedExpression(p) || ts.isAsExpression(p) || ts.isSatisfiesExpression(p)) p = p.parent;
  if (ts.isVariableDeclaration(p) && ts.isIdentifier(p.name)) return p.name.text;
  // `export default function () {…}` / `export default () => …`: an anonymous default export is a component.
  if (ts.isExportAssignment(p) || (ts.isFunctionDeclaration(fn) && fn.modifiers?.some((m) => m.kind === ts.SyntaxKind.DefaultKeyword))) {
    return "Default";
  }
  return null;
}

/** The function that runs `n` (the nearest enclosing one), if any. */
function enclosingFn(n: ts.Node): ts.FunctionLikeDeclaration | undefined {
  for (let p = n.parent; p; p = p.parent) if (isFn(p)) return p;
  return undefined;
}

/** Whether `fn` is the first argument of useMemo / useState / useReducer: React runs it during the render. */
function isRenderInitializer(fn: ts.FunctionLikeDeclaration): boolean {
  const call = fn.parent;
  if (!ts.isCallExpression(call) || call.arguments[0] !== fn) return false;
  const callee = ts.isPropertyAccessExpression(call.expression) ? call.expression.name.text : call.expression.getText();
  return callee === "useMemo" || callee === "useState" || callee === "useReducer";
}

/** The name a local function is called by directly (`helper()`), to find the helpers a render calls. */
function bindingName(fn: ts.FunctionLikeDeclaration): string | null {
  if (ts.isFunctionDeclaration(fn) && fn.name) return fn.name.text;
  const p = fn.parent;
  return ts.isVariableDeclaration(p) && ts.isIdentifier(p.name) ? p.name.text : null;
}

/**
 * Whether the body of `fn` runs while a component renders: it is a component or a hook, or a
 * useMemo / useState / useReducer initialiser inside one, or a function of the file that a
 * render calls directly (`helper()`; passed on as a handler or an effect it does not count).
 */
function runsInRender(fn: ts.FunctionLikeDeclaration, sf: ts.SourceFile, seen = new Set<ts.Node>()): boolean {
  if (seen.has(fn)) return false;
  seen.add(fn);
  if (isRenderInitializer(fn)) {
    const outer = enclosingFn(fn);
    return outer !== undefined && runsInRender(outer, sf, seen);
  }
  if (isComponentOrHook(nameOf(fn))) return true;
  const name = bindingName(fn);
  if (name === null) return false;
  let called = false;
  const visit = (n: ts.Node) => {
    if (called) return;
    if (ts.isCallExpression(n) && ts.isIdentifier(n.expression) && n.expression.text === name) {
      const caller = enclosingFn(n);
      if (caller && caller !== fn && runsInRender(caller, sf, seen)) called = true;
    }
    ts.forEachChild(n, visit);
  };
  visit(sf);
  return called;
}

/** The `ref` of `ref.current` / `ref["current"]`, as text, or null when `n` is not such an access. */
function currentOf(n: ts.Node): string | null {
  if (ts.isPropertyAccessExpression(n) && n.name.text === "current") return n.expression.getText();
  if (ts.isElementAccessExpression(n) && ts.isStringLiteralLike(n.argumentExpression) && n.argumentExpression.text === "current") {
    return n.expression.getText();
  }
  return null;
}

/**
 * Whether `n` sits in the THEN branch of `if (!<ref>.current)`, `if (<ref>.current === null)`,
 * `=== undefined`, `== null` or `== undefined` (lazy initialisation); the else branch is not.
 */
function lazyInit(n: ts.Node, ref: string): boolean {
  let child: ts.Node = n;
  for (let p = n.parent; p && !isFn(p); child = p, p = p.parent) {
    if (!ts.isIfStatement(p) || p.thenStatement !== child) continue;
    const cond = p.expression.getText().replace(/\s/g, "");
    const empty = new Set([`!${ref}.current`, ...["===", "=="].flatMap((op) => [`${ref}.current${op}null`, `${ref}.current${op}undefined`])]);
    if (empty.has(cond)) return true;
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
      // Only `??=` is exempt: it writes when the ref is empty, the lazy initialisation. `||=` and `&&=` are flagged.
      if (writes && op !== ts.SyntaxKind.QuestionQuestionEqualsToken) target = node.left;
    } else if (
      (ts.isPrefixUnaryExpression(node) || ts.isPostfixUnaryExpression(node)) &&
      (node.operator === ts.SyntaxKind.PlusPlusToken || node.operator === ts.SyntaxKind.MinusMinusToken)
    ) {
      target = node.operand;
    }
    const ref = target && currentOf(target);
    if (target && ref !== null) {
      const fn = enclosingFn(node);
      if (fn && runsInRender(fn, sf) && !lazyInit(node, ref)) {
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
  const bad: Record<string, string> = {
    body: `function Box({ v }) { const r = useRef(v); r.current = v; return null; }`,
    counter: `const useCount = () => { const n = useRef(0); n.current++; };`,
    useMemo: `function Box({ d }) { const p = useRef([]); const texts = useMemo(() => { const next = d.map(f); p.current = next; return next; }, [d]); return null; }`,
    useState: `function Box() { const p = useRef(0); const [s] = useState(() => { p.current = 1; return 1; }); return null; }`,
    helper: `function Box({ v }) { const r = useRef(v); const sync = () => { r.current = v; }; sync(); return null; }`,
    elementAccess: `function Box({ v }) { const r = useRef(v); r["current"] = v; return null; }`,
    memoForwardRef: `const Box = memo(forwardRef((props, ref) => { const r = useRef(1); r.current = props.v; return null; }));`,
    anonymousDefault: `export default function () { const r = useRef(1); r.current = 2; return null; }`,
    anonymousDefaultArrow: `export default () => { const r = useRef(1); r.current = 2; return null; };`,
    elseBranch: `function Box({ v }) { const r = useRef(null); if (!r.current) { r.current = 1; } else { r.current = v; } return null; }`,
    orAssign: `function Box({ v }) { const r = useRef(null); r.current ||= v; return null; }`,
  };
  for (const [name, code] of Object.entries(bad)) expect(renderWrites("x.tsx", code), name).toHaveLength(1);
});

test("the_scan_leaves_effects_handlers_and_lazy_initialisation_alone", () => {
  const ok = `
    function Box({ v }) {
      const r = useRef(null); const o = useRef(null);
      r.current ??= make();
      if (!o.current) o.current = make();
      if (o.current == null) o.current = make();
      if (o.current === undefined) { o.current = make(); }
      useEffect(() => { r.current = v; }, [v]);
      const onClick = () => { r.current = v; o.current++; };
      const reset = () => { r.current = null; };
      useEffect(() => reset(), []);
      const t = useMemo(() => () => { r.current = 1; }, []);
      return null;
    }
    function plain() { const r = { current: 0 }; r.current = 1; }`;
  expect(renderWrites("x.tsx", ok)).toEqual([]);
});
